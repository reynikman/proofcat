// Ported from DIT-Pro (https://github.com/WillZ5/DIT-Pro), MIT License,
// Copyright (c) 2026 WillZ. See repository NOTICE. Adapted for Meta Report offload mode.

//! Atomic Writer — Ensures files are either fully written or not present at all.
//!
//! Flow:
//! 1. Write to a temporary file (.tmp suffix)
//! 2. Flush and sync to disk
//! 3. Atomic rename to final path
//!
//! If interrupted at any point, only the .tmp file remains, which is
//! automatically cleaned up on recovery.

use anyhow::{bail, Context, Result};
use filetime::{set_file_handle_times, FileTime};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;
use tokio::fs;
use tokio::io::AsyncWriteExt;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "macos")]
fn full_sync_macos(file: &std::fs::File) -> Result<()> {
    use std::os::fd::AsRawFd;
    let result = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) };
    if result == -1 {
        return Err(std::io::Error::last_os_error()).context("F_FULLFSYNC failed");
    }
    Ok(())
}

#[cfg(unix)]
async fn sync_parent_directory(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let dir = std::fs::File::open(&parent)
            .with_context(|| format!("Failed to open parent directory {:?}", parent))?;
        dir.sync_all()
            .with_context(|| format!("Failed to sync parent directory {:?}", parent))?;
        Ok(())
    })
    .await
    .context("Failed to join parent directory sync task")??;
    Ok(())
}

#[cfg(not(unix))]
async fn sync_parent_directory(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
fn replace_file_sync(temp_path: &Path, final_path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temp_wide: Vec<u16> = temp_path.as_os_str().encode_wide().chain([0]).collect();
    let final_wide: Vec<u16> = final_path.as_os_str().encode_wide().chain([0]).collect();

    unsafe {
        MoveFileExW(
            PCWSTR(temp_wide.as_ptr()),
            PCWSTR(final_wide.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
        .with_context(|| format!("Failed to replace {:?} with {:?}", final_path, temp_path))?;
    }

    Ok(())
}

#[cfg(windows)]
async fn replace_file(temp_path: &Path, final_path: &Path) -> Result<()> {
    let temp_path = temp_path.to_path_buf();
    let final_path = final_path.to_path_buf();
    tokio::task::spawn_blocking(move || replace_file_sync(&temp_path, &final_path))
        .await
        .context("Failed to join Windows file replace task")?
}

#[cfg(not(windows))]
async fn replace_file(temp_path: &Path, final_path: &Path) -> Result<()> {
    fs::rename(temp_path, final_path)
        .await
        .with_context(|| format!("Failed to rename {:?} -> {:?}", temp_path, final_path))
}

/// An atomic file writer that writes to .tmp then renames on completion.
/// Implements Drop to automatically clean up temp files on cancellation.
pub struct AtomicWriter {
    temp_path: PathBuf,
    final_path: PathBuf,
    file: Option<tokio::fs::File>,
    bytes_written: u64,
    /// Set to true after finalize() succeeds, so Drop doesn't delete the renamed file
    finalized: bool,
}

impl AtomicWriter {
    /// Create a new atomic writer using a unique exclusive temporary file
    /// (`.proofcat-<pid>-<seq>.tmp`) and rename to `final_path` on finalize.
    pub async fn new(final_path: &Path) -> Result<Self> {
        Self::new_inner(None, final_path).await
    }

    /// Create an atomic writer strictly confined under `dest_root`: refuses
    /// symlink/reparse ancestors, path traversal outside `dest_root`, and
    /// pre-existing symlink targets.
    pub async fn new_confined(dest_root: &Path, final_path: &Path) -> Result<Self> {
        Self::new_inner(Some(dest_root), final_path).await
    }

    async fn new_inner(dest_root: Option<&Path>, final_path: &Path) -> Result<Self> {
        if let Some(root) = dest_root {
            crate::offload::timestamps::verify_confined_path(root, final_path)
                .with_context(|| format!("Destination path escapes root: {:?}", final_path))?;
        } else if std::fs::symlink_metadata(final_path)
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            bail!(
                "Refusing to overwrite symbolic link destination: {:?}",
                final_path
            );
        }

        // Ensure parent directory exists, checking confinement before and after creation
        if let Some(parent) = final_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            if let Some(root) = dest_root {
                crate::offload::timestamps::create_confined_dir_all(root, parent).with_context(
                    || format!("Failed to create confined parent directory: {:?}", parent),
                )?;
            } else {
                fs::create_dir_all(parent)
                    .await
                    .with_context(|| format!("Failed to create parent directory: {:?}", parent))?;
            }
        }

        if let Some(root) = dest_root {
            crate::offload::timestamps::verify_confined_path(root, final_path)
                .with_context(|| format!("Destination path escapes root: {:?}", final_path))?;
        }

        let mut last_err = None;
        for _ in 0..16 {
            let temp_path = Self::unique_temp_path_for(final_path);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .await
            {
                Ok(file) => {
                    return Ok(Self {
                        temp_path,
                        final_path: final_path.to_path_buf(),
                        file: Some(file),
                        bytes_written: 0,
                        finalized: false,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_err = Some(error);
                    continue;
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("Failed to exclusively create temp file: {:?}", temp_path)
                    });
                }
            }
        }
        Err(anyhow::anyhow!(
            "Failed to allocate unique temp file for {:?}: {:?}",
            final_path,
            last_err
        ))
    }

    /// Write a chunk of data to the temporary file
    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        let file = self
            .file
            .as_mut()
            .context("AtomicWriter already consumed")?;
        file.write_all(data)
            .await
            .with_context(|| format!("Failed to write to temp file: {:?}", self.temp_path))?;
        self.bytes_written += data.len() as u64;
        Ok(())
    }

    /// Flush, sync to disk, and atomically rename to the final path.
    /// This is the point of no return — after this call succeeds,
    /// the file is guaranteed to be complete and correctly named.
    pub async fn finalize(self) -> Result<()> {
        self.finalize_with_times(None, None).await.map(|_| ())
    }

    /// Finalize the atomic write and preserve the source's original clock.
    ///
    /// The modification time is set on the temp file handle before the sole
    /// durable sync, so it moves atomically with the final rename. The creation
    /// time is set afterwards, on the final path: on Windows, replacing an
    /// existing name can hand the new file the old one's creation time (file
    /// tunneling), which would silently undo a value written before the rename.
    ///
    /// Neither failure is a data-integrity failure — the bytes are durable by
    /// then — so both are operator-visible warnings and nothing more.
    pub async fn finalize_with_times(
        mut self,
        source_modified: Option<SystemTime>,
        source_created: Option<SystemTime>,
    ) -> Result<Vec<String>> {
        let mut timestamp_errors = Vec::new();
        if let Some(mut file) = self.file.take() {
            // Flush internal buffers
            file.flush().await?;
            // Move to a standard handle so timestamp metadata and bytes share
            // one final sync. This avoids a second F_FULLFSYNC per file.
            let std_file = file.into_std().await;
            if let Some(modified) = source_modified {
                if let Err(error) = set_file_handle_times(
                    &std_file,
                    None,
                    Some(FileTime::from_system_time(modified)),
                ) {
                    timestamp_errors.push(format!("modification time: {error}"));
                }
            }
            std_file.sync_all()?;
            #[cfg(target_os = "macos")]
            {
                // `sync_all` maps to fsync. F_FULLFSYNC additionally asks the
                // storage device to flush volatile write caches before success.
                full_sync_macos(&std_file)?;
            }
            // Drop the file handle before rename
            drop(std_file);
        }

        replace_file(&self.temp_path, &self.final_path).await?;
        // One path-level syscall on a file this thread just synced — the same
        // inline-blocking bargain `sync_all` above already makes.
        if crate::offload::timestamps::CREATION_TIME_SUPPORTED {
            if let Some(created) = source_created {
                if let Err(error) =
                    crate::offload::timestamps::set_created(&self.final_path, created)
                {
                    timestamp_errors.push(format!("creation time: {error}"));
                }
            }
        }
        // The rename itself is metadata. Syncing the containing directory makes
        // the final name durable across a sudden power loss on Unix filesystems.
        sync_parent_directory(&self.final_path).await?;

        self.finalized = true;
        if timestamp_errors.is_empty() {
            Ok(Vec::new())
        } else {
            Ok(vec![format!(
                "Could not preserve timestamps for {}: {}",
                self.final_path.display(),
                timestamp_errors.join("; ")
            )])
        }
    }

    /// Abort the write and clean up the temporary file
    pub async fn abort(mut self) -> Result<()> {
        // Drop file handle first
        self.file.take();
        if self.temp_path.exists() {
            fs::remove_file(&self.temp_path).await.ok();
        }
        self.finalized = true; // Prevent Drop from trying cleanup again
        Ok(())
    }

    /// Get the legacy deterministic temporary file path for a given final path
    pub fn temp_path_for(final_path: &Path) -> PathBuf {
        let mut temp = final_path.as_os_str().to_owned();
        temp.push(".tmp");
        PathBuf::from(temp)
    }

    /// Generate a unique temporary file path for a given final path so two
    /// writers cannot collide and an attacker cannot pre-create a predictable name.
    pub fn unique_temp_path_for(final_path: &Path) -> PathBuf {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let mut temp = final_path.as_os_str().to_owned();
        temp.push(format!(".proofcat-{pid}-{seq}.tmp"));
        PathBuf::from(temp)
    }

    /// Clean up only ProofCat-owned temp files belonging to `final_path`
    /// (both unique `.proofcat-*.tmp` and legacy `.tmp`), never symlinks or
    /// unrelated files in the same directory.
    pub fn cleanup_owned_temp_files(final_path: &Path) -> usize {
        let Some(parent) = final_path.parent() else {
            return 0;
        };
        let Some(file_name) = final_path.file_name().and_then(|n| n.to_str()) else {
            return 0;
        };
        let legacy = format!("{file_name}.tmp");
        let unique_prefix = format!("{file_name}.proofcat-");
        let Ok(entries) = std::fs::read_dir(parent) else {
            return 0;
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let candidate = entry.path();
            let Some(name) = candidate.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if (name == legacy || (name.starts_with(&unique_prefix) && name.ends_with(".tmp")))
                && std::fs::symlink_metadata(&candidate)
                    .is_ok_and(|meta| meta.file_type().is_file())
                && std::fs::remove_file(&candidate).is_ok()
            {
                removed += 1;
            }
        }
        removed
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn final_path(&self) -> &Path {
        &self.final_path
    }

    pub fn temp_path(&self) -> &Path {
        &self.temp_path
    }
}

/// Drop implementation to clean up temp files when AtomicWriter is dropped
/// without calling finalize() or abort() (e.g., on cancellation/panic).
impl Drop for AtomicWriter {
    fn drop(&mut self) {
        if !self.finalized {
            // Use synchronous fs to clean up — Drop cannot be async.
            // Best-effort: ignore errors during cleanup.
            let _ = std::fs::remove_file(&self.temp_path);
        }
    }
}

/// Clean up any orphaned .tmp files in a directory (used during recovery)
pub async fn cleanup_tmp_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut cleaned = Vec::new();
    let mut entries = fs::read_dir(dir).await?;

    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path.is_file() {
            if let Some(ext) = path.extension() {
                if ext == "tmp" {
                    fs::remove_file(&path)
                        .await
                        .with_context(|| format!("Failed to clean up tmp file: {:?}", path))?;
                    cleaned.push(path);
                }
            }
        }
    }

    Ok(cleaned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn test_atomic_write_success() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("test_file.mov");

        // Write atomically
        let mut writer = AtomicWriter::new(&final_path).await.unwrap();
        writer.write(b"hello ").await.unwrap();
        writer.write(b"world").await.unwrap();
        assert_eq!(writer.bytes_written(), 11);

        // Before finalize: .tmp exists, final doesn't
        assert!(writer.temp_path().exists());
        assert!(!final_path.exists());

        writer.finalize().await.unwrap();

        // After finalize: final exists, .tmp doesn't
        assert!(final_path.exists());
        assert!(!AtomicWriter::temp_path_for(&final_path).exists());

        // Verify content
        let mut f = tokio::fs::File::open(&final_path).await.unwrap();
        let mut content = String::new();
        f.read_to_string(&mut content).await.unwrap();
        assert_eq!(content, "hello world");
    }

    #[tokio::test]
    async fn test_atomic_write_abort() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("aborted_file.mov");

        let mut writer = AtomicWriter::new(&final_path).await.unwrap();
        writer.write(b"partial data").await.unwrap();
        let temp_path = writer.temp_path().to_path_buf();

        writer.abort().await.unwrap();

        // Neither file should exist
        assert!(!final_path.exists());
        assert!(!temp_path.exists());
    }

    #[tokio::test]
    async fn test_cleanup_tmp_files() {
        let dir = tempfile::tempdir().unwrap();

        // Create some .tmp files and a normal file
        tokio::fs::write(dir.path().join("file1.mov.tmp"), b"orphan1")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("file2.r3d.tmp"), b"orphan2")
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("real_file.mov"), b"keep me")
            .await
            .unwrap();

        let cleaned = cleanup_tmp_files(dir.path()).await.unwrap();
        assert_eq!(cleaned.len(), 2);

        // .tmp files removed, real file kept
        assert!(!dir.path().join("file1.mov.tmp").exists());
        assert!(!dir.path().join("file2.r3d.tmp").exists());
        assert!(dir.path().join("real_file.mov").exists());
    }

    #[tokio::test]
    async fn test_atomic_write_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("existing.mov");
        tokio::fs::write(&final_path, b"old").await.unwrap();

        let mut writer = AtomicWriter::new(&final_path).await.unwrap();
        writer.write(b"new complete data").await.unwrap();
        writer.finalize().await.unwrap();

        let content = tokio::fs::read(&final_path).await.unwrap();
        assert_eq!(content, b"new complete data");
        assert!(!AtomicWriter::temp_path_for(&final_path).exists());
    }
}

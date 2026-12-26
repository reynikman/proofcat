// Ported from DIT-Pro (https://github.com/WillZ5/DIT-Pro), MIT License,
// Copyright (c) 2026 WillZ. See repository NOTICE. Adapted for Meta Report offload mode.

//! ASC MHL (Media Hash List) — Chain of custody tracking.
//!
//! Implements the ASC MHL v2.0 standard for:
//! - History creation (first generation) and continuation (subsequent generations)
//! - Manifest XML writing (`<hashlist>` with `<creatorinfo>`, `<processinfo>`, `<hashes>`)
//! - Chain file management (`ascmhl_chain.xml`)
//! - Ignore patterns for system/temp files (.DS_Store, Thumbs.db, etc.)
//! - Creator info embedding (operator, software version, hostname)
//!
//! File layout:
//! ```text
//! MediaRoot/
//!   ascmhl/
//!     0001_MediaRoot_2024-01-15_120000Z.mhl
//!     0002_MediaRoot_2024-01-16_090000Z.mhl
//!     ascmhl_chain.xml
//!   Clips/
//!     A001C001.mov
//! ```

pub(crate) mod c4;
pub mod verifier;
pub mod xml_writer;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::offload::hash_engine::{HashAlgorithm, HashResult};

/// ASC MHL directory name (no leading dot per spec)
pub const ASCMHL_DIR_NAME: &str = "ascmhl";
/// Chain file name inside the ascmhl directory
pub const CHAIN_FILE_NAME: &str = "ascmhl_chain.xml";
/// ASC MHL v2.0 manifest namespace
pub const MHL_NAMESPACE: &str = "urn:ASC:MHL:v2.0";
/// ASC MHL v2.0 chain namespace
pub const CHAIN_NAMESPACE: &str = "urn:ASC:MHL:DIRECTORY:v2.0";

/// Default ignore patterns for files that should not be hashed
pub const DEFAULT_IGNORE_PATTERNS: &[&str] = &[
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    "*.tmp",
    "._*",
    "ascmhl",
    "ascmhl/",
];

/// Creator information embedded in MHL records
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlCreatorInfo {
    pub tool_name: String,
    pub tool_version: String,
    pub hostname: Option<String>,
    pub location: Option<String>,
    pub comment: Option<String>,
    pub authors: Vec<MhlAuthor>,
}

/// Author (operator) information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlAuthor {
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub role: Option<String>,
}

/// Configuration for MHL generation
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlConfig {
    pub creator_info: MhlCreatorInfo,
    /// File patterns to ignore (e.g., ".DS_Store", "*.tmp")
    pub ignore_patterns: Vec<String>,
    /// Hash algorithm used for file entries (default: XXH64)
    pub hash_format: HashAlgorithm,
}

impl Default for MhlConfig {
    fn default() -> Self {
        Self {
            creator_info: MhlCreatorInfo {
                tool_name: "ProofCat".to_string(),
                tool_version: env!("CARGO_PKG_VERSION").to_string(),
                hostname: get_hostname(),
                location: None,
                comment: None,
                authors: Vec::new(),
            },
            ignore_patterns: DEFAULT_IGNORE_PATTERNS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            hash_format: HashAlgorithm::XXH64,
        }
    }
}

/// Process type for this generation
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum MhlProcessType {
    /// Files hashed at current location
    InPlace,
    /// Files were copied/transferred
    Transfer,
    /// History flattened into external manifest
    Flatten,
}

impl std::fmt::Display for MhlProcessType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MhlProcessType::InPlace => write!(f, "in-place"),
            MhlProcessType::Transfer => write!(f, "transfer"),
            MhlProcessType::Flatten => write!(f, "flatten"),
        }
    }
}

/// Hash action for a file entry
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum MhlHashAction {
    /// First time this file has been hashed
    Original,
    /// Hash matches a previously recorded hash
    Verified,
    /// Hash does NOT match (corruption detected)
    Failed,
}

impl std::fmt::Display for MhlHashAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MhlHashAction::Original => write!(f, "original"),
            MhlHashAction::Verified => write!(f, "verified"),
            MhlHashAction::Failed => write!(f, "failed"),
        }
    }
}

/// A single file hash entry in the manifest
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlHashEntry {
    /// Relative path from media root (POSIX separators)
    pub path: String,
    /// File size in bytes
    pub file_size: u64,
    /// File last modification date
    pub last_modified: DateTime<Utc>,
    /// Hash results (one per algorithm)
    pub hashes: Vec<MhlFileHash>,
}

/// A hash value for a specific algorithm within a file entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlFileHash {
    pub algorithm: HashAlgorithm,
    pub hex_digest: String,
    pub action: MhlHashAction,
    pub hash_date: DateTime<Utc>,
}

/// A directory hash entry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlDirectoryHashEntry {
    /// Relative path from media root
    pub path: String,
    pub last_modified: DateTime<Utc>,
    /// Hash of combined file content hashes
    pub content_hash: String,
    /// Hash of directory structure (filenames)
    pub structure_hash: String,
    pub hash_algorithm: HashAlgorithm,
    pub hash_date: DateTime<Utc>,
}

/// A complete MHL generation (manifest)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlGeneration {
    /// Generation number (1-based)
    pub generation: u32,
    /// Creation timestamp
    pub creation_date: DateTime<Utc>,
    /// Creator information
    pub creator_info: MhlCreatorInfo,
    /// Process type
    pub process_type: MhlProcessType,
    /// Root hash (content + structure)
    pub root_content_hash: Option<String>,
    pub root_structure_hash: Option<String>,
    /// Ignore patterns
    pub ignore_patterns: Vec<String>,
    /// File hash entries
    pub hash_entries: Vec<MhlHashEntry>,
    /// Directory hash entries
    pub directory_hashes: Vec<MhlDirectoryHashEntry>,
    /// Hash algorithm used
    pub hash_algorithm: HashAlgorithm,
}

/// Entry in the chain file
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlChainEntry {
    pub sequence_nr: u32,
    pub path: String,
    /// C4ID (SHA-512 encoded with the C4 base-58 alphabet) of the manifest file.
    pub reference_hash: String,
}

/// An MHL history (the ascmhl directory state)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MhlHistory {
    /// Root directory being tracked
    pub root_path: PathBuf,
    /// Name of the root directory (used in filenames)
    pub root_name: String,
    /// Chain entries (one per generation)
    pub chain: Vec<MhlChainEntry>,
}

impl MhlHistory {
    /// Get the path to the ascmhl directory
    pub fn ascmhl_dir(&self) -> PathBuf {
        self.root_path.join(ASCMHL_DIR_NAME)
    }

    /// Get the next generation number (saturating for display; use `checked_next_generation` when writing).
    pub fn next_generation(&self) -> u32 {
        self.chain
            .last()
            .map(|e| e.sequence_nr.saturating_add(1))
            .unwrap_or(1)
    }

    /// Checked next generation number for writing new manifests without overflow.
    pub fn checked_next_generation(&self) -> Result<u32> {
        match self.chain.last() {
            Some(entry) => entry
                .sequence_nr
                .checked_add(1)
                .context("ASC MHL generation sequence number overflow"),
            None => Ok(1),
        }
    }

    /// Generate the filename for a generation
    pub fn generation_filename(
        root_name: &str,
        generation: u32,
        timestamp: &DateTime<Utc>,
    ) -> String {
        format!(
            "{:04}_{}_{}Z.mhl",
            generation,
            root_name,
            timestamp.format("%Y-%m-%d_%H%M%S")
        )
    }
}

/// Ensure `<root>/ascmhl` is not a symbolic link and remains confined under `root`.
pub(crate) fn ensure_confined_ascmhl_dir(root_path: &Path) -> Result<PathBuf> {
    let canonical_root = std::fs::canonicalize(root_path)
        .with_context(|| format!("Failed to resolve MHL root: {}", root_path.display()))?;
    let ascmhl_dir = canonical_root.join(ASCMHL_DIR_NAME);
    if let Ok(meta) = std::fs::symlink_metadata(&ascmhl_dir) {
        if meta.file_type().is_symlink() {
            bail!(
                "ASC MHL directory must not be a symbolic link: {}",
                ascmhl_dir.display()
            );
        }
        if !meta.is_dir() {
            bail!(
                "ASC MHL path exists and is not a directory: {}",
                ascmhl_dir.display()
            );
        }
        let canonical_ascmhl = std::fs::canonicalize(&ascmhl_dir).with_context(|| {
            format!("Failed to resolve MHL directory: {}", ascmhl_dir.display())
        })?;
        if !canonical_ascmhl.starts_with(&canonical_root) {
            bail!(
                "ASC MHL directory escapes archive root: {}",
                ascmhl_dir.display()
            );
        }
        return Ok(canonical_ascmhl);
    }
    Ok(ascmhl_dir)
}

/// Preflight check before copying media: verifies that any existing ASC MHL
/// history at `root_path` is confined, C4-compatible, and intact so an
/// incompatible or tampered chain fails before a single media byte is written.
pub async fn preflight_append(root_path: &Path) -> Result<()> {
    let _ = load_or_create_history(root_path).await?;
    Ok(())
}

/// Create or load an MHL history for a root directory.
///
/// If the ascmhl directory exists, verifies confinement, rejects missing chains
/// in non-empty directories, rejects legacy SHA-256 chains, and verifies the
/// integrity of every existing generation before allowing an append.
pub async fn load_or_create_history(root_path: &Path) -> Result<MhlHistory> {
    let root_name = root_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("media")
        .to_string();

    let ascmhl_dir = ensure_confined_ascmhl_dir(root_path)?;

    if ascmhl_dir.exists() {
        let chain_path = ascmhl_dir.join(CHAIN_FILE_NAME);
        if let Ok(meta) = std::fs::symlink_metadata(&chain_path) {
            if meta.file_type().is_symlink() {
                bail!(
                    "ASC MHL chain file must not be a symbolic link: {}",
                    chain_path.display()
                );
            }
            let canonical_chain = std::fs::canonicalize(&chain_path)?;
            if !canonical_chain.starts_with(&ascmhl_dir) {
                bail!(
                    "ASC MHL chain file escapes ascmhl directory: {}",
                    chain_path.display()
                );
            }
            let chain = xml_writer::parse_chain_file(&canonical_chain).await?;
            for entry in &chain {
                let valid = verify_chain_entry(&ascmhl_dir, entry).await?;
                if !valid {
                    bail!(
                        "Existing ASC MHL generation {:04} failed chain verification; refusing to append",
                        entry.sequence_nr
                    );
                }
            }
            Ok(MhlHistory {
                root_path: root_path.to_path_buf(),
                root_name,
                chain,
            })
        } else {
            let mut entries = std::fs::read_dir(&ascmhl_dir).with_context(|| {
                format!(
                    "Failed to inspect existing ascmhl directory: {}",
                    ascmhl_dir.display()
                )
            })?;
            if entries.next().transpose()?.is_some() {
                bail!(
                    "Existing ascmhl directory is missing {} and is not empty; refusing to start a new chain",
                    CHAIN_FILE_NAME
                );
            }
            Ok(MhlHistory {
                root_path: root_path.to_path_buf(),
                root_name,
                chain: Vec::new(),
            })
        }
    } else {
        Ok(MhlHistory {
            root_path: root_path.to_path_buf(),
            root_name,
            chain: Vec::new(),
        })
    }
}

/// Create a new MHL generation for file hash results.
///
/// This is the main entry point after a copy/verify operation:
/// 1. Collects file hash results
/// 2. Computes root content/structure hashes
/// 3. Writes the manifest XML
/// 4. Updates the chain file
///
/// Returns the path to the new manifest file.
pub async fn create_generation(
    history: &mut MhlHistory,
    file_hashes: &HashMap<String, Vec<HashResult>>,
    file_metadata: &HashMap<String, (u64, DateTime<Utc>)>,
    process_type: MhlProcessType,
    config: &MhlConfig,
) -> Result<PathBuf> {
    let now = Utc::now();
    let generation_num = history.checked_next_generation()?;
    // Per ASC MHL v2.0, `action="verified"` is valid only for paths that already
    // exist in an earlier generation; newly added files in generation >= 2 must
    // carry `action="original"`.
    let mut previously_recorded = std::collections::HashSet::new();
    if !history.chain.is_empty() {
        let _ = verifier::visit_archive_generations(&history.root_path, |gen| {
            for entry in gen.entries {
                previously_recorded.insert(entry.path);
            }
            Ok(())
        });
    }

    // Build hash entries
    let mut hash_entries: Vec<MhlHashEntry> = Vec::new();
    let mut sorted_paths: Vec<&String> = file_hashes.keys().collect();
    sorted_paths.sort();

    for rel_path in sorted_paths {
        let results = &file_hashes[rel_path];
        let (file_size, last_modified) = file_metadata
            .get(rel_path.as_str())
            .copied()
            .unwrap_or((0, now));
        let action = if previously_recorded.contains(rel_path.as_str()) {
            MhlHashAction::Verified
        } else {
            MhlHashAction::Original
        };

        // Keep the public ASC MHL interoperable. BLAKE3 and SHA-256 are useful
        // evidence hashes, but are not hash formats exposed by the ASC reference
        // implementation and therefore stay in the checkpoint/evidence report.
        let hashes: Vec<MhlFileHash> = results
            .iter()
            .filter(|r| r.algorithm.is_asc_mhl_compatible())
            .map(|r| MhlFileHash {
                algorithm: r.algorithm,
                hex_digest: r.hex_digest.clone(),
                action,
                hash_date: now,
            })
            .collect();

        if hashes.is_empty() {
            anyhow::bail!(
                "No ASC MHL-compatible hash available for {} (XXH64 is required by default)",
                rel_path
            );
        }

        hash_entries.push(MhlHashEntry {
            path: rel_path.clone(),
            file_size,
            last_modified,
            hashes,
        });
    }

    // ASC MHL v2.0 `<roothash>` is optional (minOccurs="0") and requires full
    // recursive directory-tree hashes in the manifest's declared algorithm.
    // Omit `<roothash>` rather than emitting a synthetic or mislabeled digest.
    let generation = MhlGeneration {
        generation: generation_num,
        creation_date: now,
        creator_info: config.creator_info.clone(),
        process_type,
        root_content_hash: None,
        root_structure_hash: None,
        ignore_patterns: config.ignore_patterns.clone(),
        hash_entries,
        directory_hashes: Vec::new(),
        hash_algorithm: config.hash_format,
    };

    // Ensure ascmhl directory exists and stays confined under root_path
    let ascmhl_dir = ensure_confined_ascmhl_dir(&history.root_path)?;
    tokio::fs::create_dir_all(&ascmhl_dir)
        .await
        .context("Failed to create ascmhl directory")?;
    let ascmhl_dir = ensure_confined_ascmhl_dir(&history.root_path)?;

    // Write the manifest XML
    let filename = MhlHistory::generation_filename(&history.root_name, generation_num, &now);
    let manifest_path = ascmhl_dir.join(&filename);
    xml_writer::write_manifest(&manifest_path, &generation).await?;

    // ASC MHL directory chains always reference manifests with C4ID.
    let manifest_bytes = tokio::fs::read(&manifest_path).await?;
    let reference_hash = c4::hash_bytes(&manifest_bytes);

    // Update chain
    let chain_entry = MhlChainEntry {
        sequence_nr: generation_num,
        path: filename,
        reference_hash,
    };
    history.chain.push(chain_entry);

    // Write chain file
    let chain_path = ascmhl_dir.join(CHAIN_FILE_NAME);
    xml_writer::write_chain_file(&chain_path, &history.chain).await?;

    Ok(manifest_path)
}

/// Check if a relative path should be ignored based on patterns
pub fn should_ignore(rel_path: &str, patterns: &[String]) -> bool {
    let filename = Path::new(rel_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();

    for pattern in patterns {
        // Exact filename match
        if filename == *pattern {
            return true;
        }
        // Directory match (pattern ends with /): match whole path components only,
        // never arbitrary prefix collisions like `ascmhl_backup` or `ascmhl_notes.txt`.
        if let Some(dir_name) = pattern.strip_suffix('/') {
            if !dir_name.is_empty()
                && (rel_path == dir_name
                    || rel_path.starts_with(&format!("{dir_name}/"))
                    || rel_path.contains(&format!("/{dir_name}/"))
                    || rel_path.ends_with(&format!("/{dir_name}")))
            {
                return true;
            }
        }
        // Wildcard match: *.ext (suffix) or prefix.* (prefix)
        if let Some(suffix) = pattern.strip_prefix('*') {
            if filename.ends_with(suffix) {
                return true;
            }
        }
        if let Some(prefix) = pattern.strip_suffix('*') {
            if filename.starts_with(prefix) {
                return true;
            }
        }
    }
    false
}

/// Get the system hostname (cross-platform: works on macOS, Linux, and Windows)
fn get_hostname() -> Option<String> {
    use std::process::Command;
    // The `hostname` command is available on all major platforms
    Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
}

/// Verify a manifest file's integrity against its chain entry
pub async fn verify_chain_entry(ascmhl_dir: &Path, entry: &MhlChainEntry) -> Result<bool> {
    let manifest_path = verifier::resolve_chain_manifest_path(ascmhl_dir, &entry.path)?;
    let manifest_bytes = tokio::fs::read(&manifest_path).await?;
    let computed_hash = c4::hash_bytes(&manifest_bytes);
    Ok(computed_hash == entry.reference_hash)
}

/// Verify all chain entries in a history
pub async fn verify_chain(history: &MhlHistory) -> Result<Vec<(u32, bool)>> {
    let ascmhl_dir = history.ascmhl_dir();
    let mut results = Vec::new();

    for entry in &history.chain {
        let valid = verify_chain_entry(&ascmhl_dir, entry).await?;
        results.push((entry.sequence_nr, valid));
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_ignore_ds_store() {
        let patterns: Vec<String> = DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(should_ignore(".DS_Store", &patterns));
        assert!(should_ignore("Clips/.DS_Store", &patterns));
    }

    #[test]
    fn test_should_ignore_tmp_wildcard() {
        let patterns: Vec<String> = DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(should_ignore("file.tmp", &patterns));
        assert!(should_ignore("subdir/data.tmp", &patterns));
    }

    #[test]
    fn test_should_ignore_ascmhl_dir() {
        let patterns: Vec<String> = DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(should_ignore("ascmhl/0001_test.mhl", &patterns));
        assert!(should_ignore("ascmhl", &patterns));
    }

    #[test]
    fn test_should_not_ignore_normal_files() {
        let patterns: Vec<String> = DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(!should_ignore("Clips/A001C001.mov", &patterns));
        assert!(!should_ignore("Sidecar.txt", &patterns));
        assert!(!should_ignore("subfolder/data.r3d", &patterns));
    }

    #[test]
    fn test_generation_filename() {
        let ts = chrono::DateTime::parse_from_rfc3339("2024-01-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let filename = MhlHistory::generation_filename("A002R2EC", 1, &ts);
        assert_eq!(filename, "0001_A002R2EC_2024-01-15_120000Z.mhl");
    }

    #[test]
    fn test_generation_filename_multi_digit() {
        let ts = chrono::DateTime::parse_from_rfc3339("2024-12-31T23:59:59Z")
            .unwrap()
            .with_timezone(&Utc);
        let filename = MhlHistory::generation_filename("Card_A", 42, &ts);
        assert_eq!(filename, "0042_Card_A_2024-12-31_235959Z.mhl");
    }

    #[test]
    fn test_next_generation_empty() {
        let history = MhlHistory {
            root_path: PathBuf::from("/tmp/test"),
            root_name: "test".to_string(),
            chain: Vec::new(),
        };
        assert_eq!(history.next_generation(), 1);
    }

    #[test]
    fn test_next_generation_with_entries() {
        let history = MhlHistory {
            root_path: PathBuf::from("/tmp/test"),
            root_name: "test".to_string(),
            chain: vec![
                MhlChainEntry {
                    sequence_nr: 1,
                    path: "0001.mhl".to_string(),
                    reference_hash: "abc".to_string(),
                },
                MhlChainEntry {
                    sequence_nr: 2,
                    path: "0002.mhl".to_string(),
                    reference_hash: "def".to_string(),
                },
            ],
        };
        assert_eq!(history.next_generation(), 3);
    }

    #[test]
    fn test_should_ignore_does_not_exclude_similar_user_prefixes() {
        let patterns: Vec<String> = DEFAULT_IGNORE_PATTERNS
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(should_ignore("ascmhl", &patterns));
        assert!(should_ignore("ascmhl/0001.mhl", &patterns));
        assert!(should_ignore("nested/ascmhl/0001.mhl", &patterns));
        assert!(!should_ignore("ascmhl_backup/clip.mov", &patterns));
        assert!(!should_ignore("ascmhl_notes.txt", &patterns));
        assert!(!should_ignore("my_ascmhl/clip.mov", &patterns));
    }

    #[test]
    fn test_checked_next_generation_detects_overflow() {
        let history = MhlHistory {
            root_path: PathBuf::from("/tmp/test"),
            root_name: "test".to_string(),
            chain: vec![MhlChainEntry {
                sequence_nr: u32::MAX,
                path: "9999.mhl".to_string(),
                reference_hash: "c4".to_string(),
            }],
        };
        assert!(history.checked_next_generation().is_err());
    }

    #[test]
    fn test_default_config() {
        let config = MhlConfig::default();
        assert_eq!(config.creator_info.tool_name, "ProofCat");
        assert!(!config.ignore_patterns.is_empty());
        assert_eq!(config.hash_format, HashAlgorithm::XXH64);
    }

    #[tokio::test]
    async fn test_create_and_verify_generation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("MediaCard");
        tokio::fs::create_dir_all(&root).await.unwrap();

        // Create some test files
        tokio::fs::write(root.join("clip1.mov"), b"video data 1")
            .await
            .unwrap();
        tokio::fs::write(root.join("clip2.mov"), b"video data 2")
            .await
            .unwrap();

        let mut history = load_or_create_history(&root).await.unwrap();
        assert_eq!(history.next_generation(), 1);

        // Prepare file hashes (as if from copy engine)
        let mut file_hashes = HashMap::new();
        file_hashes.insert(
            "clip1.mov".to_string(),
            vec![HashResult {
                algorithm: HashAlgorithm::XXH64,
                hex_digest: "abc123def456".to_string(),
            }],
        );
        file_hashes.insert(
            "clip2.mov".to_string(),
            vec![HashResult {
                algorithm: HashAlgorithm::XXH64,
                hex_digest: "789xyz000111".to_string(),
            }],
        );

        let now = Utc::now();
        let mut file_metadata = HashMap::new();
        file_metadata.insert("clip1.mov".to_string(), (12u64, now));
        file_metadata.insert("clip2.mov".to_string(), (12u64, now));

        let config = MhlConfig::default();

        // Create first generation
        let manifest_path = create_generation(
            &mut history,
            &file_hashes,
            &file_metadata,
            MhlProcessType::Transfer,
            &config,
        )
        .await
        .unwrap();

        assert!(manifest_path.exists());
        assert_eq!(history.chain.len(), 1);
        assert_eq!(history.chain[0].sequence_nr, 1);

        // Verify chain integrity
        let chain_results = verify_chain(&history).await.unwrap();
        assert_eq!(chain_results.len(), 1);
        assert!(chain_results[0].1); // should be valid

        // Verify ascmhl directory structure
        let ascmhl_dir = root.join(ASCMHL_DIR_NAME);
        assert!(ascmhl_dir.exists());
        assert!(ascmhl_dir.join(CHAIN_FILE_NAME).exists());

        // Create second generation
        let manifest_path_2 = create_generation(
            &mut history,
            &file_hashes,
            &file_metadata,
            MhlProcessType::InPlace,
            &config,
        )
        .await
        .unwrap();

        assert!(manifest_path_2.exists());
        assert_eq!(history.chain.len(), 2);
        assert_eq!(history.chain[1].sequence_nr, 2);

        // Verify both chain entries
        let chain_results_2 = verify_chain(&history).await.unwrap();
        assert_eq!(chain_results_2.len(), 2);
        assert!(chain_results_2[0].1);
        assert!(chain_results_2[1].1);
    }

    #[tokio::test]
    async fn public_chain_verifier_rejects_manifest_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let ascmhl = dir.path().join("ascmhl");
        tokio::fs::create_dir(&ascmhl).await.unwrap();
        let outside = dir.path().join("outside.mhl");
        tokio::fs::write(&outside, b"outside").await.unwrap();
        let entry = MhlChainEntry {
            sequence_nr: 1,
            path: "../outside.mhl".to_string(),
            reference_hash: c4::hash_bytes(b"outside"),
        };

        let error = verify_chain_entry(&ascmhl, &entry).await.unwrap_err();
        assert!(error.to_string().contains("escapes ascmhl directory"));
    }

    #[tokio::test]
    async fn public_chain_entry_never_infers_sha256_from_digest_shape() {
        let dir = tempfile::tempdir().unwrap();
        let ascmhl = dir.path().join("ascmhl");
        tokio::fs::create_dir(&ascmhl).await.unwrap();
        tokio::fs::write(ascmhl.join("1.mhl"), b"manifest")
            .await
            .unwrap();
        use sha2::{Digest, Sha256};
        let mut sha = Sha256::new();
        sha.update(b"manifest");
        let entry = MhlChainEntry {
            sequence_nr: 1,
            path: "1.mhl".to_string(),
            reference_hash: format!("{:x}", sha.finalize()),
        };

        assert!(!verify_chain_entry(&ascmhl, &entry).await.unwrap());
    }

    #[tokio::test]
    async fn test_load_existing_history() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("TestMedia");
        tokio::fs::create_dir_all(&root).await.unwrap();

        // Create a history with one generation
        let mut history = load_or_create_history(&root).await.unwrap();
        let mut file_hashes = HashMap::new();
        file_hashes.insert(
            "test.mov".to_string(),
            vec![HashResult {
                algorithm: HashAlgorithm::XXH64,
                hex_digest: "aabbccdd".to_string(),
            }],
        );
        let mut file_metadata = HashMap::new();
        file_metadata.insert("test.mov".to_string(), (8u64, Utc::now()));

        create_generation(
            &mut history,
            &file_hashes,
            &file_metadata,
            MhlProcessType::Transfer,
            &MhlConfig::default(),
        )
        .await
        .unwrap();

        // Reload the history from disk
        let loaded = load_or_create_history(&root).await.unwrap();
        assert_eq!(loaded.chain.len(), 1);
        assert_eq!(loaded.chain[0].sequence_nr, 1);
        assert_eq!(loaded.next_generation(), 2);
    }

    #[tokio::test]
    async fn test_chain_tamper_detection() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("SecureMedia");
        tokio::fs::create_dir_all(&root).await.unwrap();

        let mut history = load_or_create_history(&root).await.unwrap();
        let mut file_hashes = HashMap::new();
        file_hashes.insert(
            "clip.mov".to_string(),
            vec![HashResult {
                algorithm: HashAlgorithm::XXH64,
                hex_digest: "feedface".to_string(),
            }],
        );
        let mut file_metadata = HashMap::new();
        file_metadata.insert("clip.mov".to_string(), (4u64, Utc::now()));

        let manifest_path = create_generation(
            &mut history,
            &file_hashes,
            &file_metadata,
            MhlProcessType::Transfer,
            &MhlConfig::default(),
        )
        .await
        .unwrap();

        // Tamper with the manifest
        let mut content = tokio::fs::read_to_string(&manifest_path).await.unwrap();
        content = content.replace("feedface", "deadbeef");
        tokio::fs::write(&manifest_path, content).await.unwrap();

        // Chain verification should detect tampering
        let results = verify_chain(&history).await.unwrap();
        assert!(!results[0].1); // should fail

        // Loading history for append must also refuse tampered chain
        let err = load_or_create_history(&root).await.unwrap_err();
        assert!(err.to_string().contains("failed chain verification"));
    }

    #[tokio::test]
    async fn test_load_history_refuses_orphan_ascmhl_without_chain() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("OrphanMedia");
        let ascmhl = root.join(ASCMHL_DIR_NAME);
        tokio::fs::create_dir_all(&ascmhl).await.unwrap();
        tokio::fs::write(ascmhl.join("0001_orphan.mhl"), b"<hashlist/>")
            .await
            .unwrap();

        let err = load_or_create_history(&root).await.unwrap_err();
        assert!(err.to_string().contains("missing ascmhl_chain.xml"));
    }

    #[tokio::test]
    async fn test_generated_manifest_omits_mislabeled_roothash() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("CleanRoot");
        tokio::fs::create_dir_all(&root).await.unwrap();

        let mut history = load_or_create_history(&root).await.unwrap();
        let mut file_hashes = HashMap::new();
        file_hashes.insert(
            "clip.mov".to_string(),
            vec![HashResult {
                algorithm: HashAlgorithm::XXH64,
                hex_digest: "0ea03b369a463d9d".to_string(),
            }],
        );
        let mut file_metadata = HashMap::new();
        file_metadata.insert("clip.mov".to_string(), (4u64, Utc::now()));

        let manifest_path = create_generation(
            &mut history,
            &file_hashes,
            &file_metadata,
            MhlProcessType::Transfer,
            &MhlConfig::default(),
        )
        .await
        .unwrap();
        let xml = tokio::fs::read_to_string(&manifest_path).await.unwrap();
        assert!(!xml.contains("<roothash>"));
        assert!(xml.contains("0ea03b369a463d9d"));
    }
}

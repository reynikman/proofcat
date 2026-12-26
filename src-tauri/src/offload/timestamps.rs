//! Original timestamps — the archive keeps the clock the camera wrote.
//!
//! A copy that renames every folder to "today" loses the one piece of ordering
//! a card carries for free: when the shoot happened. File modification times
//! already survive the copy (the atomic writer stamps them before its durable
//! sync). What did not survive is everything else — directory dates, which the
//! copy itself moves forward every time it writes a file, and creation dates,
//! which the filesystem sets to "now" on every new file.
//!
//! Boundaries (roadmap, v0.4):
//! - a timestamp is metadata, never evidence. Nothing here can fail a job or
//!   raise a verdict: a date that could not be restored is a warning, and the
//!   archive is still `ARCHIVE_VERIFIED` on its hashes. It can only withhold
//!   `SAFE_TO_FORMAT`, through the existing zero-warnings rule — the safe
//!   direction, and never the other way round.
//! - directory dates are restored strictly below the destination root. The root
//!   is the operator's own folder, often shared by several cards, and the ASC
//!   MHL chain is written into it after every copy — stamping it with one
//!   card's date would be a claim about a folder this job does not own.
//! - a directory missing at the destination is created only when the matching
//!   source directory holds no files at all. An empty folder in an archive
//!   reads as "nothing was shot here"; inventing one over files that failed to
//!   copy would turn a reported failure into a silent, plausible-looking gap.
//! - creation time is preserved where the platform can express it (macOS,
//!   Windows). Linux has no portable setter, so `CREATION_TIME_SUPPORTED` says
//!   so up front instead of failing once per file.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

/// Whether this platform can set a creation time at all.
pub const CREATION_TIME_SUPPORTED: bool = cfg!(any(target_os = "macos", windows));

fn creation_time_support_warning_for(supported: bool) -> Option<&'static str> {
    (!supported).then_some(
        "Creation timestamps cannot be preserved on this platform; SAFE_TO_FORMAT is unavailable",
    )
}

/// One job-level warning on platforms without a creation-time setter. This is
/// deliberately not emitted once per file.
pub fn creation_time_support_warning() -> Option<&'static str> {
    creation_time_support_warning_for(CREATION_TIME_SUPPORTED)
}

/// A write-protected destination fails every folder in the tree. The exact
/// count is what the operator needs; the names are examples, so only a handful
/// reach the evidence snapshot.
const MAX_REPORTED_FAILURES: usize = 5;

/// A directory found by the source scan, with the clock it carried there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDirectory {
    pub rel_path: String,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
}

/// One directory to touch at a destination, in the order it must be touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryAction {
    pub rel_path: String,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub create_if_missing: bool,
}

/// What a restore actually did at one destination.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Folders that now carry the date their source carried.
    pub restored: usize,
    pub failed: usize,
    pub warnings: Vec<String>,
}

/// Order the directories of one source tree for restoring.
///
/// Deepest first: writing a file into a directory — or creating a child inside
/// it — moves that directory's modification time forward again, so a parent
/// stamped before its children is wrong the moment the next child lands. Equal
/// depths keep relative-path order so two runs over the same card produce the
/// same sequence.
pub fn plan_restore(
    directories: &[SourceDirectory],
    file_paths: &[String],
) -> Vec<DirectoryAction> {
    let mut holds_file: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for path in file_paths {
        let mut rest = path.as_str();
        while let Some((parent, _)) = rest.rsplit_once('/') {
            if !holds_file.insert(parent) {
                break;
            }
            rest = parent;
        }
    }

    let mut actions: Vec<DirectoryAction> = directories
        .iter()
        .filter(|directory| !directory.rel_path.is_empty() && directory.rel_path != ".")
        .map(|directory| DirectoryAction {
            rel_path: directory.rel_path.clone(),
            modified: directory.modified,
            created: directory.created,
            create_if_missing: !holds_file.contains(directory.rel_path.as_str()),
        })
        .collect();
    actions.sort_by(|a, b| {
        depth(&b.rel_path)
            .cmp(&depth(&a.rel_path))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    actions
}

fn depth(rel_path: &str) -> usize {
    rel_path.split('/').count()
}

/// Reject symbolic links and (on Windows) reparse points such as directory junctions.
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

/// Verify that `candidate` stays strictly within `root` with no symbolic link
/// or Windows reparse-point components anywhere between `root` and `candidate`.
pub fn verify_confined_path(root: &Path, candidate: &Path) -> std::io::Result<PathBuf> {
    let canonical_root = std::fs::canonicalize(root)?;
    let relative = candidate
        .strip_prefix(root)
        .or_else(|_| candidate.strip_prefix(&canonical_root))
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "path is outside the destination root",
            )
        })?;
    if relative.as_os_str().is_empty() {
        return Ok(canonical_root);
    }
    let mut cursor = canonical_root.clone();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                cursor.push(part);
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if is_symlink_or_reparse(&meta) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "path traverses a symbolic link or reparse point",
                            ));
                        }
                        let canonical_step = std::fs::canonicalize(&cursor)?;
                        if !canonical_step.starts_with(&canonical_root) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "path escapes the destination root",
                            ));
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "path contains non-portable traversal components",
                ));
            }
        }
    }
    Ok(cursor)
}

/// Create missing directories under `root` one component at a time while
/// verifying no existing component is a symlink or escapes `root`.
pub(crate) fn create_confined_dir_all(root: &Path, target_dir: &Path) -> std::io::Result<PathBuf> {
    let canonical_root = std::fs::canonicalize(root)?;
    let relative = target_dir
        .strip_prefix(root)
        .or_else(|_| target_dir.strip_prefix(&canonical_root))
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "directory is outside the destination root",
            )
        })?;
    let mut cursor = canonical_root.clone();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                cursor.push(part);
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if is_symlink_or_reparse(&meta) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "directory traverses a symbolic link or reparse point",
                            ));
                        }
                        if !meta.is_dir() {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::AlreadyExists,
                                "expected directory component, found non-directory",
                            ));
                        }
                        let canonical_step = std::fs::canonicalize(&cursor)?;
                        if !canonical_step.starts_with(&canonical_root) {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "directory escapes the destination root",
                            ));
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        std::fs::create_dir(&cursor)?;
                    }
                    Err(err) => return Err(err),
                }
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "directory contains non-portable traversal components",
                ));
            }
        }
    }
    Ok(cursor)
}

/// Relative paths are POSIX by construction (the scan validates them), so they
/// are joined component by component rather than handed to `Path::join` whole.
fn confined_destination_path(root: &Path, rel_path: &str) -> std::io::Result<PathBuf> {
    let relative = Path::new(rel_path);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "timestamp path is not a portable relative path",
        ));
    }
    let candidate = root.join(relative);
    verify_confined_path(root, &candidate)
}

/// Give a destination tree the dates its source carried.
///
/// Every failure is collected, never propagated: the bytes are already written,
/// hashed and read back by the time this runs, and a filesystem that refuses to
/// backdate a folder must not be able to turn a verified archive into a failed
/// job.
pub fn restore_directories(destination_root: &Path, actions: &[DirectoryAction]) -> RestoreOutcome {
    let mut outcome = RestoreOutcome::default();
    let mut failed_rel_paths = std::collections::HashSet::new();
    create_missing_directories(
        destination_root,
        actions,
        &mut outcome,
        &mut failed_rel_paths,
    );

    for action in actions {
        if failed_rel_paths.contains(&action.rel_path) {
            continue;
        }
        let path = match confined_destination_path(destination_root, &action.rel_path) {
            Ok(path) => path,
            Err(error) => {
                failed_rel_paths.insert(action.rel_path.clone());
                record_failure(
                    &mut outcome,
                    format!("Could not restore folder {}: {error}", action.rel_path),
                );
                continue;
            }
        };
        if !path.is_dir() {
            // Either its files did not land — that failure is already reported,
            // and an empty folder here would quietly contradict it — or the pass
            // above already recorded why the folder could not be placed.
            continue;
        }

        let mut errors = Vec::new();
        if let Some(created) = action.created {
            if CREATION_TIME_SUPPORTED {
                if let Err(error) = set_created(&path, created) {
                    errors.push(format!("creation date: {error}"));
                }
            }
        }
        if let Some(modified) = action.modified {
            if let Err(error) = set_modified(&path, modified) {
                errors.push(format!("modification date: {error}"));
            }
        }
        if errors.is_empty() {
            outcome.restored += 1;
        } else {
            failed_rel_paths.insert(action.rel_path.clone());
            record_failure(
                &mut outcome,
                format!(
                    "Could not restore folder dates for {}: {}",
                    action.rel_path,
                    errors.join("; ")
                ),
            );
        }
    }
    if outcome.failed > outcome.warnings.len() {
        outcome.warnings.push(format!(
            "{} more folder dates could not be restored",
            outcome.failed - MAX_REPORTED_FAILURES
        ));
    }
    outcome
}

/// Place the empty folders the card carried, shallowest first.
///
/// Never `create_dir_all`. The restore order is deepest-first, so a deeper empty
/// folder is reached before its parent; `create_dir_all` would silently create
/// that parent too — including the one `create_if_missing` had just refused
/// because its files failed to copy. The folder would then already exist when
/// its own action came round, and would be stamped with the card's date: a
/// reported failure turned back into a plausible-looking gap, which is exactly
/// what this module promises never to do. Creating shallowest-first with
/// `create_dir` means a refused parent stays absent and says so.
fn create_missing_directories(
    destination_root: &Path,
    actions: &[DirectoryAction],
    outcome: &mut RestoreOutcome,
    failed_rel_paths: &mut std::collections::HashSet<String>,
) {
    let mut creations: Vec<&DirectoryAction> = actions
        .iter()
        .filter(|action| action.create_if_missing)
        .collect();
    creations.sort_by(|a, b| {
        depth(&a.rel_path)
            .cmp(&depth(&b.rel_path))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });

    for action in creations {
        let path = match confined_destination_path(destination_root, &action.rel_path) {
            Ok(path) => path,
            Err(error) => {
                failed_rel_paths.insert(action.rel_path.clone());
                record_failure(
                    outcome,
                    format!("Could not restore folder {}: {error}", action.rel_path),
                );
                continue;
            }
        };
        if path.is_dir() {
            continue;
        }
        if let Err(error) = std::fs::create_dir(&path) {
            failed_rel_paths.insert(action.rel_path.clone());
            record_failure(
                outcome,
                format!(
                    "Could not recreate empty folder {}: {error}",
                    action.rel_path
                ),
            );
        }
    }
}

fn record_failure(outcome: &mut RestoreOutcome, warning: String) {
    outcome.failed += 1;
    if outcome.warnings.len() < MAX_REPORTED_FAILURES {
        outcome.warnings.push(warning);
    }
}

/// Set a modification time on a file or a directory.
pub fn set_modified(path: &Path, modified: SystemTime) -> std::io::Result<()> {
    filetime::set_file_mtime(path, filetime::FileTime::from_system_time(modified))
}

/// Restore metadata on an already verified destination file. Errors are
/// returned as warnings: callers must keep byte-integrity success separate from
/// metadata preservation while still withholding `SAFE_TO_FORMAT`.
pub fn restore_file_times(
    path: &Path,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
) -> Vec<String> {
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| is_symlink_or_reparse(&metadata)) {
        return vec![format!(
            "Could not preserve timestamps for {}: destination is a symbolic link or reparse point",
            path.display()
        )];
    }
    let mut errors = Vec::new();
    if let Some(modified) = modified {
        if let Err(error) = set_modified(path, modified) {
            errors.push(format!("modification time: {error}"));
        }
    }
    if CREATION_TIME_SUPPORTED {
        if let Some(created) = created {
            if let Err(error) = set_created(path, created) {
                errors.push(format!("creation time: {error}"));
            }
        }
    }
    if errors.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "Could not preserve timestamps for {}: {}",
            path.display(),
            errors.join("; ")
        )]
    }
}

/// Set a creation time on a file or a directory.
///
/// Callers gate on [`CREATION_TIME_SUPPORTED`]; on a platform without a setter
/// this reports `Unsupported` rather than pretending to have succeeded.
#[cfg(target_os = "macos")]
pub fn set_created(path: &Path, created: SystemTime) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path contains an interior NUL byte",
        )
    })?;
    let mut attributes: libc::attrlist = unsafe { std::mem::zeroed() };
    attributes.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
    attributes.commonattr = libc::ATTR_CMN_CRTIME;
    let mut value = unix_timespec(created);
    // FSOPT_NOFOLLOW: the source scan refuses symlinks, so a link that turns up
    // under a destination path is not this job's to write through.
    let result = unsafe {
        libc::setattrlist(
            c_path.as_ptr(),
            (&mut attributes as *mut libc::attrlist).cast(),
            (&mut value as *mut libc::timespec).cast(),
            std::mem::size_of::<libc::timespec>(),
            libc::FSOPT_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// A `timespec` keeps seconds and nanoseconds separately, and the nanosecond
/// field must stay in `0..1_000_000_000` even for a date before 1970 — so a
/// pre-epoch date borrows a second instead of carrying a negative remainder.
#[cfg(target_os = "macos")]
fn unix_timespec(time: SystemTime) -> libc::timespec {
    let (seconds, nanoseconds) = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => (since.as_secs() as i64, since.subsec_nanos() as i64),
        Err(error) => {
            let before = error.duration();
            if before.subsec_nanos() == 0 {
                (-(before.as_secs() as i64), 0)
            } else {
                (
                    -(before.as_secs() as i64) - 1,
                    1_000_000_000 - before.subsec_nanos() as i64,
                )
            }
        }
    };
    libc::timespec {
        tv_sec: seconds as libc::time_t,
        tv_nsec: nanoseconds as _,
    }
}

#[cfg(windows)]
pub fn set_created(path: &Path, created: SystemTime) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, SetFileTime, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
    };

    if std::fs::symlink_metadata(path).is_ok_and(|meta| is_symlink_or_reparse(&meta)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "timestamp path is a symbolic link or reparse point",
        ));
    }

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // FILE_FLAG_BACKUP_SEMANTICS is what makes a directory openable at all;
    // FILE_FLAG_OPEN_REPARSE_POINT ensures CreateFileW never silently follows
    // a junction or symlink to a target outside the destination root.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|error| std::io::Error::other(error.to_string()))?;
    let value = windows_filetime(created)?;
    let result = unsafe { SetFileTime(handle, Some(&value), None, None) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    result.map_err(|error| std::io::Error::other(error.to_string()))
}

/// `FILETIME` counts 100-nanosecond intervals from 1601-01-01, so a Unix time
/// has to cross an epoch that is itself before the Unix one. Checked signed
/// arithmetic prevents overflow on extreme timestamps while preserving pre-1970 dates.
#[cfg(windows)]
fn windows_filetime(time: SystemTime) -> std::io::Result<windows::Win32::Foundation::FILETIME> {
    const EPOCH_DIFFERENCE_SECONDS: i64 = 11_644_473_600;
    const TICKS_PER_SECOND: i64 = 10_000_000;
    let intervals = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => {
            let secs = i64::try_from(since.as_secs()).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp out of range")
            })?;
            let total_secs = secs.checked_add(EPOCH_DIFFERENCE_SECONDS).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp overflow")
            })?;
            let ticks = total_secs.checked_mul(TICKS_PER_SECOND).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp overflow")
            })?;
            ticks
                .checked_add(i64::from(since.subsec_nanos() / 100))
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp overflow")
                })?
        }
        Err(error) => {
            let before = error.duration();
            let secs = i64::try_from(before.as_secs()).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp out of range")
            })?;
            let total_secs = EPOCH_DIFFERENCE_SECONDS.checked_sub(secs).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp underflow")
            })?;
            let ticks = total_secs.checked_mul(TICKS_PER_SECOND).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp underflow")
            })?;
            ticks
                .checked_sub(i64::from(before.subsec_nanos() / 100))
                .ok_or_else(|| {
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "timestamp underflow")
                })?
        }
    };
    if intervals < 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "timestamp precedes Windows FILETIME epoch (1601-01-01)",
        ));
    }
    let intervals = intervals as u64;
    Ok(windows::Win32::Foundation::FILETIME {
        dwLowDateTime: intervals as u32,
        dwHighDateTime: (intervals >> 32) as u32,
    })
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn set_created(_path: &Path, _created: SystemTime) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "this platform has no creation-time setter",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    fn directory(rel_path: &str, seconds: u64) -> SourceDirectory {
        SourceDirectory {
            rel_path: rel_path.into(),
            modified: Some(UNIX_EPOCH + Duration::from_secs(seconds)),
            created: Some(UNIX_EPOCH + Duration::from_secs(seconds)),
        }
    }

    fn modified_seconds(path: &Path) -> i64 {
        filetime::FileTime::from_last_modification_time(&std::fs::metadata(path).unwrap())
            .unix_seconds()
    }

    #[test]
    fn a_parent_is_touched_only_after_everything_inside_it() {
        let directories = [
            directory("A001", 1_700_000_000),
            directory("A001/CLIP", 1_700_000_100),
            directory("A001/CLIP/A001C001", 1_700_000_200),
            directory("B002", 1_700_000_300),
        ];
        let order: Vec<String> = plan_restore(&directories, &[])
            .into_iter()
            .map(|action| action.rel_path)
            .collect();
        assert_eq!(order, ["A001/CLIP/A001C001", "A001/CLIP", "A001", "B002"]);
    }

    #[test]
    fn the_destination_root_is_never_given_the_cards_clock() {
        let destination = tempfile::tempdir().unwrap();
        std::fs::create_dir(destination.path().join("A001")).unwrap();
        let root_before = modified_seconds(destination.path());

        // A scan that somehow yields the root itself must not stamp it: the
        // root belongs to the operator, not to this card.
        let directories = [
            directory("", 1_000_000_000),
            directory("A001", 1_000_000_000),
        ];
        let actions = plan_restore(&directories, &[]);
        assert_eq!(actions.len(), 1);
        restore_directories(destination.path(), &actions);

        assert_eq!(modified_seconds(destination.path()), root_before);
        assert_eq!(
            modified_seconds(&destination.path().join("A001")),
            1_000_000_000
        );
    }

    #[test]
    fn writing_into_a_folder_moves_its_clock_and_the_restore_moves_it_back() {
        let destination = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(destination.path().join("A001/CLIP")).unwrap();
        std::fs::write(destination.path().join("A001/CLIP/A001C001.mov"), b"media").unwrap();
        assert!(modified_seconds(&destination.path().join("A001/CLIP")) > 1_600_000_000);

        let directories = [
            directory("A001", 1_500_000_000),
            directory("A001/CLIP", 1_500_000_042),
        ];
        let files = ["A001/CLIP/A001C001.mov".to_string()];
        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &files));

        assert_eq!(outcome.restored, 2);
        assert_eq!(outcome.failed, 0);
        assert_eq!(
            modified_seconds(&destination.path().join("A001/CLIP")),
            1_500_000_042
        );
        assert_eq!(
            modified_seconds(&destination.path().join("A001")),
            1_500_000_000
        );
    }

    #[test]
    fn an_empty_card_folder_reaches_the_archive_with_its_date() {
        let destination = tempfile::tempdir().unwrap();
        // Cards ship empty folders — a MISC or an unused reel slot is still
        // part of the tree the offload promises to preserve.
        let directories = [
            directory("A001", 1_400_000_000),
            directory("A001/MISC", 1_400_000_007),
        ];
        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &[]));

        assert_eq!(outcome.restored, 2);
        assert!(destination.path().join("A001/MISC").is_dir());
        assert_eq!(
            modified_seconds(&destination.path().join("A001/MISC")),
            1_400_000_007
        );
    }

    #[test]
    fn a_folder_missing_because_its_files_failed_is_not_invented() {
        let destination = tempfile::tempdir().unwrap();
        let directories = [
            directory("A001", 1_400_000_000),
            directory("A001/CLIP", 1_400_000_000),
        ];
        let files = ["A001/CLIP/A001C001.mov".to_string()];
        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &files));

        assert_eq!(outcome.restored, 0);
        assert_eq!(outcome.failed, 0);
        assert!(!destination.path().join("A001").exists());
    }

    #[test]
    fn an_empty_subfolder_cannot_invent_the_parent_whose_files_failed() {
        // A001/MISC is a real empty folder the card carried, so it may be
        // placed. A001 holds clips and none of them landed, so it must stay
        // absent — an A001 dated to the shoot day, holding one empty folder,
        // reads as a successful archive of a card that was never copied.
        let destination = tempfile::tempdir().unwrap();
        let directories = [
            directory("A001", 1_400_000_000),
            directory("A001/CLIP", 1_400_000_000),
            directory("A001/MISC", 1_400_000_000),
        ];
        let files = ["A001/CLIP/A001C001.mov".to_string()];

        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &files));

        assert!(!destination.path().join("A001").exists());
        assert_eq!(outcome.restored, 0);
        assert_eq!(outcome.failed, 1);
    }

    #[test]
    fn a_nested_empty_folder_still_arrives_with_every_date_it_carried() {
        // The mirror of the case above: nothing here failed, so the whole empty
        // branch belongs in the archive, parent included.
        let destination = tempfile::tempdir().unwrap();
        let directories = [
            directory("A001", 1_400_000_000),
            directory("A001/MISC", 1_500_000_000),
        ];

        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &[]));

        assert_eq!(outcome.failed, 0);
        assert_eq!(outcome.restored, 2);
        assert_eq!(
            modified_seconds(&destination.path().join("A001")),
            1_400_000_000
        );
        assert_eq!(
            modified_seconds(&destination.path().join("A001/MISC")),
            1_500_000_000
        );
    }

    #[cfg(unix)]
    #[test]
    fn destination_symlink_cannot_redirect_timestamp_restore_outside_root() {
        let destination = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let original = UNIX_EPOCH + Duration::from_secs(1_100_000_000);
        let forged = UNIX_EPOCH + Duration::from_secs(1_200_000_000);
        set_modified(outside.path(), original).unwrap();
        std::os::unix::fs::symlink(outside.path(), destination.path().join("A001")).unwrap();
        let actions = [DirectoryAction {
            rel_path: "A001".into(),
            modified: Some(forged),
            created: None,
            create_if_missing: false,
        }];

        let outcome = restore_directories(destination.path(), &actions);
        assert_eq!(outcome.failed, 1);
        assert_eq!(modified_seconds(outside.path()), 1_100_000_000);
    }

    #[test]
    fn parent_path_cannot_redirect_timestamp_restore_outside_root() {
        let parent = tempfile::tempdir().unwrap();
        let destination = parent.path().join("destination");
        std::fs::create_dir(&destination).unwrap();
        let outside = parent.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        set_modified(&outside, UNIX_EPOCH + Duration::from_secs(1_100_000_000)).unwrap();
        let actions = [DirectoryAction {
            rel_path: "../outside".into(),
            modified: Some(UNIX_EPOCH + Duration::from_secs(1_200_000_000)),
            created: None,
            create_if_missing: false,
        }];

        let outcome = restore_directories(&destination, &actions);
        assert_eq!(outcome.failed, 1);
        assert_eq!(modified_seconds(&outside), 1_100_000_000);
    }

    #[test]
    fn a_folder_that_cannot_be_restored_is_a_warning_not_a_failure() {
        let destination = tempfile::tempdir().unwrap();
        // Something else already owns that name, and it is not a folder.
        std::fs::write(destination.path().join("A001"), b"not a folder").unwrap();
        let directories = [
            directory("A001", 1_300_000_000),
            directory("B002", 1_300_000_500),
        ];
        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &[]));

        assert_eq!(outcome.failed, 1);
        assert_eq!(outcome.warnings.len(), 1);
        assert!(outcome.warnings[0].contains("A001"));
        // The rest of the tree is still restored.
        assert_eq!(outcome.restored, 1);
        assert_eq!(
            modified_seconds(&destination.path().join("B002")),
            1_300_000_500
        );
    }

    #[test]
    fn one_broken_destination_cannot_flood_the_evidence_with_warnings() {
        let destination = tempfile::tempdir().unwrap();
        let mut directories = Vec::new();
        for index in 0..MAX_REPORTED_FAILURES + 5 {
            let name = format!("A{index:03}");
            std::fs::write(destination.path().join(&name), b"not a folder").unwrap();
            directories.push(directory(&name, 1_300_000_000));
        }
        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &[]));

        assert_eq!(outcome.failed, MAX_REPORTED_FAILURES + 5);
        assert_eq!(outcome.warnings.len(), MAX_REPORTED_FAILURES + 1);
        assert_eq!(
            outcome.warnings.last().unwrap(),
            "5 more folder dates could not be restored"
        );
    }

    #[test]
    fn a_folder_keeps_the_creation_date_its_card_carried() {
        if !CREATION_TIME_SUPPORTED {
            return;
        }
        let destination = tempfile::tempdir().unwrap();
        let expected = UNIX_EPOCH + Duration::from_secs(1_200_000_000);
        let directories = [SourceDirectory {
            rel_path: "A001".into(),
            modified: Some(expected),
            created: Some(expected),
        }];
        let outcome = restore_directories(destination.path(), &plan_restore(&directories, &[]));

        assert_eq!(outcome.failed, 0);
        let created = std::fs::metadata(destination.path().join("A001"))
            .unwrap()
            .created()
            .unwrap();
        assert_eq!(
            created.duration_since(UNIX_EPOCH).unwrap().as_secs(),
            1_200_000_000
        );
    }

    #[test]
    fn unsupported_creation_time_is_reported_once_up_front() {
        assert!(creation_time_support_warning_for(true).is_none());
        assert_eq!(
            creation_time_support_warning_for(false),
            Some(
                "Creation timestamps cannot be preserved on this platform; SAFE_TO_FORMAT is unavailable"
            )
        );
    }

    #[test]
    fn a_date_before_1970_does_not_wrap_into_the_future() {
        // A card with a dead clock battery reports 1969. The conversion has to
        // stay signed, or the folder lands somewhere in the year 2500.
        let before_epoch = UNIX_EPOCH - Duration::from_nanos(1_500_000_000);
        #[cfg(target_os = "macos")]
        {
            let value = unix_timespec(before_epoch);
            assert_eq!(value.tv_sec, -2);
            assert_eq!(value.tv_nsec, 500_000_000);
        }
        #[cfg(windows)]
        {
            let value = windows_filetime(before_epoch).unwrap();
            let intervals = ((value.dwHighDateTime as u64) << 32) | value.dwLowDateTime as u64;
            assert_eq!(intervals, 11_644_473_600 * 10_000_000 - 15_000_000);
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            let _ = before_epoch;
        }
    }
}

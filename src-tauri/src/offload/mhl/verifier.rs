// Ported from DIT-Pro (https://github.com/WillZ5/DIT-Pro), MIT License,
// Copyright (c) 2026 WillZ. See repository NOTICE. Adapted for Meta Report offload mode.

//! Application-level ASC MHL verification.
//!
//! Verifies both the `ascmhl_chain.xml` chain references and, unless requested
//! otherwise, recomputes media file hashes from MHL manifests.

use anyhow::{bail, Context, Result};
use quick_xml::events::Event;
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::NsReader;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crate::offload::hash_engine::{self, HashAlgorithm, HashControl, HashEngineConfig};

use super::{ASCMHL_DIR_NAME, CHAIN_FILE_NAME};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MhlVerifyOptions {
    #[serde(default)]
    pub chain_only: bool,
    #[serde(default)]
    pub verify_all_generations: bool,
    #[serde(default)]
    pub generation: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MhlVerifyReport {
    pub summary: MhlVerifySummary,
    pub chain_results: Vec<MhlChainCheckResult>,
    pub issues: Vec<MhlVerifyIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MhlVerifySummary {
    pub path: String,
    pub mode: String,
    pub success: bool,
    pub chain_only: bool,
    pub chain_entries: usize,
    pub chain_valid: usize,
    pub chain_invalid: usize,
    pub total_files: usize,
    pub passed: usize,
    pub failed: usize,
    pub missing: usize,
    pub errors: usize,
    pub verified_generations: Vec<u32>,
    pub duration_secs: f64,
}

impl MhlVerifySummary {
    fn new(path: &Path, mode: &str, chain_only: bool) -> Self {
        Self {
            path: path.to_string_lossy().to_string(),
            mode: mode.to_string(),
            success: false,
            chain_only,
            chain_entries: 0,
            chain_valid: 0,
            chain_invalid: 0,
            total_files: 0,
            passed: 0,
            failed: 0,
            missing: 0,
            errors: 0,
            verified_generations: Vec::new(),
            duration_secs: 0.0,
        }
    }

    fn finalize(&mut self, elapsed: f64) {
        self.duration_secs = elapsed;
        let base_ok =
            self.chain_invalid == 0 && self.failed == 0 && self.missing == 0 && self.errors == 0;
        self.success = if self.chain_only {
            if self.mode == "manifest" {
                base_ok && self.total_files > 0
            } else {
                base_ok && self.chain_entries > 0 && self.chain_valid == self.chain_entries
            }
        } else {
            base_ok && self.total_files > 0 && self.passed > 0
        };
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MhlChainCheckResult {
    pub generation: u32,
    pub manifest_path: String,
    pub expected_hash: String,
    pub actual_hash: Option<String>,
    pub valid: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MhlVerifyIssue {
    pub kind: String,
    pub message: String,
    pub generation: Option<u32>,
    pub rel_path: Option<String>,
    pub manifest_path: Option<String>,
    pub algorithm: Option<HashAlgorithm>,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

/// One file exactly as a manifest generation recorded it. Reading these is a
/// metadata-only operation: no media byte is hashed, unlike verification.
#[derive(Debug, Clone)]
pub struct ManifestFileEntry {
    pub path: String,
    /// `size` attribute of `<path>`. Optional in the schema, so a manifest that
    /// omits it must not be read as "size 0".
    pub size: Option<u64>,
    pub hashes: HashMap<HashAlgorithm, String>,
}

/// What a manifest says about itself: when it was written, by what tool and as
/// what kind of process. Every field is optional because a conforming manifest
/// written elsewhere may omit it, and an absent field must stay absent rather
/// than become a plausible-looking default.
#[derive(Debug, Clone, Default)]
pub struct ManifestMeta {
    pub created_at: Option<String>,
    pub tool: Option<String>,
    pub process: Option<String>,
}

/// One generation of a destination's chain, manifest entries included.
#[derive(Debug, Clone)]
pub struct ArchiveGeneration {
    pub generation: u32,
    pub manifest_path: PathBuf,
    pub meta: ManifestMeta,
    pub entries: Vec<ManifestFileEntry>,
}

/// Hard limits turn hostile or accidentally enormous XML into a clear error
/// instead of allowing one request to exhaust the desktop process.
pub const MAX_CHAIN_GENERATIONS: usize = 10_000;
pub const MAX_MANIFEST_ENTRIES: usize = 1_000_000;
pub const MAX_CHAIN_FILE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_MANIFEST_FILE_BYTES: usize = 128 * 1024 * 1024;
const MAX_XML_DEPTH: usize = 64;
const MAX_XML_TEXT_BYTES: usize = 16 * 1024;

fn append_bounded_text(target: &mut String, text: &str, label: &str) -> Result<()> {
    if target.len().saturating_add(text.len()) > MAX_XML_TEXT_BYTES {
        bail!("ASC MHL {label} exceeds maximum supported length ({MAX_XML_TEXT_BYTES} bytes)");
    }
    target.push_str(text);
    Ok(())
}

/// Read every generation of the ASC MHL chain at `root`, oldest first, without
/// hashing anything. This answers "what does the archive claim it holds"; only
/// [`verify_mhl_path`] answers "is that claim still true on disk".
pub fn read_archive_generations(root: &Path) -> Result<Vec<ArchiveGeneration>> {
    let mut generations = Vec::new();
    visit_archive_generations(root, |generation| {
        generations.push(generation);
        Ok(())
    })?;
    Ok(generations)
}

/// Visit one verified manifest at a time. Production consumers use this instead
/// of retaining every generation and every manifest entry simultaneously.
pub fn visit_archive_generations(
    root: &Path,
    mut visitor: impl FnMut(ArchiveGeneration) -> Result<()>,
) -> Result<()> {
    let ascmhl_dir = super::ensure_confined_ascmhl_dir(root)?;
    let chain_path = ascmhl_dir.join(CHAIN_FILE_NAME);
    if !chain_path.exists() {
        bail!("No ascmhl_chain.xml found in: {}", ascmhl_dir.display());
    }
    if fs::symlink_metadata(&chain_path)?.file_type().is_symlink() {
        bail!("ASC MHL chain file must not be a symbolic link");
    }
    let mut entries = parse_chain_file(&chain_path)?;
    entries.sort_by_key(|entry| entry.sequence_nr);
    for entry in entries {
        let manifest_path = resolve_chain_manifest_path(&ascmhl_dir, &entry.path)?;
        let (valid, _) = verify_chain_entry(
            &manifest_path,
            entry
                .reference_algorithm
                .context("ASC MHL chain reference algorithm is missing")?,
            &entry.reference_hash,
        )?;
        if !valid {
            bail!(
                "Generation {:04} manifest hash does not match chain reference",
                entry.sequence_nr
            );
        }
        let manifest = parse_manifest_document(&manifest_path)?;
        visitor(ArchiveGeneration {
            generation: entry.sequence_nr,
            manifest_path,
            meta: manifest.meta,
            entries: manifest.entries,
        })?;
    }
    Ok(())
}

pub(super) fn resolve_chain_manifest_path(ascmhl_dir: &Path, rel_path: &str) -> Result<PathBuf> {
    let normalized = rel_path.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute() || normalized.contains(':') {
        bail!("Chain manifest path must be relative: {rel_path}");
    }
    let mut safe_path = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => safe_path.push(part),
            Component::CurDir => {}
            _ => bail!("Chain manifest path escapes ascmhl directory: {rel_path}"),
        }
    }
    if safe_path.as_os_str().is_empty() {
        bail!("Chain manifest path is empty");
    }
    let base = ascmhl_dir
        .canonicalize()
        .with_context(|| format!("Failed to resolve MHL directory: {}", ascmhl_dir.display()))?;
    let candidate = ascmhl_dir
        .join(safe_path)
        .canonicalize()
        .with_context(|| format!("Failed to resolve chain manifest: {rel_path}"))?;
    if !candidate.starts_with(&base) {
        bail!("Chain manifest path escapes ascmhl directory: {rel_path}");
    }
    Ok(candidate)
}

#[derive(Debug, Clone)]
struct ChainEntry {
    sequence_nr: u32,
    path: String,
    reference_hash: String,
    reference_algorithm: Option<ChainReferenceAlgorithm>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainReferenceAlgorithm {
    C4,
    LegacySha256,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MhlVerifyProgress {
    pub phase: String,
    pub current_file: String,
    pub file_index: usize,
    pub total_files: usize,
}

pub struct MhlVerifyControl<'a> {
    pub cancel_flag: Option<&'a AtomicBool>,
    pub pause_flag: Option<&'a AtomicBool>,
    pub on_progress: Option<&'a (dyn Fn(MhlVerifyProgress) + Send + Sync)>,
}

impl MhlVerifyControl<'_> {
    pub fn none() -> Self {
        Self {
            cancel_flag: None,
            pause_flag: None,
            on_progress: None,
        }
    }
}

fn check_control(control: &MhlVerifyControl<'_>) -> Result<()> {
    if control
        .cancel_flag
        .is_some_and(|flag| flag.load(Ordering::SeqCst))
    {
        bail!("Verification cancelled by user");
    }
    if let Some(pause) = control.pause_flag {
        while pause.load(Ordering::SeqCst) {
            if control
                .cancel_flag
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                bail!("Verification cancelled by user");
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    Ok(())
}

pub fn verify_mhl_path(path: &Path, options: MhlVerifyOptions) -> Result<MhlVerifyReport> {
    verify_mhl_path_with_control(path, options, &MhlVerifyControl::none())
}

pub fn verify_mhl_path_with_control(
    path: &Path,
    options: MhlVerifyOptions,
    control: &MhlVerifyControl<'_>,
) -> Result<MhlVerifyReport> {
    if !path.exists() {
        bail!("Path does not exist: {}", path.display());
    }

    let started = Instant::now();
    let mut report = if is_mhl_file(path) {
        verify_single_manifest(path, &options, control)?
    } else if path.is_dir() {
        verify_directory(path, &options, control)?
    } else {
        bail!(
            "Path must be a directory containing ascmhl/ or a .mhl file: {}",
            path.display()
        );
    };

    report.summary.finalize(started.elapsed().as_secs_f64());
    Ok(report)
}

fn verify_directory(
    root: &Path,
    options: &MhlVerifyOptions,
    control: &MhlVerifyControl<'_>,
) -> Result<MhlVerifyReport> {
    let ascmhl_dir = super::ensure_confined_ascmhl_dir(root)?;
    if !ascmhl_dir.exists() {
        bail!("No ascmhl/ directory found in: {}", root.display());
    }

    let chain_path = ascmhl_dir.join(CHAIN_FILE_NAME);
    if !chain_path.exists() {
        bail!("No ascmhl_chain.xml found in: {}", ascmhl_dir.display());
    }
    if fs::symlink_metadata(&chain_path)?.file_type().is_symlink() {
        bail!("ASC MHL chain file must not be a symbolic link");
    }

    let chain = parse_chain_file(&chain_path)?;
    if chain.is_empty() {
        bail!("Chain file is empty: {}", chain_path.display());
    }

    let mut summary = MhlVerifySummary::new(root, "directory", options.chain_only);
    summary.chain_entries = chain.len();
    let mut issues = Vec::new();
    let mut chain_results = Vec::new();

    for entry in &chain {
        check_control(control)?;
        let manifest_path = resolve_chain_manifest_path(&ascmhl_dir, &entry.path)?;
        let result = entry
            .reference_algorithm
            .context("ASC MHL chain reference algorithm is missing")
            .and_then(|algorithm| {
                verify_chain_entry(&manifest_path, algorithm, &entry.reference_hash)
            });
        match result {
            Ok((valid, actual_hash)) => {
                if valid {
                    summary.chain_valid += 1;
                } else {
                    summary.chain_invalid += 1;
                    issues.push(MhlVerifyIssue {
                        kind: "chainMismatch".to_string(),
                        message: format!(
                            "Generation {:04} manifest hash does not match chain reference",
                            entry.sequence_nr
                        ),
                        generation: Some(entry.sequence_nr),
                        rel_path: None,
                        manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                        algorithm: None,
                        expected: Some(entry.reference_hash.clone()),
                        actual: Some(actual_hash.clone()),
                    });
                }
                chain_results.push(MhlChainCheckResult {
                    generation: entry.sequence_nr,
                    manifest_path: manifest_path.to_string_lossy().to_string(),
                    expected_hash: entry.reference_hash.clone(),
                    actual_hash: Some(actual_hash),
                    valid,
                    error: None,
                });
            }
            Err(e) => {
                summary.chain_invalid += 1;
                let message = e.to_string();
                issues.push(MhlVerifyIssue {
                    kind: "chainError".to_string(),
                    message: message.clone(),
                    generation: Some(entry.sequence_nr),
                    rel_path: None,
                    manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                    algorithm: None,
                    expected: Some(entry.reference_hash.clone()),
                    actual: None,
                });
                chain_results.push(MhlChainCheckResult {
                    generation: entry.sequence_nr,
                    manifest_path: manifest_path.to_string_lossy().to_string(),
                    expected_hash: entry.reference_hash.clone(),
                    actual_hash: None,
                    valid: false,
                    error: Some(message),
                });
            }
        }
    }

    if !options.chain_only {
        let generations = select_generations(&chain, options)?;
        for entry in generations {
            let manifest_path = resolve_chain_manifest_path(&ascmhl_dir, &entry.path)?;
            let manifest_entries = parse_manifest_file(&manifest_path)?;
            summary.verified_generations.push(entry.sequence_nr);
            verify_manifest_entries(
                root,
                &manifest_path,
                entry.sequence_nr,
                &manifest_entries,
                &mut summary,
                &mut issues,
                control,
            )?;
        }
    }

    Ok(MhlVerifyReport {
        summary,
        chain_results,
        issues,
    })
}

fn verify_single_manifest(
    manifest_path: &Path,
    options: &MhlVerifyOptions,
    control: &MhlVerifyControl<'_>,
) -> Result<MhlVerifyReport> {
    let root = manifest_path
        .parent()
        .and_then(|p| {
            if p.file_name().is_some_and(|n| n == ASCMHL_DIR_NAME) {
                p.parent()
            } else {
                Some(p)
            }
        })
        .unwrap_or_else(|| Path::new("."));

    let mut summary = MhlVerifySummary::new(manifest_path, "manifest", options.chain_only);
    let mut issues = Vec::new();

    let entries = parse_manifest_file(manifest_path)?;

    if options.chain_only {
        summary.total_files = entries.len();
    } else {
        verify_manifest_entries(
            root,
            manifest_path,
            0,
            &entries,
            &mut summary,
            &mut issues,
            control,
        )?;
    }

    Ok(MhlVerifyReport {
        summary,
        chain_results: Vec::new(),
        issues,
    })
}

fn select_generations<'a>(
    chain: &'a [ChainEntry],
    options: &MhlVerifyOptions,
) -> Result<Vec<&'a ChainEntry>> {
    if let Some(generation) = options.generation {
        let selected: Vec<&ChainEntry> = chain
            .iter()
            .filter(|entry| entry.sequence_nr == generation)
            .collect();
        if selected.is_empty() {
            bail!("Generation {} not found in MHL chain", generation);
        }
        Ok(selected)
    } else if options.verify_all_generations {
        Ok(chain.iter().collect())
    } else {
        Ok(chain.last().into_iter().collect())
    }
}

fn verify_manifest_entries(
    root: &Path,
    manifest_path: &Path,
    generation: u32,
    entries: &[ManifestFileEntry],
    summary: &mut MhlVerifySummary,
    issues: &mut Vec<MhlVerifyIssue>,
    control: &MhlVerifyControl<'_>,
) -> Result<()> {
    summary.total_files += entries.len();

    for (index, entry) in entries.iter().enumerate() {
        check_control(control)?;
        if let Some(callback) = control.on_progress {
            callback(MhlVerifyProgress {
                phase: "manualVerify".into(),
                current_file: entry.path.clone(),
                file_index: index + 1,
                total_files: entries.len(),
            });
        }
        let file_path = match resolve_manifest_file_path(root, &entry.path) {
            Ok(path) => path,
            Err(e) => {
                summary.errors += 1;
                issues.push(MhlVerifyIssue {
                    kind: "unsafePath".to_string(),
                    message: e.to_string(),
                    generation: generation_option(generation),
                    rel_path: Some(entry.path.clone()),
                    manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                    algorithm: None,
                    expected: None,
                    actual: None,
                });
                continue;
            }
        };
        if !file_path.exists() {
            summary.missing += 1;
            issues.push(MhlVerifyIssue {
                kind: "missing".to_string(),
                message: format!("File not found: {}", entry.path),
                generation: generation_option(generation),
                rel_path: Some(entry.path.clone()),
                manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                algorithm: None,
                expected: None,
                actual: None,
            });
            continue;
        }

        if entry.hashes.is_empty() {
            summary.errors += 1;
            issues.push(MhlVerifyIssue {
                kind: "missingHash".to_string(),
                message: format!("No supported hash recorded for {}", entry.path),
                generation: generation_option(generation),
                rel_path: Some(entry.path.clone()),
                manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                algorithm: None,
                expected: None,
                actual: None,
            });
            continue;
        }

        let mut file_failed = false;
        if let Some(expected_size) = entry.size {
            // One unreadable file is that file's issue, not a reason to abandon
            // the archive: the hash step below already reports and continues, and
            // an aborted run would leave every later file unverified.
            let actual_size = match file_path.metadata() {
                Ok(metadata) => metadata.len(),
                Err(error) => {
                    summary.errors += 1;
                    issues.push(MhlVerifyIssue {
                        kind: "readError".to_string(),
                        message: format!("Could not read metadata for {}: {error}", entry.path),
                        generation: generation_option(generation),
                        rel_path: Some(entry.path.clone()),
                        manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                        algorithm: None,
                        expected: None,
                        actual: None,
                    });
                    continue;
                }
            };
            if actual_size != expected_size {
                file_failed = true;
                issues.push(MhlVerifyIssue {
                    kind: "sizeMismatch".to_string(),
                    message: format!("Recorded size does not match {}", entry.path),
                    generation: generation_option(generation),
                    rel_path: Some(entry.path.clone()),
                    manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                    algorithm: None,
                    expected: Some(expected_size.to_string()),
                    actual: Some(actual_size.to_string()),
                });
            }
        }

        let algorithms: Vec<HashAlgorithm> = entry.hashes.keys().copied().collect();
        let config = HashEngineConfig {
            algorithms,
            buffer_size: 4 * 1024 * 1024,
        };

        let hash_control = HashControl {
            cancel_flag: control.cancel_flag,
            pause_flag: control.pause_flag,
            on_progress: None,
        };
        let hash_results =
            match hash_engine::hash_file_sync_with_control(&file_path, &config, &hash_control) {
                Ok(results) => results,
                Err(e) => {
                    summary.errors += 1;
                    issues.push(MhlVerifyIssue {
                        kind: "readError".to_string(),
                        message: format!("Could not read {}: {}", entry.path, e),
                        generation: generation_option(generation),
                        rel_path: Some(entry.path.clone()),
                        manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                        algorithm: None,
                        expected: None,
                        actual: None,
                    });
                    continue;
                }
            };

        let actual: HashMap<HashAlgorithm, String> = hash_results
            .into_iter()
            .map(|result| (result.algorithm, result.hex_digest))
            .collect();

        for (algorithm, expected_hash) in &entry.hashes {
            let actual_hash = actual.get(algorithm).cloned().unwrap_or_default();
            if !algorithm.digest_matches(&actual_hash, expected_hash) {
                file_failed = true;
                issues.push(MhlVerifyIssue {
                    kind: "hashMismatch".to_string(),
                    message: format!("Hash mismatch for {}", entry.path),
                    generation: generation_option(generation),
                    rel_path: Some(entry.path.clone()),
                    manifest_path: Some(manifest_path.to_string_lossy().to_string()),
                    algorithm: Some(*algorithm),
                    expected: Some(expected_hash.clone()),
                    actual: Some(actual_hash),
                });
            }
        }

        if file_failed {
            summary.failed += 1;
        } else {
            summary.passed += 1;
        }
    }
    Ok(())
}

fn resolve_manifest_file_path(root: &Path, rel_path: &str) -> Result<PathBuf> {
    let path = Path::new(rel_path);
    if path.is_absolute() {
        bail!("Manifest path must be relative: {}", rel_path);
    }

    let mut safe_path = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => safe_path.push(part),
            Component::CurDir => {}
            _ => bail!("Manifest path escapes media root: {}", rel_path),
        }
    }

    if safe_path.as_os_str().is_empty() {
        bail!("Manifest path is empty");
    }

    let candidate = root.join(safe_path);
    if candidate.exists() {
        let base = root
            .canonicalize()
            .with_context(|| format!("Failed to resolve media root: {}", root.display()))?;
        let resolved = candidate
            .canonicalize()
            .with_context(|| format!("Failed to resolve manifest path: {rel_path}"))?;
        if !resolved.starts_with(&base) {
            bail!("Manifest path escapes media root through a symlink: {rel_path}");
        }
        return Ok(resolved);
    }

    Ok(candidate)
}

fn generation_option(generation: u32) -> Option<u32> {
    if generation == 0 {
        None
    } else {
        Some(generation)
    }
}

fn is_mhl_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mhl"))
}

fn verify_chain_entry(
    manifest_path: &Path,
    algorithm: ChainReferenceAlgorithm,
    expected_hash: &str,
) -> Result<(bool, String)> {
    let file = fs::File::open(manifest_path)
        .with_context(|| format!("Failed to read manifest: {}", manifest_path.display()))?;
    let computed = match algorithm {
        ChainReferenceAlgorithm::C4 => super::c4::hash_reader(BufReader::new(file))?,
        ChainReferenceAlgorithm::LegacySha256 => {
            // Backwards-compatible verification for legacy Meta Report chains.
            // Writers only emit standard C4 references.
            let mut hasher = Sha256::new();
            let mut reader = BufReader::new(file);
            let mut buffer = [0_u8; 64 * 1024];
            loop {
                let read = reader.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            format!("{:x}", hasher.finalize())
        }
    };
    let valid = match algorithm {
        ChainReferenceAlgorithm::C4 => computed == expected_hash,
        ChainReferenceAlgorithm::LegacySha256 => computed.eq_ignore_ascii_case(expected_hash),
    };
    Ok((valid, computed))
}

fn parse_chain_file(path: &Path) -> Result<Vec<ChainEntry>> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Failed to stat chain file: {}", path.display()))?;
    if meta.len() > MAX_CHAIN_FILE_BYTES as u64 {
        bail!(
            "ASC MHL chain file exceeds maximum supported size ({MAX_CHAIN_FILE_BYTES} bytes): {}",
            path.display()
        );
    }
    let file = fs::File::open(path)
        .with_context(|| format!("Failed to read chain file: {}", path.display()))?;
    parse_chain_reader(BufReader::new(file), MAX_CHAIN_GENERATIONS)
}

pub(super) fn parse_chain_for_append(xml_bytes: &[u8]) -> Result<Vec<super::MhlChainEntry>> {
    parse_chain_reader(xml_bytes, MAX_CHAIN_GENERATIONS)?
        .into_iter()
        .map(|entry| {
            if entry.reference_algorithm != Some(ChainReferenceAlgorithm::C4) {
                bail!(
                    "Cannot append to a legacy SHA-256 ASC MHL chain without relabeling it as C4"
                );
            }
            Ok(super::MhlChainEntry {
                sequence_nr: entry.sequence_nr,
                path: entry.path,
                reference_hash: entry.reference_hash,
            })
        })
        .collect()
}

#[cfg(test)]
fn parse_chain_xml(xml_bytes: &[u8]) -> Result<Vec<ChainEntry>> {
    parse_chain_reader(xml_bytes, MAX_CHAIN_GENERATIONS)
}

fn parse_chain_reader(reader: impl std::io::BufRead, limit: usize) -> Result<Vec<ChainEntry>> {
    let mut reader = NsReader::from_reader(reader);

    let mut entries = Vec::new();
    let mut current_entry: Option<ChainEntry> = None;
    let mut current_element = String::new();
    let mut generations = HashSet::new();
    let mut previous_sequence_nr = None;
    let mut ignored_foreign_depth = 0_usize;
    let mut depth = 0_usize;
    let mut root_seen = false;
    let mut root_closed = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_resolved_event_into(&mut buf) {
            Ok((namespace, Event::Start(ref e))) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    bail!("ASC MHL chain XML exceeds maximum nesting depth ({MAX_XML_DEPTH})");
                }
                if ignored_foreign_depth > 0 {
                    ignored_foreign_depth += 1;
                    buf.clear();
                    continue;
                }
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                let is_chain_namespace = matches!(namespace, ResolveResult::Unbound)
                    || matches!(
                        namespace,
                        ResolveResult::Bound(Namespace(namespace))
                            if namespace == super::CHAIN_NAMESPACE.as_bytes()
                    );
                if !root_seen {
                    if !is_chain_namespace || name != "ascmhldirectory" {
                        bail!("Document root is not an ASC MHL ascmhldirectory root");
                    }
                    root_seen = true;
                }
                if !is_chain_namespace {
                    ignored_foreign_depth = 1;
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "hashlist" => {
                        let sequence_nr = e
                            .try_get_attribute("sequencenr")?
                            .context("ASC MHL chain entry is missing sequencenr")?
                            .decoded_and_normalized_value(
                                quick_xml::XmlVersion::Implicit1_0,
                                reader.decoder(),
                            )?
                            .trim()
                            .parse::<u32>()
                            .context("ASC MHL chain entry has an invalid sequencenr")?;
                        if sequence_nr == 0 {
                            bail!("ASC MHL chain sequencenr must be greater than zero");
                        }
                        if previous_sequence_nr.is_some_and(|previous| sequence_nr <= previous) {
                            bail!("ASC MHL chain generations must be strictly increasing");
                        }
                        if !generations.insert(sequence_nr) {
                            bail!("Duplicate ASC MHL chain generation: {sequence_nr}");
                        }
                        previous_sequence_nr = Some(sequence_nr);
                        current_entry = Some(ChainEntry {
                            sequence_nr,
                            path: String::new(),
                            reference_hash: String::new(),
                            reference_algorithm: None,
                        });
                    }
                    "path" | "sha256" | "c4" => {
                        if let Some(entry) = current_entry.as_mut() {
                            let algorithm = match name.as_str() {
                                "c4" => Some(ChainReferenceAlgorithm::C4),
                                "sha256" => Some(ChainReferenceAlgorithm::LegacySha256),
                                _ => None,
                            };
                            if let Some(algorithm) = algorithm {
                                if entry.reference_algorithm.replace(algorithm).is_some() {
                                    bail!("Duplicate ASC MHL chain reference hash element");
                                }
                            }
                        }
                        current_element = name;
                    }
                    _ => {}
                }
            }
            Ok((_, Event::Text(ref e))) if ignored_foreign_depth == 0 => {
                let decoded = e.decode().unwrap_or_default();
                let text = quick_xml::escape::unescape(&decoded)
                    .map(|value| value.into_owned())
                    .unwrap_or_else(|_| decoded.into_owned());
                if let Some(ref mut entry) = current_entry {
                    match current_element.as_str() {
                        "path" => append_bounded_text(&mut entry.path, &text, "chain path")?,
                        "sha256" | "c4" => {
                            append_bounded_text(&mut entry.reference_hash, &text, "chain digest")?
                        }
                        _ => {}
                    }
                }
            }
            Ok((_, Event::GeneralRef(ref e))) if ignored_foreign_depth == 0 => {
                let encoded = format!("&{};", String::from_utf8_lossy(e.as_ref()));
                let text = quick_xml::escape::unescape(&encoded)
                    .map(|value| value.into_owned())
                    .unwrap_or(encoded);
                if let Some(ref mut entry) = current_entry {
                    match current_element.as_str() {
                        "path" => append_bounded_text(&mut entry.path, &text, "chain path")?,
                        "sha256" | "c4" => {
                            append_bounded_text(&mut entry.reference_hash, &text, "chain digest")?
                        }
                        _ => {}
                    }
                }
            }
            Ok((namespace, Event::End(ref e))) => {
                depth = depth.saturating_sub(1);
                if ignored_foreign_depth > 0 {
                    ignored_foreign_depth -= 1;
                    buf.clear();
                    continue;
                }
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                let is_chain_namespace = matches!(namespace, ResolveResult::Unbound)
                    || matches!(
                        namespace,
                        ResolveResult::Bound(Namespace(namespace))
                            if namespace == super::CHAIN_NAMESPACE.as_bytes()
                    );
                if is_chain_namespace && name == "ascmhldirectory" && depth == 0 {
                    root_closed = true;
                }
                if is_chain_namespace && name == "hashlist" {
                    if let Some(mut entry) = current_entry.take() {
                        entry.reference_hash = entry.reference_hash.trim().to_string();
                        if entry.reference_hash.is_empty() || entry.reference_algorithm.is_none() {
                            bail!("Unsupported or missing ASC MHL chain reference hash algorithm");
                        }
                        if entry.path.trim().is_empty() {
                            bail!("ASC MHL chain entry is missing a manifest path");
                        }
                        entries.push(entry);
                        if entries.len() > limit {
                            bail!(
                                "ASC MHL chain exceeds the supported limit of {limit} generations"
                            );
                        }
                    }
                }
                current_element.clear();
            }
            Ok((_, Event::Eof)) => break,
            Err(e) => {
                bail!(
                    "Error parsing chain XML at position {}: {:?}",
                    reader.buffer_position(),
                    e
                );
            }
            _ => {}
        }
        buf.clear();
    }

    if !root_seen
        || !root_closed
        || depth != 0
        || current_entry.is_some()
        || ignored_foreign_depth != 0
    {
        bail!("ASC MHL chain XML is truncated or missing closing elements");
    }
    if entries.is_empty() {
        bail!("ASC MHL chain contains no generations");
    }
    Ok(entries)
}

/// A parsed manifest: its own description plus the files it records.
#[derive(Debug, Clone, Default)]
struct ParsedManifest {
    meta: ManifestMeta,
    entries: Vec<ManifestFileEntry>,
}

fn parse_manifest_file(path: &Path) -> Result<Vec<ManifestFileEntry>> {
    Ok(parse_manifest_document(path)?.entries)
}

fn parse_manifest_document(path: &Path) -> Result<ParsedManifest> {
    let meta = fs::metadata(path)
        .with_context(|| format!("Failed to stat manifest: {}", path.display()))?;
    if meta.len() > MAX_MANIFEST_FILE_BYTES as u64 {
        bail!(
            "ASC MHL manifest exceeds maximum supported size ({MAX_MANIFEST_FILE_BYTES} bytes): {}",
            path.display()
        );
    }
    let file = fs::File::open(path)
        .with_context(|| format!("Failed to read manifest: {}", path.display()))?;
    parse_manifest_document_reader(BufReader::new(file), MAX_MANIFEST_ENTRIES)
}

#[cfg(test)]
fn parse_manifest_xml(xml_bytes: &[u8]) -> Result<Vec<ManifestFileEntry>> {
    Ok(parse_manifest_document_xml(xml_bytes)?.entries)
}

#[cfg(test)]
fn parse_manifest_document_xml(xml_bytes: &[u8]) -> Result<ParsedManifest> {
    parse_manifest_document_reader(xml_bytes, MAX_MANIFEST_ENTRIES)
}

fn parse_manifest_document_reader(
    reader: impl std::io::BufRead,
    limit: usize,
) -> Result<ParsedManifest> {
    let mut reader = NsReader::from_reader(reader);

    let mut meta = ManifestMeta::default();
    let mut entries = Vec::new();
    let mut buf = Vec::new();
    let mut in_hash_block = false;
    let mut in_hashes_section = false;
    let mut in_creator_info = false;
    let mut in_process_info = false;
    let mut ignored_subtree_depth = 0_usize;
    let mut depth = 0_usize;
    let mut current_file_path = String::new();
    let mut current_size: Option<u64> = None;
    let mut current_hashes: HashMap<HashAlgorithm, String> = HashMap::new();
    let mut current_element = String::new();
    let mut current_algo: Option<HashAlgorithm> = None;
    // Which self-description element is open, outside the hash list.
    let mut meta_element = String::new();
    let mut tool_version: Option<String> = None;
    let mut recorded_paths = HashSet::new();
    let mut root_seen = false;
    let mut root_closed = false;

    loop {
        match reader.read_resolved_event_into(&mut buf) {
            Ok((namespace, Event::Start(ref e))) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    bail!("ASC MHL manifest XML exceeds maximum nesting depth ({MAX_XML_DEPTH})");
                }
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                let is_mhl_namespace = matches!(
                    namespace,
                    ResolveResult::Bound(Namespace(namespace))
                        if namespace == super::MHL_NAMESPACE.as_bytes()
                );
                if !root_seen {
                    if !is_mhl_namespace || name != "hashlist" {
                        bail!("Document root is not an ASC MHL v2 hashlist root");
                    }
                    root_seen = true;
                }
                if ignored_subtree_depth > 0 {
                    ignored_subtree_depth += 1;
                    buf.clear();
                    continue;
                }
                if !is_mhl_namespace {
                    ignored_subtree_depth = 1;
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "creatorinfo" if is_mhl_namespace && !in_hash_block => in_creator_info = true,
                    "processinfo" if is_mhl_namespace && !in_hash_block => in_process_info = true,
                    "hashes" if is_mhl_namespace => in_hashes_section = true,
                    "creationdate" if in_creator_info && !in_hash_block => {
                        meta_element = name.clone();
                    }
                    "process" if in_process_info && !in_hash_block => {
                        meta_element = name.clone();
                    }
                    "tool" if in_creator_info && !in_hash_block => {
                        meta_element = name.clone();
                        tool_version = e
                            .try_get_attribute("version")
                            .ok()
                            .flatten()
                            .and_then(|attr| {
                                std::str::from_utf8(attr.value.as_ref())
                                    .ok()
                                    .map(|value| value.trim().to_string())
                            })
                            .filter(|value| !value.is_empty());
                    }
                    "hash" if is_mhl_namespace && in_hashes_section => {
                        in_hash_block = true;
                        current_file_path.clear();
                        current_size = None;
                        current_hashes.clear();
                    }
                    "path" if is_mhl_namespace && in_hash_block => {
                        current_element = "path".to_string();
                        current_size = match e.try_get_attribute("size")? {
                            Some(attr) => Some(
                                attr.decoded_and_normalized_value(
                                    quick_xml::XmlVersion::Implicit1_0,
                                    reader.decoder(),
                                )?
                                .trim()
                                .parse::<u64>()
                                .context("ASC MHL path has an invalid file size")?,
                            ),
                            None => None,
                        };
                    }
                    "previousPath" | "metadata" if is_mhl_namespace && in_hash_block => {
                        ignored_subtree_depth = 1;
                        current_element.clear();
                        current_algo = None;
                    }
                    algo_name if is_mhl_namespace && in_hash_block => {
                        if let Some(algo) = hash_algorithm_from_xml_name(algo_name) {
                            if let Some(action) = e.try_get_attribute("action")? {
                                let action = action
                                    .decoded_and_normalized_value(
                                        quick_xml::XmlVersion::Implicit1_0,
                                        reader.decoder(),
                                    )?
                                    .trim()
                                    .to_ascii_lowercase();
                                match action.as_str() {
                                    "original" | "verified" => {}
                                    "failed" => bail!(
                                        "ASC MHL failed hash action is not integrity evidence"
                                    ),
                                    _ => bail!("Unsupported ASC MHL hash action: {action}"),
                                }
                            }
                            current_algo = Some(algo);
                            current_element = algo_name.to_string();
                        } else {
                            bail!("Unsupported MHL hash algorithm: {algo_name}");
                        }
                    }
                    _ => {}
                }
            }
            Ok((_, Event::Text(ref e))) if ignored_subtree_depth == 0 => {
                let decoded = e.decode().unwrap_or_default();
                let text = quick_xml::escape::unescape(&decoded)
                    .map(|value| value.into_owned())
                    .unwrap_or_else(|_| decoded.into_owned());
                if current_element == "path" && in_hash_block {
                    append_bounded_text(&mut current_file_path, &text, "manifest path")?;
                } else if let Some(algo) = current_algo {
                    let entry = current_hashes.entry(algo).or_default();
                    append_bounded_text(entry, &text, "manifest digest")?;
                } else if !meta_element.is_empty() {
                    push_manifest_meta(&mut meta, &meta_element, &text)?;
                }
            }
            Ok((_, Event::GeneralRef(ref e))) if ignored_subtree_depth == 0 => {
                let encoded = format!("&{};", String::from_utf8_lossy(e.as_ref()));
                let text = quick_xml::escape::unescape(&encoded)
                    .map(|value| value.into_owned())
                    .unwrap_or(encoded);
                if current_element == "path" && in_hash_block {
                    append_bounded_text(&mut current_file_path, &text, "manifest path")?;
                } else if let Some(algo) = current_algo {
                    let entry = current_hashes.entry(algo).or_default();
                    append_bounded_text(entry, &text, "manifest digest")?;
                } else if !meta_element.is_empty() {
                    push_manifest_meta(&mut meta, &meta_element, &text)?;
                }
            }
            Ok((namespace, Event::End(ref e))) => {
                depth = depth.saturating_sub(1);
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                let is_mhl_namespace = matches!(
                    namespace,
                    ResolveResult::Bound(Namespace(namespace))
                        if namespace == super::MHL_NAMESPACE.as_bytes()
                );
                if ignored_subtree_depth > 0 {
                    ignored_subtree_depth -= 1;
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "hashlist" if is_mhl_namespace && depth == 0 => root_closed = true,
                    "hash" if is_mhl_namespace && in_hash_block => {
                        if current_file_path.is_empty() {
                            bail!("ASC MHL manifest <hash> entry is missing a <path>");
                        }
                        let cleaned_hashes: HashMap<HashAlgorithm, String> = current_hashes
                            .iter()
                            .map(|(algo, digest)| (*algo, digest.trim().to_string()))
                            .filter(|(_, digest)| !digest.is_empty())
                            .collect();
                        let identity = manifest_path_identity(&current_file_path);
                        if !recorded_paths.insert(identity.clone()) {
                            bail!("Duplicate path in ASC MHL manifest: {identity}");
                        }
                        entries.push(ManifestFileEntry {
                            path: current_file_path.clone(),
                            size: current_size,
                            hashes: cleaned_hashes,
                        });
                        if entries.len() > limit {
                            bail!(
                                "ASC MHL manifest exceeds the supported limit of {limit} entries"
                            );
                        }
                        in_hash_block = false;
                    }
                    "hashes" if is_mhl_namespace => in_hashes_section = false,
                    "creatorinfo" if is_mhl_namespace => in_creator_info = false,
                    "processinfo" if is_mhl_namespace => in_process_info = false,
                    "tool" if is_mhl_namespace && in_creator_info => {
                        if let Some(name) = meta.tool.as_mut() {
                            *name = name.trim().to_string();
                            if let Some(version) = &tool_version {
                                name.push_str(&format!(" {version}"));
                            }
                        }
                        tool_version = None;
                    }
                    _ => {}
                }
                current_element.clear();
                current_algo = None;
                meta_element.clear();
            }
            Ok((namespace, Event::Empty(ref e))) if !root_seen => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).to_string();
                let is_mhl_namespace = matches!(
                    namespace,
                    ResolveResult::Bound(Namespace(namespace))
                        if namespace == super::MHL_NAMESPACE.as_bytes()
                );
                if !is_mhl_namespace || name != "hashlist" {
                    bail!("Document root is not an ASC MHL v2 hashlist root");
                }
                bail!("Empty self-closing ASC MHL v2 hashlist root is not a valid manifest");
            }
            Ok((_, Event::Eof)) => break,
            Err(e) => {
                bail!(
                    "Error parsing manifest XML at position {}: {:?}",
                    reader.buffer_position(),
                    e
                );
            }
            _ => {}
        }
        buf.clear();
    }

    if !root_seen
        || !root_closed
        || depth != 0
        || in_hash_block
        || in_hashes_section
        || in_creator_info
        || in_process_info
        || ignored_subtree_depth != 0
    {
        bail!("ASC MHL manifest XML is truncated or missing closing elements");
    }
    if let Some(created_at) = meta.created_at.as_mut() {
        *created_at = created_at.trim().to_string();
    }
    if let Some(process) = meta.process.as_mut() {
        *process = process.trim().to_string();
    }
    Ok(ParsedManifest { meta, entries })
}

/// Manifest self-description is informational: it is shown next to a generation,
/// never used to decide whether a file changed.
fn push_manifest_meta(meta: &mut ManifestMeta, element: &str, text: &str) -> Result<()> {
    let field = match element {
        "creationdate" => &mut meta.created_at,
        "process" => &mut meta.process,
        "tool" => &mut meta.tool,
        _ => return Ok(()),
    };
    append_bounded_text(
        field.get_or_insert_with(String::new),
        text,
        "manifest metadata",
    )
}

fn hash_algorithm_from_xml_name(name: &str) -> Option<HashAlgorithm> {
    match name.to_lowercase().as_str() {
        "xxh64" => Some(HashAlgorithm::XXH64),
        "xxh3" => Some(HashAlgorithm::XXH3),
        "xxh128" => Some(HashAlgorithm::XXH128),
        "blake3" => Some(HashAlgorithm::BLAKE3),
        "sha256" | "sha-256" => Some(HashAlgorithm::SHA256),
        "sha1" | "sha-1" => Some(HashAlgorithm::SHA1),
        "c4" => Some(HashAlgorithm::C4),
        "md5" => Some(HashAlgorithm::MD5),
        _ => None,
    }
}

fn manifest_path_identity(path: &str) -> String {
    let normalized = path.trim().replace('\\', "/");
    let path = Path::new(&normalized);
    if path.is_absolute() || normalized.contains(':') {
        return normalized;
    }
    let mut identity = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => identity.push(part),
            Component::CurDir => {}
            Component::ParentDir => identity.push(".."),
            _ => return normalized,
        }
    }
    identity.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest_xml(hash: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
  <hashes>
    <hash>
      <path size="18">Clips/test.mov</path>
      <xxh64 action="original">{}</xxh64>
    </hash>
  </hashes>
</hashlist>"#,
            hash
        )
    }

    #[test]
    fn parses_manifest_hashes() {
        let entries = parse_manifest_xml(sample_manifest_xml("abc").as_bytes()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "Clips/test.mov");
        assert_eq!(entries[0].hashes.get(&HashAlgorithm::XXH64).unwrap(), "abc");
    }

    #[test]
    fn parses_the_recorded_file_size_and_leaves_it_absent_when_unwritten() {
        let entries = parse_manifest_xml(sample_manifest_xml("abc").as_bytes()).unwrap();
        assert_eq!(entries[0].size, Some(18));

        let without_size = sample_manifest_xml("abc").replace(r#" size="18""#, "");
        let entries = parse_manifest_xml(without_size.as_bytes()).unwrap();
        assert_eq!(entries[0].size, None);
    }

    #[test]
    fn reads_chain_generations_without_hashing_any_media() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_single_generation_chain(root, "deadbeef");

        // No media file exists at all, so a byte read would fail here.
        let generations = read_archive_generations(root).unwrap();
        assert_eq!(generations.len(), 1);
        assert_eq!(generations[0].generation, 1);
        assert_eq!(generations[0].entries[0].path, "Clips/test.mov");
        assert_eq!(generations[0].entries[0].size, Some(18));
    }

    #[test]
    fn reads_how_a_generation_describes_itself_and_leaves_absent_fields_absent() {
        let described = sample_manifest_xml("abc").replace(
            "<hashes>",
            "<creatorinfo><creationdate>2026-08-12T10:00:00Z</creationdate>\
             <tool version=\"0.3.0\">ProofCat</tool></creatorinfo>\
             <processinfo><process>transfer</process></processinfo><hashes>",
        );
        let manifest = parse_manifest_document_xml(described.as_bytes()).unwrap();
        assert_eq!(
            manifest.meta.created_at.as_deref(),
            Some("2026-08-12T10:00:00Z")
        );
        assert_eq!(manifest.meta.tool.as_deref(), Some("ProofCat 0.3.0"));
        assert_eq!(manifest.meta.process.as_deref(), Some("transfer"));

        // A manifest that says nothing about itself must stay silent rather than
        // gain a plausible-looking date.
        let bare = parse_manifest_document_xml(sample_manifest_xml("abc").as_bytes()).unwrap();
        assert_eq!(bare.meta.created_at, None);
        assert_eq!(bare.meta.tool, None);
        assert_eq!(bare.meta.process, None);
        assert_eq!(bare.entries.len(), 1);
    }

    #[test]
    fn manifest_metadata_is_read_only_from_its_standard_containers() {
        let xml = sample_manifest_xml("abc").replace(
            "<hashes>",
            "<creatorinfo><creationdate>2026-08-12T10:00:00Z</creationdate>\
             <tool version=\"0.3.0\">ProofCat</tool></creatorinfo>\
             <processinfo><process>transfer</process></processinfo>\
             <metadata><creationdate>FORGED</creationdate>\
             <tool version=\"9\">Other</tool><process>other</process></metadata><hashes>",
        );
        let manifest = parse_manifest_document_xml(xml.as_bytes()).unwrap();

        assert_eq!(
            manifest.meta.created_at.as_deref(),
            Some("2026-08-12T10:00:00Z")
        );
        assert_eq!(manifest.meta.tool.as_deref(), Some("ProofCat 0.3.0"));
        assert_eq!(manifest.meta.process.as_deref(), Some("transfer"));
    }

    #[test]
    fn foreign_namespace_elements_cannot_forge_manifest_metadata() {
        let xml = sample_manifest_xml("abc").replace(
            "<hashes>",
            "<creatorinfo><creationdate>2026-08-12T10:00:00Z\
             <x:creationdate xmlns:x=\"urn:not-asc-mhl\">FORGED</x:creationdate>\
             </creationdate><tool version=\"0.3.0\">ProofCat\
             <x:tool xmlns:x=\"urn:not-asc-mhl\">Other</x:tool></tool></creatorinfo>\
             <processinfo><process>transfer</process></processinfo>\
             <x:creatorinfo xmlns:x=\"urn:not-asc-mhl\">\
             <x:creationdate>FORGED</x:creationdate>\
             <x:tool version=\"9\">Other</x:tool></x:creatorinfo><hashes>",
        );
        let manifest = parse_manifest_document_xml(xml.as_bytes()).unwrap();

        assert_eq!(
            manifest.meta.created_at.as_deref(),
            Some("2026-08-12T10:00:00Z")
        );
        assert_eq!(manifest.meta.tool.as_deref(), Some("ProofCat 0.3.0"));
    }

    #[test]
    fn foreign_namespace_elements_cannot_forge_file_evidence() {
        let xml = br#"<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0" xmlns:x="urn:not-asc-mhl">
          <hashes>
            <x:hash><x:path size="11">clip.mov</x:path><x:sha1>deadbeef</x:sha1></x:hash>
          </hashes>
        </hashlist>"#;

        assert!(parse_manifest_xml(xml).unwrap().is_empty());
    }

    #[test]
    fn parses_standard_optional_hash_children_and_size_only_entries() {
        let xml = sample_manifest_xml("abc")
            .replace(
                "<xxh64 action=\"original\">abc</xxh64>",
                "<c4 action=\"original\">c4abc</c4><sha1>deadbeef</sha1>\
                 <previousPath>Clips/old.mov</previousPath><metadata><note>x</note></metadata>",
            )
            .replace(
                "</hashes>",
                "<hash><path size=\"99\">Clips/size-only.mov</path></hash></hashes>",
            );
        let entries = parse_manifest_xml(xml.as_bytes()).unwrap();

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "Clips/test.mov");
        assert_eq!(entries[0].hashes.len(), 2);
        assert_eq!(entries[1].path, "Clips/size-only.mov");
        assert_eq!(entries[1].size, Some(99));
        assert!(entries[1].hashes.is_empty());
    }

    #[test]
    fn size_only_entry_is_not_reported_as_verified_media() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("clip.mov"), b"actual bytes").unwrap();
        let manifest = dir.path().join("size-only.mhl");
        fs::write(
            &manifest,
            r#"<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0"><hashes><hash><path size="999">clip.mov</path></hash></hashes></hashlist>"#,
        )
        .unwrap();

        let report = verify_single_manifest(
            &manifest,
            &MhlVerifyOptions::default(),
            &MhlVerifyControl::none(),
        )
        .unwrap();

        assert!(!report.summary.success);
        assert_eq!(report.summary.passed, 0);
        assert_eq!(report.summary.errors, 1);
        assert_eq!(report.issues[0].kind, "missingHash");
    }

    #[test]
    fn rejects_empty_invalid_and_duplicate_chain_generations() {
        let empty = br#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0"/>"#;
        assert!(parse_chain_xml(empty).is_err());

        for sequence in ["", "not-a-number", "0"] {
            let xml = format!(
                "<ascmhldirectory><hashlist sequencenr=\"{sequence}\"><path>a.mhl</path><c4>c4abc</c4></hashlist></ascmhldirectory>"
            );
            assert!(
                parse_chain_xml(xml.as_bytes()).is_err(),
                "accepted {sequence:?}"
            );
        }

        let duplicate = br#"<ascmhldirectory>
          <hashlist sequencenr="1"><path>a.mhl</path><c4>c4abc</c4></hashlist>
          <hashlist sequencenr="1"><path>b.mhl</path><c4>c4def</c4></hashlist>
        </ascmhldirectory>"#;
        assert!(parse_chain_xml(duplicate).is_err());
    }

    #[test]
    fn rejects_out_of_order_chain_generations() {
        let xml = br#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
            <hashlist sequencenr="2"><path>2.mhl</path><c4>c4def</c4></hashlist>
            <hashlist sequencenr="1"><path>1.mhl</path><c4>c4abc</c4></hashlist>
        </ascmhldirectory>"#;
        let error = parse_chain_xml(xml).unwrap_err();
        assert!(error.to_string().contains("strictly increasing"));
    }

    #[test]
    fn chain_requires_the_asc_mhl_directory_root() {
        let wrong_root = br#"<wrapper xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
            <hashlist sequencenr="1"><path>1.mhl</path><c4>c4abc</c4></hashlist>
        </wrapper>"#;
        let error = parse_chain_xml(wrong_root).unwrap_err();
        assert!(error.to_string().contains("ascmhldirectory root"));
    }

    #[test]
    fn foreign_namespace_text_cannot_forge_chain_fields() {
        let xml =
            br#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0" xmlns:x="urn:not-asc-mhl">
          <hashlist sequencenr="1">
            <path>0001<x:path>-forged</x:path>.mhl</path>
            <c4>c4abc<x:c4>forged</x:c4></c4>
          </hashlist>
        </ascmhldirectory>"#;
        let chain = parse_chain_xml(xml).unwrap();

        assert_eq!(chain[0].path, "0001.mhl");
        assert_eq!(chain[0].reference_hash, "c4abc");
    }

    #[test]
    fn rejects_a_chain_above_the_configured_generation_limit() {
        let xml = br#"<ascmhldirectory>
          <hashlist sequencenr="1"><path>0001.mhl</path><c4>c4a</c4></hashlist>
          <hashlist sequencenr="2"><path>0002.mhl</path><c4>c4b</c4></hashlist>
        </ascmhldirectory>"#;
        let error = parse_chain_reader(xml.as_slice(), 1).unwrap_err();
        assert!(error.to_string().contains("supported limit of 1"));
    }

    #[test]
    fn rejects_a_manifest_above_the_configured_entry_limit() {
        let xml = br#"<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0"><hashes>
          <hash><path size="1">a.mov</path><xxh64>a</xxh64></hash>
          <hash><path size="1">b.mov</path><xxh64>b</xxh64></hash>
        </hashes></hashlist>"#;
        let error = parse_manifest_document_reader(xml.as_slice(), 1).unwrap_err();
        assert!(error.to_string().contains("supported limit of 1"));
    }

    #[test]
    fn rejects_duplicate_file_paths_within_one_manifest() {
        let xml = sample_manifest_xml("abc").replace(
            "</hashes>",
            "<hash><path size=\"18\">./Clips\\test.mov</path><xxh64>def</xxh64></hash></hashes>",
        );
        assert!(parse_manifest_xml(xml.as_bytes()).is_err());
    }

    #[test]
    fn c4_chain_references_are_case_sensitive() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("a.mhl");
        fs::write(&manifest, b"manifest").unwrap();
        let canonical = super::super::c4::hash_bytes(b"manifest");
        let mut changed = canonical.clone().into_bytes();
        let index = changed
            .iter()
            .position(|byte| byte.is_ascii_alphabetic() && *byte != b'c')
            .unwrap();
        changed[index] = if changed[index].is_ascii_lowercase() {
            changed[index].to_ascii_uppercase()
        } else {
            changed[index].to_ascii_lowercase()
        };
        let changed = String::from_utf8(changed).unwrap();

        assert!(
            !verify_chain_entry(&manifest, ChainReferenceAlgorithm::C4, &changed)
                .unwrap()
                .0
        );
    }

    #[test]
    fn c4_chain_element_cannot_downgrade_to_legacy_sha256() {
        let dir = tempfile::tempdir().unwrap();
        let ascmhl = dir.path().join(ASCMHL_DIR_NAME);
        fs::create_dir_all(&ascmhl).unwrap();
        let manifest_bytes = sample_manifest_xml("abc");
        fs::write(ascmhl.join("0001.mhl"), manifest_bytes.as_bytes()).unwrap();
        let sha256 = format!("{:x}", Sha256::digest(manifest_bytes.as_bytes()));
        fs::write(
            ascmhl.join(CHAIN_FILE_NAME),
            format!(
                r#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0"><hashlist sequencenr="1"><path>0001.mhl</path><c4>{sha256}</c4></hashlist></ascmhldirectory>"#
            ),
        )
        .unwrap();

        let report = verify_mhl_path(
            dir.path(),
            MhlVerifyOptions {
                chain_only: true,
                ..MhlVerifyOptions::default()
            },
        )
        .unwrap();
        assert!(!report.summary.success);
        assert_eq!(report.summary.chain_invalid, 1);
    }

    #[test]
    fn legacy_sha256_chain_element_still_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let ascmhl = dir.path().join(ASCMHL_DIR_NAME);
        fs::create_dir_all(&ascmhl).unwrap();
        let manifest_bytes = sample_manifest_xml("abc");
        fs::write(ascmhl.join("0001.mhl"), manifest_bytes.as_bytes()).unwrap();
        let sha256 = format!("{:x}", Sha256::digest(manifest_bytes.as_bytes()));
        fs::write(
            ascmhl.join(CHAIN_FILE_NAME),
            format!(
                r#"<ascmhldirectory><hashlist sequencenr="1"><path>0001.mhl</path><sha256>{sha256}</sha256></hashlist></ascmhldirectory>"#
            ),
        )
        .unwrap();

        let report = verify_mhl_path(
            dir.path(),
            MhlVerifyOptions {
                chain_only: true,
                ..MhlVerifyOptions::default()
            },
        )
        .unwrap();
        assert!(report.summary.success);
        assert_eq!(report.summary.chain_valid, 1);
    }

    #[test]
    fn c4_media_hashes_are_case_sensitive() {
        let dir = tempfile::tempdir().unwrap();
        let media = b"media-hash-list";
        fs::write(dir.path().join("clip.mov"), media).unwrap();
        let canonical = super::super::c4::hash_bytes(media);
        let alphabet = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
        let mut changed = canonical.clone().into_bytes();
        let index = changed
            .iter()
            .enumerate()
            .skip(2)
            .find_map(|(index, byte)| {
                let swapped = if byte.is_ascii_lowercase() {
                    byte.to_ascii_uppercase()
                } else if byte.is_ascii_uppercase() {
                    byte.to_ascii_lowercase()
                } else {
                    return None;
                };
                alphabet.contains(&swapped).then_some((index, swapped))
            })
            .unwrap();
        changed[index.0] = index.1;
        let changed = String::from_utf8(changed).unwrap();
        assert_ne!(canonical, changed);

        let manifest = dir.path().join("case-sensitive.mhl");
        fs::write(
            &manifest,
            format!(
                r#"<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0"><hashes><hash><path size="{}">clip.mov</path><c4>{changed}</c4></hash></hashes></hashlist>"#,
                media.len()
            ),
        )
        .unwrap();

        let report = verify_single_manifest(
            &manifest,
            &MhlVerifyOptions::default(),
            &MhlVerifyControl::none(),
        )
        .unwrap();
        assert!(!report.summary.success);
        assert_eq!(report.summary.failed, 1);
    }

    #[test]
    fn reading_generations_without_a_chain_is_an_error_not_an_empty_archive() {
        let dir = tempfile::tempdir().unwrap();
        let error = read_archive_generations(dir.path()).unwrap_err();
        assert!(error.to_string().contains("ascmhl_chain.xml"));
    }

    #[test]
    fn reading_generations_rejects_chain_paths_outside_ascmhl() {
        let dir = tempfile::tempdir().unwrap();
        let ascmhl = dir.path().join(ASCMHL_DIR_NAME);
        fs::create_dir_all(&ascmhl).unwrap();
        fs::write(dir.path().join("outside.mhl"), sample_manifest_xml("abc")).unwrap();
        fs::write(
            ascmhl.join(CHAIN_FILE_NAME),
            br#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
              <hashlist sequencenr="1"><path>../outside.mhl</path><c4>c4deadbeef</c4></hashlist>
            </ascmhldirectory>"#,
        )
        .unwrap();

        let error = read_archive_generations(dir.path()).unwrap_err();
        assert!(error.to_string().contains("escapes ascmhl directory"));
    }

    #[test]
    fn reading_generations_rejects_a_manifest_that_no_longer_matches_the_chain() {
        let dir = tempfile::tempdir().unwrap();
        write_single_generation_chain(dir.path(), "deadbeef");
        let manifest = dir
            .path()
            .join(ASCMHL_DIR_NAME)
            .join("0001_test_2024-01-01_000000Z.mhl");
        fs::write(manifest, sample_manifest_xml("tampered")).unwrap();

        let error = read_archive_generations(dir.path()).unwrap_err();
        assert!(error.to_string().contains("does not match chain reference"));
    }

    /// Writes a chain whose single generation references `sample_manifest_xml`.
    fn write_single_generation_chain(root: &Path, file_hash: &str) {
        let manifest_xml = sample_manifest_xml(file_hash);
        let ascmhl_dir = root.join(ASCMHL_DIR_NAME);
        fs::create_dir_all(&ascmhl_dir).unwrap();
        let manifest_name = "0001_test_2024-01-01_000000Z.mhl";
        fs::write(ascmhl_dir.join(manifest_name), manifest_xml.as_bytes()).unwrap();
        let chain_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
  <hashlist sequencenr="1">
    <path>{}</path>
    <c4>{}</c4>
  </hashlist>
</ascmhldirectory>"#,
            manifest_name,
            super::super::c4::hash_bytes(manifest_xml.as_bytes())
        );
        fs::write(ascmhl_dir.join(CHAIN_FILE_NAME), chain_xml).unwrap();
    }

    #[test]
    fn parses_manifest_paths_with_apostrophes() {
        let xml = sample_manifest_xml("abc")
            .replace("Clips/test.mov", "Transformery.Mest&apos;.Padshih.avi");
        let entries = parse_manifest_xml(xml.as_bytes()).unwrap();
        assert_eq!(entries[0].path, "Transformery.Mest'.Padshih.avi");
    }

    #[test]
    fn rejects_unknown_manifest_hash_algorithm() {
        let xml = sample_manifest_xml("abc").replace("xxh64", "futurehash");
        let error = parse_manifest_xml(xml.as_bytes()).unwrap_err();
        assert!(error
            .to_string()
            .contains("Unsupported MHL hash algorithm: futurehash"));
    }

    #[test]
    fn rejects_unknown_chain_reference_algorithm() {
        let xml = br#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
  <hashlist sequencenr="1"><path>0001_test.mhl</path><futurehash>abc</futurehash></hashlist>
</ascmhldirectory>"#;
        let error = parse_chain_xml(xml).unwrap_err();
        assert!(error.to_string().contains("Unsupported or missing"));
    }

    #[test]
    fn parses_chain_paths_with_apostrophes() {
        let xml = br#"<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
  <hashlist sequencenr="1"><path>0001_Day&apos;s_take.mhl</path><c4>c4deadbeef</c4></hashlist>
</ascmhldirectory>"#;
        let entries = parse_chain_xml(xml).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "0001_Day's_take.mhl");
        assert_eq!(entries[0].reference_hash, "c4deadbeef");
    }

    #[test]
    fn verifies_directory_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let clips = root.join("Clips");
        fs::create_dir_all(&clips).unwrap();
        fs::write(clips.join("test.mov"), b"test video content").unwrap();

        let file_hash = hash_engine::hash_file_sync(
            &clips.join("test.mov"),
            &HashEngineConfig {
                algorithms: vec![HashAlgorithm::XXH64],
                buffer_size: 4 * 1024 * 1024,
            },
        )
        .unwrap()
        .remove(0)
        .hex_digest;

        let manifest_xml = sample_manifest_xml(&file_hash);
        let ascmhl_dir = root.join(ASCMHL_DIR_NAME);
        fs::create_dir_all(&ascmhl_dir).unwrap();
        let manifest_name = "0001_test_2024-01-01_000000Z.mhl";
        fs::write(ascmhl_dir.join(manifest_name), manifest_xml.as_bytes()).unwrap();

        let manifest_hash = super::super::c4::hash_bytes(manifest_xml.as_bytes());
        let chain_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<ascmhldirectory xmlns="urn:ASC:MHL:DIRECTORY:v2.0">
  <hashlist sequencenr="1">
    <path>{}</path>
    <c4>{}</c4>
  </hashlist>
</ascmhldirectory>"#,
            manifest_name, manifest_hash
        );
        fs::write(ascmhl_dir.join(CHAIN_FILE_NAME), chain_xml).unwrap();

        let report = verify_mhl_path(root, MhlVerifyOptions::default()).unwrap();
        assert!(report.summary.success);
        assert_eq!(report.summary.chain_valid, 1);
        assert_eq!(report.summary.passed, 1);
        assert!(report.issues.is_empty());
    }

    #[test]
    fn reports_hash_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("clip.mov"), b"changed").unwrap();

        let manifest = root.join("test.mhl");
        fs::write(
            &manifest,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
  <hashes>
    <hash>
      <path>clip.mov</path>
      <xxh64>0000000000000000</xxh64>
    </hash>
  </hashes>
</hashlist>"#,
        )
        .unwrap();

        let report = verify_mhl_path(&manifest, MhlVerifyOptions::default()).unwrap();
        assert!(!report.summary.success);
        assert_eq!(report.summary.failed, 1);
        assert_eq!(report.issues[0].kind, "hashMismatch");
    }

    #[test]
    fn reports_missing_file_without_a_false_pass() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("test.mhl");
        fs::write(&manifest, sample_manifest_xml("0000000000000000")).unwrap();

        let report = verify_mhl_path(&manifest, MhlVerifyOptions::default()).unwrap();

        assert!(!report.summary.success);
        assert_eq!(report.summary.passed, 0);
        assert_eq!(report.summary.missing, 1);
        assert_eq!(report.issues[0].kind, "missing");
    }

    #[test]
    fn reports_truncated_file_as_hash_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let clips = dir.path().join("Clips");
        fs::create_dir_all(&clips).unwrap();
        let complete = b"test video content";
        let expected = hash_engine::hash_bytes(complete, &[HashAlgorithm::XXH64])
            .remove(0)
            .hex_digest;
        fs::write(clips.join("test.mov"), &complete[..5]).unwrap();
        let manifest = dir.path().join("test.mhl");
        fs::write(&manifest, sample_manifest_xml(&expected)).unwrap();

        let report = verify_mhl_path(&manifest, MhlVerifyOptions::default()).unwrap();

        assert!(!report.summary.success);
        assert_eq!(report.summary.passed, 0);
        assert_eq!(report.summary.failed, 1);
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.kind == "sizeMismatch"));
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.kind == "hashMismatch"));
    }

    #[test]
    fn chain_only_single_manifest_reports_parseable_files() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("test.mhl");
        fs::write(&manifest, sample_manifest_xml("abc")).unwrap();

        let report = verify_mhl_path(
            &manifest,
            MhlVerifyOptions {
                chain_only: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(report.summary.success);
        assert_eq!(report.summary.total_files, 1);
        assert_eq!(report.summary.passed, 0);
    }

    #[test]
    fn manual_verification_honors_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("test.mhl");
        fs::write(
            &manifest,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
  <hashes><hash><path>clip.mov</path><xxh64>0000000000000000</xxh64></hash></hashes>
</hashlist>"#,
        )
        .unwrap();
        fs::write(dir.path().join("clip.mov"), b"content").unwrap();
        let cancel = AtomicBool::new(true);
        let control = MhlVerifyControl {
            cancel_flag: Some(&cancel),
            pause_flag: None,
            on_progress: None,
        };

        let error = verify_mhl_path_with_control(&manifest, MhlVerifyOptions::default(), &control)
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }

    #[test]
    fn foreign_manifest_root_is_rejected_instead_of_vacuously_succeeding() {
        let error =
            parse_manifest_document_xml(br#"<hashlist xmlns="urn:not-asc-mhl" version="2.0"/>"#)
                .unwrap_err();
        assert!(error.to_string().contains("ASC MHL v2 hashlist root"));
    }

    #[test]
    fn failed_hash_action_is_not_accepted_as_integrity_evidence() {
        let xml = sample_manifest_xml("abc").replace("action=\"original\"", "action=\"failed\"");
        let error = parse_manifest_xml(xml.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("failed hash action"));
    }

    #[test]
    fn repeated_curdir_path_aliases_are_rejected_as_duplicates() {
        let xml = sample_manifest_xml("abc").replace(
            "</hashes>",
            "<hash><path size=\"18\">././Clips/test.mov</path>\
             <xxh64 action=\"original\">def</xxh64></hash></hashes>",
        );
        let error = parse_manifest_xml(xml.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("Duplicate path"));
    }

    #[test]
    fn contradictory_recorded_size_cannot_pass_with_a_matching_digest() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("clip.mov"), b"actual bytes").unwrap();
        let digest = hash_engine::hash_file_sync(
            &dir.path().join("clip.mov"),
            &HashEngineConfig {
                algorithms: vec![HashAlgorithm::MD5],
                buffer_size: 4096,
            },
        )
        .unwrap()
        .remove(0)
        .hex_digest;
        let manifest = dir.path().join("test.mhl");
        fs::write(
            &manifest,
            format!(
                "<hashlist xmlns=\"urn:ASC:MHL:v2.0\" version=\"2.0\"><hashes>\
                 <hash><path size=\"999\">clip.mov</path><md5>{digest}</md5></hash>\
                 </hashes></hashlist>"
            ),
        )
        .unwrap();

        let report = verify_mhl_path(&manifest, MhlVerifyOptions::default()).unwrap();
        assert!(!report.summary.success);
        assert_eq!(report.summary.failed, 1);
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.kind == "sizeMismatch"));
    }

    #[test]
    fn malformed_recorded_size_is_rejected_instead_of_ignored() {
        let xml = br#"<hashlist xmlns="urn:ASC:MHL:v2.0" version="2.0"><hashes>
            <hash><path size="not-an-integer">clip.mov</path><md5>abc</md5></hash>
        </hashes></hashlist>"#;
        let error = parse_manifest_xml(xml).unwrap_err();
        assert!(error.to_string().contains("invalid file size"));
    }

    #[test]
    fn directory_verification_rejects_chain_manifest_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ascmhl = root.join(ASCMHL_DIR_NAME);
        fs::create_dir(&ascmhl).unwrap();
        let outside = root.join("outside.mhl");
        fs::write(&outside, sample_manifest_xml("abc")).unwrap();
        let reference = super::super::c4::hash_bytes(&fs::read(&outside).unwrap());
        fs::write(
            ascmhl.join(CHAIN_FILE_NAME),
            format!(
                "<ascmhldirectory xmlns=\"urn:ASC:MHL:DIRECTORY:v2.0\">\
                 <hashlist sequencenr=\"1\"><path>../outside.mhl</path><c4>{reference}</c4></hashlist>\
                 </ascmhldirectory>"
            ),
        )
        .unwrap();

        let error = verify_mhl_path(root, MhlVerifyOptions::default()).unwrap_err();
        assert!(error.to_string().contains("escapes ascmhl directory"));
    }

    #[cfg(unix)]
    #[test]
    fn media_symlink_cannot_escape_verification_root() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        fs::create_dir(&root).unwrap();
        let outside = dir.path().join("outside.mov");
        fs::write(&outside, b"outside bytes").unwrap();
        symlink(&outside, root.join("clip.mov")).unwrap();
        let digest = hash_engine::hash_file_sync(
            &outside,
            &HashEngineConfig {
                algorithms: vec![HashAlgorithm::MD5],
                buffer_size: 4096,
            },
        )
        .unwrap()
        .remove(0)
        .hex_digest;
        let manifest = root.join("test.mhl");
        fs::write(
            &manifest,
            format!(
                "<hashlist xmlns=\"urn:ASC:MHL:v2.0\" version=\"2.0\"><hashes>\
                 <hash><path>clip.mov</path><md5>{digest}</md5></hash></hashes></hashlist>"
            ),
        )
        .unwrap();

        let report = verify_mhl_path(&manifest, MhlVerifyOptions::default()).unwrap();
        assert!(!report.summary.success);
        assert!(report.issues.iter().any(|issue| issue.kind == "unsafePath"));
    }

    #[test]
    fn rejects_manifest_paths_outside_root() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("test.mhl");
        fs::write(
            &manifest,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
  <hashes>
    <hash>
      <path>../outside.mov</path>
      <xxh64>0000000000000000</xxh64>
    </hash>
  </hashes>
</hashlist>"#,
        )
        .unwrap();

        let report = verify_mhl_path(&manifest, MhlVerifyOptions::default()).unwrap();

        assert!(!report.summary.success);
        assert_eq!(report.summary.errors, 1);
        assert_eq!(report.issues[0].kind, "unsafePath");
    }

    #[test]
    fn rejects_empty_manifest_truncated_xml_and_preserves_path_whitespace() {
        let dir = tempfile::tempdir().unwrap();
        // Empty <hashes/> must NEVER report success=true
        let empty = dir.path().join("empty.mhl");
        fs::write(
            &empty,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
  <hashes/>
</hashlist>"#,
        )
        .unwrap();
        let report = verify_mhl_path(&empty, MhlVerifyOptions::default()).unwrap();
        assert!(!report.summary.success);

        // Truncated XML must fail
        let truncated = br#"<?xml version="1.0" encoding="UTF-8"?>
<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0"><hashes><hash><path>a.mov</path>"#;
        assert!(parse_manifest_xml(truncated).is_err());

        // Significant spaces in <path> must be preserved (no global trim_text)
        let spaced = br#"<?xml version="1.0" encoding="UTF-8"?>
<hashlist version="2.0" xmlns="urn:ASC:MHL:v2.0">
  <hashes>
    <hash>
      <path size="4"> spaced clip .mov </path>
      <xxh64>0ea03b369a463d9d</xxh64>
    </hash>
  </hashes>
</hashlist>"#;
        let entries = parse_manifest_xml(spaced).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, " spaced clip .mov ");
    }
}

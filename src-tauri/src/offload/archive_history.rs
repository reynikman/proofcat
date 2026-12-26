//! Archive history — what a destination's ASC MHL chain says happened to it,
//! generation by generation.
//!
//! Boundaries (roadmap, v0.4):
//! - a generation records the files that one run wrote or re-hashed, not a
//!   snapshot of the whole archive. A path an older generation recorded and a
//!   newer one does not mention was therefore *not recorded* by that run, never
//!   "deleted": a chain cannot prove a deletion, so nothing here reports one;
//! - a difference is claimed only from evidence — a hash algorithm both
//!   generations recorded and that disagrees, or two recorded sizes that
//!   disagree. With neither, the file is `NOT_COMPARABLE` rather than guessed
//!   unchanged;
//! - this is manifest parsing only. It shows what the archive was told to
//!   record, not that those bytes are still on the disk today. Only MHL
//!   verification answers that, because only verification reads them, and
//!   `proves_current_content` says so in the payload itself.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::hash_engine::HashAlgorithm;
use super::mhl::verifier::{visit_archive_generations, ArchiveGeneration, ManifestFileEntry};

pub const ARCHIVE_HISTORY_SCHEMA_VERSION: u32 = 1;

/// A generation that re-records ten thousand files produces a list no operator
/// reads. Counts stay exact for every file; only the listing is sampled.
pub const HISTORY_CHANGE_SAMPLE_LIMIT: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChangeClass {
    /// The chain records this path for the first time in this generation.
    Added,
    /// A hash or size recorded earlier disagrees with this generation's, so the
    /// archived file provably differs from what the chain held before.
    Changed,
    /// Recorded again with an identical hash: the same bytes, re-attested.
    Unchanged,
    /// Recorded again with nothing in common to compare — no shared algorithm
    /// and no two sizes. Reported as such instead of assumed either way.
    NotComparable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationChange {
    pub rel_path: String,
    pub class: ChangeClass,
    pub size: Option<u64>,
    pub previous_size: Option<u64>,
    pub previous_generation: Option<u32>,
    /// The algorithm the comparison actually used, when both generations shared
    /// one. Absent means the verdict came from sizes alone.
    pub algorithm: Option<HashAlgorithm>,
    pub hash: Option<String>,
    pub previous_hash: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationSummary {
    pub recorded_files: usize,
    /// Sum of the sizes this generation wrote down. Files recorded without a
    /// size contribute nothing rather than zero-filling the total.
    pub recorded_bytes: u64,
    pub added: usize,
    pub changed: usize,
    pub unchanged: usize,
    pub not_comparable: usize,
    /// Paths earlier generations recorded that this one is silent about.
    /// Silence is not deletion — this run simply did not cover them.
    pub not_recorded: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationHistory {
    pub generation: u32,
    pub manifest_path: String,
    pub created_at: Option<String>,
    pub process: Option<String>,
    pub tool: Option<String>,
    pub summary: GenerationSummary,
    /// Added and changed paths only. Re-attesting an unchanged file is the bulk
    /// of a chain and the least informative line of the list; its count stays in
    /// the summary.
    pub changes: Vec<GenerationChange>,
    pub changes_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveHistory {
    pub schema_version: u32,
    pub checked_at: String,
    pub path: String,
    pub generations: Vec<GenerationHistory>,
    /// Distinct paths the chain has ever recorded.
    pub total_paths: usize,
    /// Paths a later generation recorded differently than an earlier one.
    pub changed_paths: usize,
    /// Always false. Reading a chain proves what was written down, never that
    /// the archive still holds those bytes; only MHL verification reads them.
    pub proves_current_content: bool,
}

#[derive(Debug, Clone)]
struct RecordedHash {
    generation: u32,
    size: Option<u64>,
    hash: String,
}

/// Bounded history for one path: its latest known recorded size plus only the newest
/// value for each supported algorithm. Re-attesting one path for years therefore
/// consumes constant memory instead of retaining one record per generation.
#[derive(Debug, Clone, Default)]
struct KnownFile {
    latest_generation: u32,
    latest_size: Option<u64>,
    latest_size_generation: Option<u32>,
    hashes: HashMap<HashAlgorithm, RecordedHash>,
}

/// Manifest paths are POSIX-relative to the media root; tolerate a leading `./`
/// and Windows separators so a chain written elsewhere still lines up with the
/// same file in another generation. Unlike the incremental planner this never
/// resolves a path against the filesystem. An absolute path is malformed but is
/// preserved as distinct evidence rather than silently merged with a relative one.
fn normalize_rel_path(path: &str) -> String {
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

/// Compare one manifest entry against all earlier records of the same path. The
/// newest comparable record supplies the displayed evidence, but an intervening
/// generation using another algorithm must not erase older comparable evidence.
fn classify(previous: Option<&KnownFile>, entry: &ManifestFileEntry) -> GenerationChange {
    let base = GenerationChange {
        rel_path: normalize_rel_path(&entry.path),
        class: ChangeClass::Added,
        size: entry.size,
        previous_size: previous.and_then(|previous| previous.latest_size),
        previous_generation: previous.map(|previous| previous.latest_generation),
        algorithm: None,
        hash: None,
        previous_hash: None,
    };
    let Some(previous) = previous else {
        return base;
    };

    let size_changed = matches!(
        (entry.size, previous.latest_size),
        (Some(size), Some(earlier)) if size != earlier
    );

    let newest_hash_generation = entry
        .hashes
        .keys()
        .filter_map(|algorithm| previous.hashes.get(algorithm))
        .map(|record| record.generation)
        .max();
    let comparison_generation = newest_hash_generation;

    let Some(comparison_generation) = comparison_generation else {
        if size_changed {
            return GenerationChange {
                class: ChangeClass::Changed,
                previous_size: previous.latest_size,
                previous_generation: previous.latest_size_generation,
                ..base
            };
        }
        return GenerationChange {
            class: ChangeClass::NotComparable,
            ..base
        };
    };
    let mut shared: Vec<(HashAlgorithm, &String, &RecordedHash)> = entry
        .hashes
        .iter()
        .filter_map(|(algorithm, hash)| {
            previous
                .hashes
                .get(algorithm)
                .filter(|record| record.generation == comparison_generation)
                .map(|record| (*algorithm, hash, record))
        })
        .collect();
    shared.sort_by_key(|(algorithm, _, _)| algorithm.to_string());
    if let Some((algorithm, hash, earlier)) = shared
        .iter()
        .find(|(algorithm, hash, earlier)| !algorithm.digest_matches(hash, &earlier.hash))
    {
        return GenerationChange {
            class: ChangeClass::Changed,
            previous_size: earlier.size,
            previous_generation: Some(earlier.generation),
            algorithm: Some(*algorithm),
            hash: Some((*hash).clone()),
            previous_hash: Some(earlier.hash.clone()),
            ..base
        };
    }
    if size_changed {
        return GenerationChange {
            class: ChangeClass::Changed,
            previous_size: previous.latest_size,
            previous_generation: previous.latest_size_generation,
            ..base
        };
    }
    let comparison_size = shared
        .first()
        .and_then(|(_, _, record)| record.size)
        .or(
            (Some(comparison_generation) == previous.latest_size_generation)
                .then_some(previous.latest_size)
                .flatten(),
        );
    if matches!((entry.size, comparison_size), (Some(size), Some(earlier)) if size != earlier) {
        return GenerationChange {
            class: ChangeClass::Changed,
            previous_size: comparison_size,
            previous_generation: Some(comparison_generation),
            ..base
        };
    }
    if let Some((algorithm, hash, earlier)) = shared.first() {
        return GenerationChange {
            class: ChangeClass::Unchanged,
            previous_size: earlier.size,
            previous_generation: Some(earlier.generation),
            algorithm: Some(*algorithm),
            hash: Some((*hash).clone()),
            previous_hash: Some(earlier.hash.clone()),
            ..base
        };
    }

    GenerationChange {
        class: ChangeClass::NotComparable,
        ..base
    }
}

fn class_rank(class: ChangeClass) -> u8 {
    match class {
        ChangeClass::Changed => 0,
        ChangeClass::Added => 1,
        ChangeClass::NotComparable => 2,
        ChangeClass::Unchanged => 3,
    }
}

struct HistoryBuilder {
    path: String,
    known: BTreeMap<String, KnownFile>,
    changed_paths: BTreeSet<String>,
    history: Vec<GenerationHistory>,
}

impl HistoryBuilder {
    fn new(path: String) -> Self {
        Self {
            path,
            known: BTreeMap::new(),
            changed_paths: BTreeSet::new(),
            history: Vec::new(),
        }
    }

    fn push(&mut self, generation: &ArchiveGeneration) {
        let mut summary = GenerationSummary::default();
        let mut changes = Vec::new();

        for entry in &generation.entries {
            let rel_path = normalize_rel_path(&entry.path);
            if rel_path.is_empty() {
                continue;
            }
            summary.recorded_files += 1;
            if let Some(size) = entry.size {
                summary.recorded_bytes = summary.recorded_bytes.saturating_add(size);
            }

            let change = classify(self.known.get(&rel_path), entry);
            match change.class {
                ChangeClass::Added => summary.added += 1,
                ChangeClass::Changed => {
                    summary.changed += 1;
                    self.changed_paths.insert(rel_path.clone());
                }
                ChangeClass::Unchanged => summary.unchanged += 1,
                ChangeClass::NotComparable => summary.not_comparable += 1,
            }
            if matches!(change.class, ChangeClass::Added | ChangeClass::Changed) {
                changes.push(change);
            }

            let known = self.known.entry(rel_path).or_default();
            known.latest_generation = generation.generation;
            if let Some(size) = entry.size {
                known.latest_size = Some(size);
                known.latest_size_generation = Some(generation.generation);
            }
            for (algorithm, hash) in &entry.hashes {
                known.hashes.insert(
                    *algorithm,
                    RecordedHash {
                        generation: generation.generation,
                        size: entry.size,
                        hash: hash.clone(),
                    },
                );
            }
        }

        summary.not_recorded = self
            .known
            .values()
            .filter(|file| file.latest_generation != generation.generation)
            .count();

        changes.sort_by(|a, b| {
            class_rank(a.class)
                .cmp(&class_rank(b.class))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        let changes_truncated = changes.len() > HISTORY_CHANGE_SAMPLE_LIMIT;
        changes.truncate(HISTORY_CHANGE_SAMPLE_LIMIT);

        self.history.push(GenerationHistory {
            generation: generation.generation,
            manifest_path: generation.manifest_path.to_string_lossy().to_string(),
            created_at: generation.meta.created_at.clone(),
            process: generation.meta.process.clone(),
            tool: generation.meta.tool.clone(),
            summary,
            changes,
            changes_truncated,
        });
    }

    fn finish(self) -> ArchiveHistory {
        ArchiveHistory {
            schema_version: ARCHIVE_HISTORY_SCHEMA_VERSION,
            checked_at: chrono::Utc::now().to_rfc3339(),
            path: self.path,
            generations: self.history,
            total_paths: self.known.len(),
            changed_paths: self.changed_paths.len(),
            proves_current_content: false,
        }
    }
}

/// Walk the chain oldest generation first. Generations are sorted by number: the
/// diff's whole meaning is the order they were written in, not chain-file order.
pub fn build_history(path: String, generations: &[ArchiveGeneration]) -> ArchiveHistory {
    let mut ordered: Vec<&ArchiveGeneration> = generations.iter().collect();
    ordered.sort_by_key(|generation| generation.generation);
    let mut builder = HistoryBuilder::new(path);
    for generation in ordered {
        builder.push(generation);
    }
    builder.finish()
}

/// Read the chain at `root` and diff it. Metadata only: no media byte is read.
pub fn read_history(root: &Path) -> Result<ArchiveHistory> {
    let mut builder = HistoryBuilder::new(root.to_string_lossy().to_string());
    visit_archive_generations(root, |generation| {
        builder.push(&generation);
        Ok(())
    })?;
    Ok(builder.finish())
}

#[cfg(test)]
mod tests {
    use super::super::mhl::verifier::ManifestMeta;
    use super::*;

    fn entry(path: &str, size: Option<u64>, hashes: &[(HashAlgorithm, &str)]) -> ManifestFileEntry {
        ManifestFileEntry {
            path: path.to_string(),
            size,
            hashes: hashes
                .iter()
                .map(|(algorithm, hash)| (*algorithm, (*hash).to_string()))
                .collect(),
        }
    }

    fn generation(number: u32, entries: Vec<ManifestFileEntry>) -> ArchiveGeneration {
        ArchiveGeneration {
            generation: number,
            manifest_path: std::path::PathBuf::from(format!("ascmhl/{number:04}.mhl")),
            meta: ManifestMeta::default(),
            entries,
        }
    }

    fn xxh(hash: &str) -> Vec<(HashAlgorithm, &str)> {
        vec![(HashAlgorithm::XXH64, hash)]
    }

    #[test]
    fn the_first_generation_is_all_additions() {
        let history = build_history(
            "/dest".to_string(),
            &[generation(
                1,
                vec![
                    entry("a.mov", Some(10), &xxh("aa")),
                    entry("b.mov", Some(20), &xxh("bb")),
                ],
            )],
        );

        let first = &history.generations[0];
        assert_eq!(first.summary.added, 2);
        assert_eq!(first.summary.recorded_bytes, 30);
        assert_eq!(first.summary.not_recorded, 0);
        assert_eq!(history.total_paths, 2);
        assert_eq!(history.changed_paths, 0);
    }

    #[test]
    fn a_rewritten_file_is_reported_as_changed_with_both_hashes() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("a.mov", Some(10), &xxh("aa"))]),
                generation(2, vec![entry("a.mov", Some(11), &xxh("cc"))]),
            ],
        );

        let second = &history.generations[1];
        assert_eq!(second.summary.changed, 1);
        assert_eq!(second.summary.added, 0);
        let change = &second.changes[0];
        assert_eq!(change.class, ChangeClass::Changed);
        assert_eq!(change.algorithm, Some(HashAlgorithm::XXH64));
        assert_eq!(change.previous_hash.as_deref(), Some("aa"));
        assert_eq!(change.hash.as_deref(), Some("cc"));
        assert_eq!(change.previous_generation, Some(1));
        assert_eq!(history.changed_paths, 1);
    }

    #[test]
    fn re_attesting_the_same_bytes_is_not_a_change_and_is_not_listed() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("a.mov", Some(10), &xxh("aa"))]),
                generation(2, vec![entry("a.mov", Some(10), &xxh("AA"))]),
            ],
        );

        let second = &history.generations[1];
        assert_eq!(second.summary.unchanged, 1);
        assert_eq!(second.summary.changed, 0);
        // The bulk of a chain is re-attestation; it belongs in the count, not in
        // a list the operator has to scroll past.
        assert!(second.changes.is_empty());
    }

    #[test]
    fn c4_history_comparison_is_case_sensitive() {
        let canonical = super::super::mhl::c4::hash_bytes(b"media");
        let alphabet = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
        let mut changed = canonical.clone().into_bytes();
        let (index, swapped) = changed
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
        changed[index] = swapped;
        let changed = String::from_utf8(changed).unwrap();

        let history = build_history(
            "/dest".to_string(),
            &[
                generation(
                    1,
                    vec![entry("a.mov", Some(10), &[(HashAlgorithm::C4, &canonical)])],
                ),
                generation(
                    2,
                    vec![entry("a.mov", Some(10), &[(HashAlgorithm::C4, &changed)])],
                ),
            ],
        );

        assert_eq!(history.generations[1].summary.changed, 1);
        assert_eq!(history.generations[1].summary.unchanged, 0);
    }

    #[test]
    fn a_path_a_later_generation_omits_is_uncovered_never_deleted() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(
                    1,
                    vec![
                        entry("a.mov", Some(10), &xxh("aa")),
                        entry("b.mov", Some(20), &xxh("bb")),
                    ],
                ),
                generation(2, vec![entry("a.mov", Some(10), &xxh("aa"))]),
            ],
        );

        let second = &history.generations[1];
        assert_eq!(second.summary.not_recorded, 1);
        // Nothing in the payload claims the file left the archive.
        assert!(second
            .changes
            .iter()
            .all(|change| change.rel_path != "b.mov"));
        assert_eq!(history.total_paths, 2);
    }

    #[test]
    fn without_a_shared_algorithm_only_a_size_difference_proves_a_change() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(
                    1,
                    vec![
                        entry("same.mov", Some(10), &[(HashAlgorithm::MD5, "aa")]),
                        entry("grown.mov", Some(10), &[(HashAlgorithm::MD5, "bb")]),
                    ],
                ),
                generation(
                    2,
                    vec![
                        entry("same.mov", Some(10), &xxh("zz")),
                        entry("grown.mov", Some(99), &xxh("zz")),
                    ],
                ),
            ],
        );

        let second = &history.generations[1];
        assert_eq!(second.summary.changed, 1);
        assert_eq!(second.summary.not_comparable, 1);
        let changed = &second.changes[0];
        assert_eq!(changed.rel_path, "grown.mov");
        // Sizes decided it, so no algorithm may be presented as the evidence.
        assert_eq!(changed.algorithm, None);
    }

    #[test]
    fn generations_are_diffed_in_written_order_not_chain_order() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(2, vec![entry("a.mov", Some(11), &xxh("cc"))]),
                generation(1, vec![entry("a.mov", Some(10), &xxh("aa"))]),
            ],
        );

        assert_eq!(history.generations[0].generation, 1);
        assert_eq!(history.generations[0].summary.added, 1);
        assert_eq!(history.generations[1].summary.changed, 1);
    }

    #[test]
    fn separator_and_prefix_differences_are_the_same_path() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("DCIM/A/a.mov", Some(10), &xxh("aa"))]),
                generation(2, vec![entry("./DCIM\\A/a.mov", Some(10), &xxh("aa"))]),
            ],
        );

        assert_eq!(history.total_paths, 1);
        assert_eq!(history.generations[1].summary.unchanged, 1);
        assert_eq!(history.generations[1].summary.not_recorded, 0);
    }

    #[test]
    fn repeated_curdir_prefixes_are_the_same_history_path() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("a.mov", Some(10), &xxh("aa"))]),
                generation(2, vec![entry("././a.mov", Some(10), &xxh("aa"))]),
            ],
        );

        assert_eq!(history.total_paths, 1);
        assert_eq!(history.generations[1].summary.unchanged, 1);
        assert_eq!(history.generations[1].summary.not_recorded, 0);
    }

    #[test]
    fn a_history_never_claims_the_bytes_are_still_there() {
        let history = build_history(
            "/dest".to_string(),
            &[generation(1, vec![entry("a.mov", Some(10), &xxh("aa"))])],
        );
        let json = serde_json::to_value(&history).unwrap();

        assert_eq!(json["provesCurrentContent"], serde_json::Value::Bool(false));
        assert_eq!(json["schemaVersion"], ARCHIVE_HISTORY_SCHEMA_VERSION);
    }

    #[test]
    fn a_huge_generation_keeps_exact_counts_and_samples_the_listing() {
        let entries: Vec<ManifestFileEntry> = (0..HISTORY_CHANGE_SAMPLE_LIMIT + 30)
            .map(|index| entry(&format!("clip{index:05}.mov"), Some(1), &xxh("aa")))
            .collect();
        let history = build_history("/dest".to_string(), &[generation(1, entries)]);

        let first = &history.generations[0];
        assert_eq!(first.summary.added, HISTORY_CHANGE_SAMPLE_LIMIT + 30);
        assert_eq!(first.changes.len(), HISTORY_CHANGE_SAMPLE_LIMIT);
        assert!(first.changes_truncated);
    }

    #[test]
    fn conflicting_recorded_sizes_are_changed_even_when_a_hash_matches() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("a.mov", Some(10), &xxh("aa"))]),
                generation(2, vec![entry("a.mov", Some(99), &xxh("aa"))]),
            ],
        );

        assert_eq!(history.generations[1].summary.changed, 1);
        assert_eq!(history.generations[1].summary.unchanged, 0);
    }

    #[test]
    fn a_generation_uses_older_comparable_evidence_when_the_latest_is_incomparable() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(
                    1,
                    vec![entry("a.mov", Some(10), &[(HashAlgorithm::MD5, "aa")])],
                ),
                generation(2, vec![entry("a.mov", Some(10), &xxh("zz"))]),
                generation(
                    3,
                    vec![entry("a.mov", Some(10), &[(HashAlgorithm::MD5, "bb")])],
                ),
            ],
        );

        let third = &history.generations[2];
        assert_eq!(third.summary.changed, 1);
        assert_eq!(third.summary.not_comparable, 0);
        assert_eq!(third.changes[0].previous_generation, Some(1));
    }

    #[test]
    fn an_intermediate_missing_size_does_not_erase_older_size_evidence() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(
                    1,
                    vec![entry("a.mov", Some(10), &[(HashAlgorithm::MD5, "aa")])],
                ),
                generation(2, vec![entry("a.mov", None, &xxh("zz"))]),
                generation(
                    3,
                    vec![entry("a.mov", Some(20), &[(HashAlgorithm::SHA1, "bb")])],
                ),
            ],
        );

        let third = &history.generations[2];
        assert_eq!(third.summary.changed, 1);
        assert_eq!(third.summary.not_comparable, 0);
        assert_eq!(third.changes[0].previous_size, Some(10));
        assert_eq!(third.changes[0].previous_generation, Some(1));
    }

    #[test]
    fn newer_equal_hash_without_size_cannot_hide_an_older_size_change() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("a.mov", Some(10), &xxh("same"))]),
                generation(2, vec![entry("a.mov", None, &xxh("same"))]),
                generation(3, vec![entry("a.mov", Some(20), &xxh("same"))]),
            ],
        );

        let third = &history.generations[2];
        assert_eq!(third.summary.changed, 1);
        assert_eq!(third.summary.unchanged, 0);
        assert_eq!(third.changes[0].previous_size, Some(10));
        assert_eq!(third.changes[0].previous_generation, Some(1));
    }

    #[test]
    fn the_newest_comparable_record_wins_over_an_older_difference() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("a.mov", Some(10), &xxh("old"))]),
                generation(2, vec![entry("a.mov", Some(10), &xxh("new"))]),
                generation(3, vec![entry("a.mov", Some(10), &xxh("new"))]),
            ],
        );

        let third = &history.generations[2];
        assert_eq!(third.summary.unchanged, 1);
        assert_eq!(third.summary.changed, 0);
    }

    #[test]
    fn absolute_and_relative_manifest_paths_remain_distinct_evidence() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry("/DCIM/a.mov", Some(10), &xxh("aa"))]),
                generation(2, vec![entry("DCIM/a.mov", Some(10), &xxh("aa"))]),
            ],
        );

        assert_eq!(history.total_paths, 2);
        assert_eq!(history.generations[1].summary.added, 1);
        assert_eq!(history.generations[1].summary.not_recorded, 1);
    }

    #[test]
    fn malformed_dot_slash_path_does_not_merge_with_an_absolute_path() {
        let history = build_history(
            "/dest".to_string(),
            &[
                generation(1, vec![entry(".//a.mov", Some(10), &xxh("aa"))]),
                generation(2, vec![entry("/a.mov", Some(10), &xxh("aa"))]),
            ],
        );

        assert_eq!(history.total_paths, 2);
        assert_eq!(history.generations[1].summary.added, 1);
        assert_eq!(history.generations[1].summary.not_recorded, 1);
    }
}

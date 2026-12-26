//! Incremental archive planning — what a re-offload to an existing archive
//! would actually have to copy, decided before anything is read or written.
//!
//! Boundaries (roadmap, v0.4):
//! - the plan is derived from evidence, never from timestamps. A file counts as
//!   already archived because the destination's ASC MHL chain records it, not
//!   because its modification time looks unchanged;
//! - the plan is a prediction, not an authorization. It cannot skip a file. The
//!   copy engine keeps deciding that on its own terms — it hashes the source and
//!   the destination and skips only on identical content — so a wrong plan costs
//!   a wrong forecast, never a wrong archive. `authorizes_skip` says so in the
//!   payload itself;
//! - size is used only as a *difference* detector. A different size proves the
//!   file changed; an equal size proves nothing, which is why matching entries
//!   are reported as `ALREADY_ARCHIVED` and still get hash-verified during the
//!   copy;
//! - a manifest claim is a claim about the past. Whether the archive still holds
//!   those bytes is the job of MHL verification, which reads them; this module
//!   deliberately reads no media.
use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::checkpoint::JobListEntry;
use super::mhl::verifier::{visit_archive_generations, ArchiveGeneration};

pub const INCREMENTAL_PLAN_SCHEMA_VERSION: u32 = 1;

/// A long card produces a per-file list no operator reads. The summary stays
/// exact for every file; only the listing below it is sampled.
pub const PLAN_ENTRY_SAMPLE_LIMIT: usize = 500;

/// One file of the live source, as the offload scan sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEntry {
    pub rel_path: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PlanClass {
    /// The chain has no entry for this path: a full copy is expected.
    New,
    /// The chain records this path at the same size. The copy still verifies it
    /// by hash before skipping.
    AlreadyArchived,
    /// The chain records this path at a different size, so the file provably
    /// changed and will be rewritten.
    Changed,
    /// The chain records a path the current source no longer has. Reported for
    /// awareness only — an offload never deletes from a destination.
    MissingFromSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    pub rel_path: String,
    pub class: PlanClass,
    /// Current size on the source. Absent for `MISSING_FROM_SOURCE`.
    pub source_size: Option<u64>,
    /// Size recorded by the chain, when that generation wrote one.
    pub archived_size: Option<u64>,
    /// Newest generation that records this path.
    pub generation: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanSummary {
    pub new_files: usize,
    pub new_bytes: u64,
    pub already_archived_files: usize,
    pub already_archived_bytes: u64,
    pub changed_files: usize,
    pub changed_bytes: u64,
    pub missing_from_source_files: usize,
}

impl PlanSummary {
    /// Bytes a re-offload is expected to write. Not a promise: the copy engine
    /// may still rewrite an `ALREADY_ARCHIVED` file whose hash does not match.
    pub fn expected_copy_bytes(&self) -> u64 {
        self.new_bytes.saturating_add(self.changed_bytes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationPlan {
    pub destination: String,
    /// Whether a readable ASC MHL chain was found at this destination.
    pub archive_present: bool,
    pub generations: u32,
    pub latest_generation: Option<u32>,
    /// Why the chain could not be read, when one exists but is unusable. The
    /// plan then degrades to "everything is new" rather than to a guess.
    pub archive_error: Option<String>,
    /// Newest checkpointed job that wrote this source to this destination.
    pub last_job: Option<JobListEntry>,
    pub summary: PlanSummary,
    pub entries: Vec<PlanEntry>,
    pub entries_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncrementalPlan {
    pub schema_version: u32,
    pub checked_at: String,
    pub source: String,
    pub total_source_files: usize,
    pub total_source_bytes: u64,
    pub destinations: Vec<DestinationPlan>,
    /// Always false. A plan forecasts a copy; only the copy engine's own hash
    /// comparison may skip a file, and only for that one run.
    pub authorizes_skip: bool,
}

/// What one destination's chain claims to hold, flattened across generations.
#[derive(Debug, Clone, Default)]
pub struct ArchiveIndex {
    pub generations: u32,
    pub latest_generation: Option<u32>,
    files: BTreeMap<String, ArchivedFile>,
}

#[derive(Debug, Clone, Copy)]
struct ArchivedFile {
    size: Option<u64>,
    generation: u32,
}

impl ArchiveIndex {
    fn ingest(&mut self, generation: &ArchiveGeneration) {
        self.generations = self.generations.saturating_add(1);
        self.latest_generation = Some(match self.latest_generation {
            Some(current) if current > generation.generation => current,
            _ => generation.generation,
        });
        for entry in &generation.entries {
            let Some(path) = normalize_rel_path(&entry.path) else {
                continue;
            };
            match self.files.get(&path) {
                Some(existing) if existing.generation > generation.generation => {}
                _ => {
                    self.files.insert(
                        path,
                        ArchivedFile {
                            size: entry.size,
                            generation: generation.generation,
                        },
                    );
                }
            }
        }
    }

    /// Later generations win: the newest record of a path is what the archive
    /// currently claims about it.
    pub fn from_generations(generations: &[ArchiveGeneration]) -> Self {
        let mut index = Self::default();
        let mut ordered: Vec<&ArchiveGeneration> = generations.iter().collect();
        ordered.sort_by_key(|generation| generation.generation);
        for generation in ordered {
            index.ingest(generation);
        }
        index
    }

    pub fn read(destination: &Path) -> Result<Self> {
        let mut index = Self::default();
        visit_archive_generations(destination, |generation| {
            index.ingest(&generation);
            Ok(())
        })?;
        Ok(index)
    }
}

/// Manifest paths are POSIX-relative to the media root; tolerate a leading
/// `./` and Windows separators so a chain written elsewhere still matches.
fn normalize_rel_path(path: &str) -> Option<String> {
    let normalized = path.trim().replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains(':')
        || normalized
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return None;
    }
    Some(normalized.to_string())
}

/// Classify one destination. `index` of `None` means no usable chain, in which
/// case there is no evidence at all and every file is reported as new — even if
/// the copy would later find identical bytes and skip them.
pub fn plan_destination(
    destination: String,
    source: &[SourceEntry],
    index: Option<&ArchiveIndex>,
    archive_error: Option<String>,
    last_job: Option<JobListEntry>,
) -> DestinationPlan {
    let mut summary = PlanSummary::default();
    let mut entries = Vec::new();

    for file in source {
        let rel_path = normalize_rel_path(&file.rel_path).unwrap_or_else(|| file.rel_path.clone());
        let archived = index.and_then(|index| index.files.get(&rel_path).copied());
        let class = match archived {
            None => {
                summary.new_files += 1;
                summary.new_bytes = summary.new_bytes.saturating_add(file.size);
                PlanClass::New
            }
            Some(archived) if archived.size.is_some_and(|size| size != file.size) => {
                summary.changed_files += 1;
                summary.changed_bytes = summary.changed_bytes.saturating_add(file.size);
                PlanClass::Changed
            }
            Some(_) => {
                summary.already_archived_files += 1;
                summary.already_archived_bytes =
                    summary.already_archived_bytes.saturating_add(file.size);
                PlanClass::AlreadyArchived
            }
        };
        entries.push(PlanEntry {
            rel_path,
            class,
            source_size: Some(file.size),
            archived_size: archived.and_then(|archived| archived.size),
            generation: archived.map(|archived| archived.generation),
        });
    }

    if let Some(index) = index {
        let live: std::collections::BTreeSet<String> = source
            .iter()
            .filter_map(|file| normalize_rel_path(&file.rel_path))
            .collect();
        for (path, archived) in &index.files {
            if live.contains(path) {
                continue;
            }
            summary.missing_from_source_files += 1;
            entries.push(PlanEntry {
                rel_path: path.clone(),
                class: PlanClass::MissingFromSource,
                source_size: None,
                archived_size: archived.size,
                generation: Some(archived.generation),
            });
        }
    }

    // The operator needs the exceptions first; carried files are the bulk and
    // the least interesting line of the list.
    entries.sort_by(|a, b| {
        class_rank(a.class)
            .cmp(&class_rank(b.class))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    let entries_truncated = entries.len() > PLAN_ENTRY_SAMPLE_LIMIT;
    entries.truncate(PLAN_ENTRY_SAMPLE_LIMIT);

    DestinationPlan {
        destination,
        archive_present: index.is_some(),
        generations: index.map(|index| index.generations).unwrap_or(0),
        latest_generation: index.and_then(|index| index.latest_generation),
        archive_error,
        last_job,
        summary,
        entries,
        entries_truncated,
    }
}

fn class_rank(class: PlanClass) -> u8 {
    match class {
        PlanClass::Changed => 0,
        PlanClass::New => 1,
        PlanClass::MissingFromSource => 2,
        PlanClass::AlreadyArchived => 3,
    }
}

pub fn build_plan(
    source: String,
    files: &[SourceEntry],
    destinations: Vec<DestinationPlan>,
) -> IncrementalPlan {
    IncrementalPlan {
        schema_version: INCREMENTAL_PLAN_SCHEMA_VERSION,
        checked_at: chrono::Utc::now().to_rfc3339(),
        source,
        total_source_files: files.len(),
        total_source_bytes: files.iter().map(|file| file.size).sum(),
        destinations,
        authorizes_skip: false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::mhl::verifier::ManifestFileEntry;
    use super::*;
    use std::collections::HashMap;

    fn source(entries: &[(&str, u64)]) -> Vec<SourceEntry> {
        entries
            .iter()
            .map(|(path, size)| SourceEntry {
                rel_path: (*path).to_string(),
                size: *size,
            })
            .collect()
    }

    fn generation(number: u32, entries: &[(&str, Option<u64>)]) -> ArchiveGeneration {
        ArchiveGeneration {
            generation: number,
            manifest_path: std::path::PathBuf::from("ascmhl"),
            meta: Default::default(),
            entries: entries
                .iter()
                .map(|(path, size)| ManifestFileEntry {
                    path: (*path).to_string(),
                    size: *size,
                    hashes: HashMap::new(),
                })
                .collect(),
        }
    }

    fn plan(source: &[SourceEntry], index: Option<&ArchiveIndex>) -> DestinationPlan {
        plan_destination("/dest".to_string(), source, index, None, None)
    }

    #[test]
    fn a_second_shoot_day_only_plans_the_new_clips() {
        let index = ArchiveIndex::from_generations(&[generation(
            1,
            &[("A001.mov", Some(10)), ("A002.mov", Some(20))],
        )]);
        let result = plan(
            &source(&[("A001.mov", 10), ("A002.mov", 20), ("A003.mov", 30)]),
            Some(&index),
        );

        assert_eq!(result.summary.new_files, 1);
        assert_eq!(result.summary.new_bytes, 30);
        assert_eq!(result.summary.already_archived_files, 2);
        assert_eq!(result.summary.changed_files, 0);
        assert_eq!(result.summary.expected_copy_bytes(), 30);
    }

    #[test]
    fn a_different_size_is_a_change_and_an_equal_size_is_only_a_candidate() {
        let index = ArchiveIndex::from_generations(&[generation(
            1,
            &[("a.mov", Some(10)), ("b.mov", None)],
        )]);
        let result = plan(&source(&[("a.mov", 11), ("b.mov", 10)]), Some(&index));

        let by_path: BTreeMap<_, _> = result
            .entries
            .iter()
            .map(|entry| (entry.rel_path.as_str(), entry.class))
            .collect();
        assert_eq!(by_path["a.mov"], PlanClass::Changed);
        // No recorded size means no evidence of a difference, never a silent
        // assumption that the file is unchanged-by-size.
        assert_eq!(by_path["b.mov"], PlanClass::AlreadyArchived);
    }

    #[test]
    fn a_newer_generation_overrides_what_an_older_one_recorded() {
        let index = ArchiveIndex::from_generations(&[
            generation(1, &[("a.mov", Some(10))]),
            generation(2, &[("a.mov", Some(42))]),
        ]);
        let result = plan(&source(&[("a.mov", 42)]), Some(&index));

        assert_eq!(result.summary.already_archived_files, 1);
        assert_eq!(result.latest_generation, Some(2));
        assert_eq!(result.entries[0].generation, Some(2));
    }

    #[test]
    fn a_file_only_the_archive_has_is_reported_but_never_planned_for_deletion() {
        let index = ArchiveIndex::from_generations(&[generation(
            1,
            &[("a.mov", Some(10)), ("gone.mov", Some(7))],
        )]);
        let result = plan(&source(&[("a.mov", 10)]), Some(&index));

        assert_eq!(result.summary.missing_from_source_files, 1);
        let entry = result
            .entries
            .iter()
            .find(|entry| entry.rel_path == "gone.mov")
            .expect("the archived-only file is listed");
        assert_eq!(entry.class, PlanClass::MissingFromSource);
        assert_eq!(entry.source_size, None);
        assert_eq!(result.summary.expected_copy_bytes(), 0);
    }

    #[test]
    fn a_destination_without_a_chain_has_no_evidence_and_plans_a_full_copy() {
        let result = plan_destination(
            "/dest".to_string(),
            &source(&[("a.mov", 10)]),
            None,
            Some("No ascmhl_chain.xml".to_string()),
            None,
        );

        assert!(!result.archive_present);
        assert_eq!(result.summary.new_files, 1);
        assert_eq!(result.summary.already_archived_files, 0);
        assert_eq!(result.generations, 0);
    }

    #[test]
    fn separator_and_prefix_differences_still_match_the_same_file() {
        let index = ArchiveIndex::from_generations(&[generation(
            1,
            &[("./DCIM\\100MEDIA/A001.mov", Some(10))],
        )]);
        let result = plan(&source(&[("DCIM/100MEDIA/A001.mov", 10)]), Some(&index));

        assert_eq!(result.summary.already_archived_files, 1);
        assert_eq!(result.summary.new_files, 0);
    }

    #[test]
    fn absolute_and_parent_manifest_paths_are_not_treated_as_source_relative() {
        let index = ArchiveIndex::from_generations(&[generation(
            1,
            &[("/clip.mov", Some(10)), ("../escape.mov", Some(20))],
        )]);
        let result = plan(
            &source(&[("clip.mov", 10), ("escape.mov", 20)]),
            Some(&index),
        );

        assert_eq!(result.summary.new_files, 2);
        assert_eq!(result.summary.already_archived_files, 0);
        assert_eq!(result.summary.missing_from_source_files, 0);
    }

    #[test]
    fn a_plan_never_authorizes_a_skip() {
        let files = source(&[("a.mov", 10)]);
        let built = build_plan("/src".to_string(), &files, vec![plan(&files, None)]);
        let json = serde_json::to_value(&built).unwrap();

        assert_eq!(json["authorizesSkip"], serde_json::Value::Bool(false));
        assert_eq!(json["schemaVersion"], INCREMENTAL_PLAN_SCHEMA_VERSION);
        assert_eq!(built.total_source_bytes, 10);
    }

    #[test]
    fn a_long_plan_keeps_exact_totals_and_samples_the_listing() {
        let files: Vec<SourceEntry> = (0..PLAN_ENTRY_SAMPLE_LIMIT + 25)
            .map(|index| SourceEntry {
                rel_path: format!("clip{index:05}.mov"),
                size: 1,
            })
            .collect();
        let result = plan(&files, None);

        assert_eq!(result.summary.new_files, PLAN_ENTRY_SAMPLE_LIMIT + 25);
        assert_eq!(result.entries.len(), PLAN_ENTRY_SAMPLE_LIMIT);
        assert!(result.entries_truncated);
    }
}

//! Support bundle — one portable file describing a single offload job.
//!
//! A bundle is a self-contained JSON document so it can be inspected, diffed and
//! archived without the desktop UI. The destination evidence remains canonical;
//! the support bundle carries a structurally equivalent redacted copy so it can
//! be shared without disclosing operator contacts or filesystem locations.
//!
//! Boundaries:
//! - it never contains source media, only paths, sizes and hashes that the
//!   evidence report already publishes;
//! - the free-form diagnostics (log tail, log location) are redacted, because
//!   unlike evidence they are not part of the archive contract and may quote
//!   unrelated parts of the operator's machine;
//! - canonical evidence is never rewritten on disk. Only the support copy is
//!   redacted, and the bundle explicitly says it is not canonical evidence.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::checkpoint::{JobEventRecord, JobProgress};
use super::orchestrator::OffloadSummary;

/// Bumped whenever the bundle layout changes in a way a reader must notice.
pub const SUPPORT_BUNDLE_SCHEMA_VERSION: u32 = 3;

/// Marker so a stray JSON file is recognizable as a ProofCat support bundle.
pub const SUPPORT_BUNDLE_KIND: &str = "proofcat.support-bundle";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    pub app_name: String,
    pub app_version: String,
    pub commit: String,
    pub os: String,
    pub arch: String,
}

/// Version of a native helper binary, as reported by the binary itself.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolVersion {
    pub name: String,
    /// Absent when the tool could not be started at all.
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobInfo {
    pub id: String,
    pub status: String,
    pub progress: Option<JobProgress>,
}

/// Everything in here is redacted. See the module docs for why evidence is not.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostics {
    pub log_path: Option<String>,
    pub log_tail: String,
    /// Human-readable list of the redactions applied, so a support engineer
    /// knows a `<user>` placeholder is ours and not corrupted data.
    pub redactions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportBundle {
    pub kind: String,
    pub bundle_schema_version: u32,
    pub generated_at: String,
    pub host: HostInfo,
    pub tools: Vec<ToolVersion>,
    pub job: JobInfo,
    /// Redacted support copy of the evidence. Absent while a job has not finished.
    pub evidence: Option<serde_json::Value>,
    /// Redacted operator notes remain available for an unfinished/failed job,
    /// whose evidence summary does not exist yet.
    #[serde(default)]
    pub notes: Option<serde_json::Value>,
    pub events: Vec<JobEventRecord>,
    pub diagnostics: Diagnostics,
    /// States that this bundle carries no media, so an operator can hand it to
    /// support without re-reading the whole file first.
    pub contains_source_media: bool,
    /// Canonical evidence remains only in the job/destination evidence files.
    pub contains_canonical_evidence: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SupportBundleWire {
    kind: String,
    bundle_schema_version: u32,
    generated_at: String,
    host: HostInfo,
    tools: Vec<ToolVersion>,
    job: JobInfo,
    evidence: Option<serde_json::Value>,
    #[serde(default)]
    notes: Option<serde_json::Value>,
    events: Vec<JobEventRecord>,
    diagnostics: Diagnostics,
    contains_source_media: bool,
    contains_canonical_evidence: Option<bool>,
}

impl<'de> Deserialize<'de> for SupportBundle {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = SupportBundleWire::deserialize(deserializer)?;
        if wire.bundle_schema_version > SUPPORT_BUNDLE_SCHEMA_VERSION {
            return Err(serde::de::Error::custom(format!(
                "unsupported support bundle schema version {}",
                wire.bundle_schema_version
            )));
        }
        let contains_canonical_evidence = if wire.bundle_schema_version <= 1 {
            true
        } else {
            wire.contains_canonical_evidence.unwrap_or(true)
        };
        Ok(Self {
            kind: wire.kind,
            bundle_schema_version: SUPPORT_BUNDLE_SCHEMA_VERSION,
            generated_at: wire.generated_at,
            host: wire.host,
            tools: wire.tools,
            job: wire.job,
            evidence: wire.evidence,
            notes: wire.notes,
            events: wire.events,
            diagnostics: wire.diagnostics,
            contains_source_media: wire.contains_source_media,
            contains_canonical_evidence,
        })
    }
}

/// Caller-supplied inputs. Collecting them needs the Tauri app handle and the
/// checkpoint database, so gathering stays outside this module and only the
/// bundle shape and the redaction rules live here.
pub struct SupportBundleInput {
    pub app_name: String,
    pub app_version: String,
    pub commit: String,
    pub tools: Vec<ToolVersion>,
    pub job_id: String,
    pub job_status: String,
    pub progress: Option<JobProgress>,
    pub summary: Option<OffloadSummary>,
    pub notes: Option<crate::offload::orchestrator::JobNotes>,
    pub events: Vec<JobEventRecord>,
    pub log_path: Option<String>,
    pub log_tail: String,
}

const MAX_SUPPORT_EVENTS: usize = 2_000;
const MAX_SUPPORT_STRING_BYTES: usize = 256;
const MAX_TOOL_VERSION_BYTES: usize = 80;

fn clamp_string(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn sanitize_tool_version(tool: ToolVersion) -> ToolVersion {
    let allowed_name = matches!(
        tool.name.as_str(),
        "mediainfo" | "exiftool" | "ffprobe" | "ffmpeg"
    );
    let name = if allowed_name {
        tool.name
    } else {
        "<redacted>".to_string()
    };
    let version = tool.version.map(|v| {
        let first_line = v.lines().next().unwrap_or("").trim();
        clamp_string(&redact_diagnostics(first_line), MAX_TOOL_VERSION_BYTES)
    });
    ToolVersion { name, version }
}

fn is_safe_event_type(event_type: &str) -> bool {
    matches!(
        event_type,
        "jobStarted"
            | "jobResumed"
            | "jobEvidence"
            | "jobCompleted"
            | "jobFailed"
            | "jobCancelled"
            | "jobPaused"
            | "verdict"
            | "legacy"
    )
}

fn sanitize_timestamp(ts: &str) -> String {
    let trimmed = ts.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 40
        && trimmed.bytes().all(|b| {
            b.is_ascii_digit() || matches!(b, b'-' | b':' | b'T' | b'Z' | b' ' | b'.' | b'+')
        });
    if valid {
        trimmed.to_string()
    } else {
        "<redacted>".to_string()
    }
}

impl SupportBundle {
    pub fn build(input: SupportBundleInput) -> Self {
        let redacted_job_id = opaque_job_id(&input.job_id);
        let progress = input.progress.map(|mut progress| {
            progress.job_id = redacted_job_id.clone();
            progress
        });
        let job_status = if is_safe_status(&input.job_status) {
            input.job_status
        } else {
            "<redacted>".to_string()
        };
        Self {
            kind: SUPPORT_BUNDLE_KIND.to_string(),
            bundle_schema_version: SUPPORT_BUNDLE_SCHEMA_VERSION,
            generated_at: chrono::Utc::now().to_rfc3339(),
            host: HostInfo {
                app_name: clamp_string(&redact_diagnostics(&input.app_name), 64),
                app_version: clamp_string(&redact_diagnostics(&input.app_version), 64),
                commit: clamp_string(&redact_diagnostics(&input.commit), 64),
                os: std::env::consts::OS.to_string(),
                arch: std::env::consts::ARCH.to_string(),
            },
            tools: input
                .tools
                .into_iter()
                .take(16)
                .map(sanitize_tool_version)
                .collect(),
            job: JobInfo {
                id: redacted_job_id,
                status: job_status,
                progress,
            },
            evidence: input.summary.map(|summary| {
                let mut value = serde_json::to_value(summary)
                    .expect("OffloadSummary serialization is infallible");
                redact_support_value(&mut value, None, false);
                value
            }),
            notes: input.notes.map(|notes| {
                let mut value = serde_json::to_value(notes)
                    .expect("JobNotes serialization is infallible");
                redact_support_value(&mut value, None, false);
                value
            }),
            events: input
                .events
                .into_iter()
                .take(MAX_SUPPORT_EVENTS)
                .map(|mut event| {
                    event.created_at = sanitize_timestamp(&event.created_at);
                    if !is_safe_event_type(&event.event_type) {
                        event.event_type = "<redacted>".to_string();
                    }
                    redact_event_payload(&mut event.payload);
                    event
                })
                .collect(),
            diagnostics: Diagnostics {
                log_path: input.log_path.map(|_| "<redacted>".to_string()),
                log_tail: if input.log_tail.is_empty() {
                    String::new()
                } else {
                    "<redacted>".to_string()
                },
                redactions: vec![
                    "diagnostic log path and contents replaced with <redacted>".to_string(),
                    "unstructured legacy event payloads replaced with <redacted>".to_string(),
                    "paths, contacts, notes, fingerprints and free-form errors replaced with <redacted> in support evidence/events".to_string(),
                ],
            },
            contains_source_media: false,
            contains_canonical_evidence: false,
        }
    }

    pub fn render(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn file_name(&self) -> String {
        format!("proofcat-support-{}.json", self.job.id.replace(':', "-"))
    }
}

fn opaque_job_id(job_id: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;

    let digest = Sha256::digest(job_id.as_bytes());
    let mut id = String::from("job-");
    for byte in &digest[..8] {
        write!(&mut id, "{byte:02x}").expect("writing to String is infallible");
    }
    id
}

fn sensitive_support_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "path",
        "file",
        "source",
        "destination",
        "contact",
        "fingerprint",
        "mount",
        "project",
        "shootday",
        "operator",
        "note",
        "reel",
        "error",
        "warning",
        "detail",
        "message",
        "model",
        "jobid",
    ]
    .iter()
    .any(|needle| key.contains(needle))
        || matches!(key.as_str(), "name" | "role")
}

fn safe_support_string_key(key: &str) -> bool {
    matches!(
        key,
        "algorithm"
            | "appName"
            | "appVersion"
            | "commit"
            | "deviceType"
            | "evidenceAlgorithms"
            | "finishedAt"
            | "hexDigest"
            | "mhlAlgorithm"
            | "profile"
            | "side"
            | "startedAt"
            | "status"
            | "verdict"
    )
}

/// Event payloads are checkpoint data rather than a stable public schema. Keep
/// only explicitly useful machine scalars; redact unknown fields fail-closed so
/// future producers cannot accidentally export production metadata.
fn redact_event_payload(value: &mut serde_json::Value) {
    let serde_json::Value::Object(fields) = value else {
        if !value.is_null() {
            *value = serde_json::Value::String("<redacted>".to_string());
        }
        return;
    };

    let original = std::mem::take(fields);
    let mut had_unknown_field = false;
    for (key, value) in original {
        let known_key = matches!(
            key.as_str(),
            "status"
                | "verdict"
                | "cancelled"
                | "completed"
                | "resumed"
                | "success"
                | "bytes"
                | "copiedBytes"
                | "copiedFiles"
                | "errors"
                | "failed"
                | "files"
                | "missing"
                | "passed"
                | "totalBytes"
                | "totalFiles"
                | "verifiedFiles"
        );
        let keep = match key.as_str() {
            "status" => value.as_str().is_some_and(is_safe_status),
            "verdict" => value.as_str().is_some_and(is_safe_verdict),
            "cancelled" | "completed" | "resumed" | "success" => value.is_boolean(),
            "bytes" | "copiedBytes" | "copiedFiles" | "errors" | "failed" | "files" | "missing"
            | "passed" | "totalBytes" | "totalFiles" | "verifiedFiles" => value.is_number(),
            _ => false,
        };
        if keep {
            fields.insert(key, value);
        } else if known_key {
            fields.insert(key, serde_json::Value::String("<redacted>".to_string()));
        } else {
            had_unknown_field = true;
        }
    }
    if had_unknown_field {
        fields.insert(
            "<redacted>".to_string(),
            serde_json::Value::String("<redacted>".to_string()),
        );
    }
}

fn is_safe_status(text: &str) -> bool {
    matches!(
        text,
        "pending"
            | "running"
            | "paused"
            | "completed"
            | "failed"
            | "terminated"
            | "PENDING"
            | "RUNNING"
            | "PAUSED"
            | "COMPLETED"
            | "FAILED"
            | "TERMINATED"
    )
}

fn is_safe_verdict(text: &str) -> bool {
    matches!(
        text,
        "COPY_COMPLETE" | "ARCHIVE_VERIFIED" | "SAFE_TO_FORMAT" | "FAILED"
    )
}

/// Redact only the shareable copy. Numeric counters, booleans, hashes, verdicts
/// and timestamps stay useful to support while fields that can identify a person
/// or production are replaced recursively, including future nested event shapes.
fn redact_support_value(value: &mut serde_json::Value, key: Option<&str>, inherited: bool) {
    let sensitive = inherited || key.is_some_and(sensitive_support_key);
    match value {
        serde_json::Value::String(text) => {
            if sensitive || !key.is_some_and(safe_support_string_key) {
                *text = "<redacted>".to_string();
            } else {
                *text = clamp_string(&redact_diagnostics(text), MAX_SUPPORT_STRING_BYTES);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                redact_support_value(value, key, sensitive);
            }
        }
        serde_json::Value::Object(fields) => {
            for (field, value) in fields {
                redact_support_value(value, Some(field), sensitive);
            }
        }
        _ => {}
    }
}

/// Strip the two things a diagnostics log routinely leaks: who the operator is,
/// and any credential pasted into a URL.
pub fn redact_diagnostics(text: &str) -> String {
    redact_home_paths(&redact_url_credentials(text))
}

/// Everything after `://` up to the first `@` is a userinfo component, so it is
/// a credential by definition — this also covers a Sentry/GlitchTip DSN key.
fn redact_url_credentials(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find("://") {
        let authority_start = cursor + offset + 3;
        output.push_str(&text[cursor..authority_start]);
        let authority_end = text[authority_start..]
            .find(|ch: char| ch == '/' || ch == '"' || ch == '\'' || ch.is_whitespace())
            .map(|index| authority_start + index)
            .unwrap_or(text.len());
        let authority = &text[authority_start..authority_end];
        match authority.rfind('@') {
            Some(at) => {
                output.push_str("<redacted>@");
                output.push_str(&authority[at + 1..]);
            }
            None => output.push_str(authority),
        }
        cursor = authority_end;
    }
    output.push_str(&text[cursor..]);
    output
}

/// Replace the user name component of a home path. The path itself is kept, so
/// a support engineer can still tell an external volume from a home folder.
fn redact_home_paths(text: &str) -> String {
    // ASCII lowercase keeps byte offsets aligned with the original text.
    let lowered = text.to_ascii_lowercase();
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    while cursor < text.len() {
        let Some((marker_start, marker_len)) = ["/users/", "/home/", "\\users\\"]
            .iter()
            .filter_map(|marker| {
                lowered[cursor..]
                    .find(marker)
                    .map(|index| (cursor + index, marker.len()))
            })
            .min_by_key(|(start, _)| *start)
        else {
            break;
        };
        let name_start = marker_start + marker_len;
        let name_end = text[name_start..]
            .find(|ch: char| {
                ch == '/' || ch == '\\' || ch == '"' || ch == '\'' || ch.is_whitespace()
            })
            .map(|index| name_start + index)
            .unwrap_or(text.len());
        output.push_str(&text[cursor..name_start]);
        // `/Users/Shared` is not a person and is worth keeping readable.
        let name = &text[name_start..name_end];
        if name.is_empty() || name.eq_ignore_ascii_case("shared") {
            output.push_str(name);
        } else {
            output.push_str("<user>");
        }
        cursor = name_end;
    }
    output.push_str(&text[cursor..]);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> SupportBundleInput {
        SupportBundleInput {
            app_name: "ProofCat".into(),
            app_version: "0.3.0".into(),
            commit: "test".into(),
            tools: vec![ToolVersion {
                name: "mediainfo".into(),
                version: Some("v24.01".into()),
            }],
            job_id: "job-1".into(),
            job_status: "completed".into(),
            progress: None,
            summary: None,
            notes: Some(crate::offload::orchestrator::JobNotes {
                project: "Unfinished project".into(),
                shoot_day: "Day 7".into(),
                reel: "A001".into(),
                operator: "Alice".into(),
                note: "Call sheet changed".into(),
            }),
            events: vec![JobEventRecord {
                created_at: "2026-08-12 10:00:00".into(),
                event_type: "verdict".into(),
                payload: serde_json::json!({ "verdict": "SAFE_TO_FORMAT" }),
            }],
            log_path: Some("/Users/alice/Library/Logs/ProofCat".into()),
            log_tail: "copy /Volumes/Secret_Project/A001.mov failed".into(),
        }
    }

    #[test]
    fn redacts_home_directory_user_names() {
        assert_eq!(
            redact_diagnostics("copy /Users/alice/A.mov -> /Volumes/CARD/A.mov"),
            "copy /Users/<user>/A.mov -> /Volumes/CARD/A.mov"
        );
        assert_eq!(
            redact_diagnostics("C:\\Users\\Alice\\AppData"),
            "C:\\Users\\<user>\\AppData"
        );
        assert_eq!(redact_diagnostics("/home/dit/log"), "/home/<user>/log");
        // A shared folder names no one, and a bare marker has nothing to redact.
        assert_eq!(redact_diagnostics("/Users/Shared/x"), "/Users/Shared/x");
        assert_eq!(redact_diagnostics("/Users/"), "/Users/");
    }

    #[test]
    fn redacts_credentials_but_keeps_the_host() {
        assert_eq!(
            redact_diagnostics("dsn=https://abc123@crash.example.test/7 ok"),
            "dsn=https://<redacted>@crash.example.test/7 ok"
        );
        assert_eq!(
            redact_diagnostics("GET https://example.test/a"),
            "GET https://example.test/a"
        );
    }

    #[test]
    fn bundle_is_self_describing_and_carries_events() {
        let bundle = SupportBundle::build(input());
        let json = bundle.render().unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["kind"], SUPPORT_BUNDLE_KIND);
        assert_eq!(parsed["bundleSchemaVersion"], 3);
        assert_eq!(parsed["containsSourceMedia"], false);
        assert_eq!(parsed["events"][0]["eventType"], "verdict");
        assert_eq!(parsed["tools"][0]["name"], "mediainfo");
        // An unfinished job still produces a usable bundle.
        assert!(parsed["evidence"].is_null());
        for field in ["project", "shootDay", "reel", "operator", "note"] {
            assert_eq!(parsed["notes"][field], "<redacted>", "{field}");
        }
        assert_eq!(bundle.job.id, opaque_job_id("job-1"));
        assert_eq!(
            bundle.file_name(),
            format!("proofcat-support-{}.json", opaque_job_id("job-1"))
        );
    }

    #[test]
    fn schema_two_bundle_without_notes_still_deserializes() {
        let mut value = serde_json::to_value(SupportBundle::build(input())).unwrap();
        value["bundleSchemaVersion"] = 2.into();
        value.as_object_mut().unwrap().remove("notes");

        let bundle: SupportBundle = serde_json::from_value(value).unwrap();
        assert!(bundle.notes.is_none());
    }

    #[test]
    fn schema_one_bundle_without_new_privacy_fields_still_deserializes() {
        let mut value = serde_json::to_value(SupportBundle::build(input())).unwrap();
        value["bundleSchemaVersion"] = 1.into();
        let object = value.as_object_mut().unwrap();
        object.remove("notes");
        object.remove("containsCanonicalEvidence");

        let bundle: SupportBundle = serde_json::from_value(value).unwrap();
        assert!(bundle.notes.is_none());
        assert!(bundle.contains_canonical_evidence);
    }

    #[test]
    fn schema_one_cannot_claim_legacy_canonical_evidence_is_absent() {
        let mut value = serde_json::to_value(SupportBundle::build(input())).unwrap();
        value["bundleSchemaVersion"] = 1.into();
        value["containsCanonicalEvidence"] = false.into();

        let bundle: SupportBundle = serde_json::from_value(value).unwrap();
        assert!(bundle.contains_canonical_evidence);
    }

    #[test]
    fn legacy_bundle_roundtrip_is_migrated_to_the_current_schema() {
        let mut value = serde_json::to_value(SupportBundle::build(input())).unwrap();
        value["bundleSchemaVersion"] = 1.into();
        let object = value.as_object_mut().unwrap();
        object.remove("notes");
        object.remove("containsCanonicalEvidence");

        let bundle: SupportBundle = serde_json::from_value(value).unwrap();
        let rendered: serde_json::Value = serde_json::from_str(&bundle.render().unwrap()).unwrap();

        assert_eq!(
            rendered["bundleSchemaVersion"],
            SUPPORT_BUNDLE_SCHEMA_VERSION
        );
        assert_eq!(rendered["containsCanonicalEvidence"], true);
        assert!(rendered.get("notes").is_some());
    }

    #[test]
    fn current_schema_without_privacy_marker_is_fail_closed() {
        let mut value = serde_json::to_value(SupportBundle::build(input())).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("containsCanonicalEvidence");

        let bundle: SupportBundle = serde_json::from_value(value).unwrap();
        assert!(bundle.contains_canonical_evidence);
    }

    #[test]
    fn future_support_schema_is_rejected_instead_of_silently_downgraded() {
        let mut value = serde_json::to_value(SupportBundle::build(input())).unwrap();
        value["bundleSchemaVersion"] = (SUPPORT_BUNDLE_SCHEMA_VERSION + 1).into();
        value["futurePrivacyContract"] = "unknown".into();

        let error = serde_json::from_value::<SupportBundle>(value).unwrap_err();
        assert!(error
            .to_string()
            .contains("unsupported support bundle schema version"));
    }

    #[test]
    fn unknown_structured_event_fields_are_redacted_fail_closed() {
        let mut input = input();
        input.events[0].payload = serde_json::json!({
            "status": "FAILED",
            "verdict": "SECRET_PROJECT",
            "unknownProductionMetadata": "Project Apollo / Alice / A001.mov",
            "nested": { "arbitrary": "Call sheet for Secret Location" }
        });

        let bundle = SupportBundle::build(input);
        assert_eq!(bundle.events[0].payload["status"], "FAILED");
        assert_eq!(bundle.events[0].payload["verdict"], "<redacted>");
        assert_eq!(bundle.events[0].payload["<redacted>"], "<redacted>");
        assert!(bundle.events[0]
            .payload
            .get("unknownProductionMetadata")
            .is_none());
        assert!(bundle.events[0].payload.get("nested").is_none());
        let rendered = bundle.render().unwrap();
        assert!(!rendered.contains("Project Apollo"));
        assert!(!rendered.contains("Secret Location"));
    }

    #[test]
    fn unknown_event_keys_cannot_leak_production_metadata() {
        let mut input = input();
        input.events[0].payload = serde_json::json!({
            "/Volumes/Secret_Project/A001.mov": "failed"
        });

        let bundle = SupportBundle::build(input);
        assert_eq!(
            bundle.events[0].payload,
            serde_json::json!({ "<redacted>": "<redacted>" })
        );
        assert!(!bundle.render().unwrap().contains("Secret_Project"));
    }

    #[test]
    fn every_production_verdict_remains_useful_to_support() {
        for verdict in [
            "COPY_COMPLETE",
            "ARCHIVE_VERIFIED",
            "SAFE_TO_FORMAT",
            "FAILED",
        ] {
            let mut input = input();
            input.events[0].payload = serde_json::json!({ "verdict": verdict });

            let bundle = SupportBundle::build(input);
            assert_eq!(bundle.events[0].payload["verdict"], verdict);
        }
    }

    #[test]
    fn unknown_evidence_string_fields_are_redacted_fail_closed() {
        let mut value = serde_json::json!({
            "scene": "Project Apollo / Alice / A001.mov",
            "verdict": "SAFE_TO_FORMAT",
            "hashes": [{ "algorithm": "SHA-1", "hexDigest": "deadbeef" }]
        });

        redact_support_value(&mut value, None, false);

        assert_eq!(value["scene"], "<redacted>");
        assert_eq!(value["verdict"], "SAFE_TO_FORMAT");
        assert_eq!(value["hashes"][0]["algorithm"], "SHA-1");
        assert_eq!(value["hashes"][0]["hexDigest"], "deadbeef");
    }

    #[test]
    fn arbitrary_diagnostics_and_legacy_string_events_are_not_shared() {
        let mut input = input();
        input.events.push(JobEventRecord {
            created_at: "2026-08-12 10:00:01".into(),
            event_type: "legacy".into(),
            payload: serde_json::Value::String(
                "source /Volumes/Secret_Project/A001.mov by Alice".into(),
            ),
        });

        let bundle = SupportBundle::build(input);
        assert_eq!(bundle.diagnostics.log_path.as_deref(), Some("<redacted>"));
        assert_eq!(bundle.diagnostics.log_tail, "<redacted>");
        assert_eq!(bundle.events[1].payload, "<redacted>");
    }

    #[test]
    fn evidence_and_events_are_redacted_without_mutating_canonical_evidence() {
        let mut summary = crate::offload::report::tests::sample();
        summary.report_contacts = vec![crate::offload::orchestrator::DitContact {
            name: "Alice Example".into(),
            role: "DIT".into(),
            contact: "alice@example.test".into(),
        }];
        summary.notes.operator = "Alice Example".into();
        let evidence_json = serde_json::to_value(&summary).unwrap();
        let mut input = input();
        input.summary = Some(summary);
        input.log_tail = "wrote /Users/alice/A.mov".into();
        input.events[0].payload = serde_json::json!({
            "sourcePath": "/Users/alice/Secret Project",
            "status": "FAILED"
        });

        let bundle = SupportBundle::build(input);
        assert_eq!(bundle.diagnostics.log_tail, "<redacted>");
        assert_eq!(bundle.diagnostics.log_path.as_deref(), Some("<redacted>"));
        let parsed: serde_json::Value = serde_json::from_str(&bundle.render().unwrap()).unwrap();
        assert_ne!(parsed["evidence"], evidence_json);
        assert_eq!(parsed["containsCanonicalEvidence"], false);
        assert_eq!(
            parsed["evidence"]["reportContacts"][0]["contact"],
            "<redacted>"
        );
        assert_eq!(parsed["evidence"]["notes"]["operator"], "<redacted>");
        assert_eq!(parsed["events"][0]["payload"]["<redacted>"], "<redacted>");
        assert!(parsed["events"][0]["payload"].get("sourcePath").is_none());
        assert_eq!(parsed["events"][0]["payload"]["status"], "FAILED");
        let rendered = bundle.render().unwrap();
        assert!(!rendered.contains("alice@example.test"));
        assert!(!rendered.contains("Secret Project"));
        assert!(!rendered.contains("job-1"));
    }
}

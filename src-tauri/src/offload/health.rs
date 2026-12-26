//! Source Health & Readiness — a non-destructive readiness report for one source.
//!
//! Boundaries (roadmap, v0.4):
//! - every probe here is a read of OS metadata. Nothing writes to the source and
//!   nothing performs a capacity or authenticity test;
//! - health is a warning surface, never an authorization. This module cannot
//!   produce `SAFE_TO_FORMAT` and cannot block a copy: the strongest thing it
//!   can say is `AT_RISK`, which the UI renders as a warning next to the source;
//! - SMART is best-effort. USB card readers and most CFexpress/SD bridges do not
//!   pass it through, so `UNAVAILABLE` is neutral — it is reported as a fact and
//!   never becomes a warning;
//! - the actual evidence that this source was readable stays what it always was:
//!   the recursive source scan and the ArchiveMax pre-read of a real job. The
//!   card surfaces the last such job rather than re-deriving a claim from it.

use serde::{Deserialize, Serialize};

use super::checkpoint::JobListEntry;
use super::volume::{DeviceType, VolumeIdentity};

/// Bumped whenever the report layout changes in a way a reader must notice.
pub const SOURCE_HEALTH_SCHEMA_VERSION: u32 = 1;

/// Media health as reported by the platform. `source` on [`SmartReport`] names
/// the mechanism, because "verified" means different things to `diskutil` and to
/// the Windows storage stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SmartStatus {
    Verified,
    Warning,
    Failing,
    /// The device answered that it has no SMART support.
    NotSupported,
    /// Nothing could be asked at all — no probe on this platform, the tool is
    /// missing, or the reader does not pass the device through.
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartReport {
    pub status: SmartStatus,
    /// Which mechanism answered, e.g. `diskutil SMART Status`. Absent when the
    /// status is `UNAVAILABLE` because nothing was asked.
    pub source: Option<String>,
    pub model: Option<String>,
}

impl SmartReport {
    pub fn unavailable() -> Self {
        Self {
            status: SmartStatus::Unavailable,
            source: None,
            model: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FindingLevel {
    Info,
    Warning,
    Critical,
}

/// A finding carries a stable `code` rather than a sentence: the UI translates
/// it, and an evidence reader can match on it across versions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthFinding {
    pub level: FindingLevel,
    pub code: String,
    /// Free-form value the code refers to (a filesystem name, a verdict), when
    /// the code alone is not specific enough.
    pub detail: Option<String>,
}

impl HealthFinding {
    fn new(level: FindingLevel, code: &str, detail: Option<String>) -> Self {
        Self {
            level,
            code: code.to_string(),
            detail,
        }
    }
}

/// Advisory only. There is deliberately no "blocked" level: a readiness report
/// is not allowed to stop an offload, only to warn before one starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Readiness {
    Ready,
    Attention,
    AtRisk,
}

/// Raw platform answers, before any judgement is applied to them.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceProbe {
    pub filesystem: Option<String>,
    pub mount_point: Option<String>,
    /// True when the OS reports the media or the mount as read-only. For a
    /// camera card that is a good sign, not a problem.
    pub read_only: Option<bool>,
    pub smart: SmartReport,
}

impl Default for SourceProbe {
    fn default() -> Self {
        Self {
            filesystem: None,
            mount_point: None,
            read_only: None,
            smart: SmartReport::unavailable(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceHealth {
    pub schema_version: u32,
    pub checked_at: String,
    pub path: String,
    pub volume: VolumeIdentity,
    pub filesystem: Option<String>,
    pub mount_point: Option<String>,
    pub read_only: Option<bool>,
    pub smart: SmartReport,
    /// The newest checkpointed job for this source, as the readability evidence
    /// this report refuses to invent on its own. Absent when there is none.
    pub last_offload: Option<JobListEntry>,
    pub findings: Vec<HealthFinding>,
    pub readiness: Readiness,
    /// Always false. Stated in the document so a reader never has to infer that
    /// a green health card is unrelated to the `SAFE_TO_FORMAT` gate.
    pub authorizes_format: bool,
}

pub struct SourceHealthInput {
    pub path: String,
    pub volume: VolumeIdentity,
    pub probe: SourceProbe,
    pub last_offload: Option<JobListEntry>,
}

/// Turn raw probe answers into findings and one advisory readiness level.
pub fn evaluate(input: SourceHealthInput) -> SourceHealth {
    let mut findings = Vec::new();

    match input.probe.smart.status {
        SmartStatus::Failing => findings.push(HealthFinding::new(
            FindingLevel::Critical,
            "smartFailing",
            input.probe.smart.source.clone(),
        )),
        SmartStatus::Warning => findings.push(HealthFinding::new(
            FindingLevel::Warning,
            "smartWarning",
            input.probe.smart.source.clone(),
        )),
        // Verified, NotSupported and Unavailable are all reported in the SMART
        // row itself. None of them is a finding: a card reader that hides SMART
        // must not look worse than a drive that exposes it.
        _ => {}
    }

    if input.probe.read_only == Some(true) {
        findings.push(HealthFinding::new(
            FindingLevel::Info,
            "sourceReadOnly",
            None,
        ));
    }

    if input.volume.device_type == DeviceType::Network {
        findings.push(HealthFinding::new(
            FindingLevel::Warning,
            "networkSource",
            None,
        ));
    } else if !input.volume.is_physical {
        findings.push(HealthFinding::new(
            FindingLevel::Info,
            "sourceNotPhysical",
            None,
        ));
    }

    if let Some(last) = &input.last_offload {
        let failed = matches!(last.status.as_str(), "failed" | "terminated")
            || last.verdict.as_deref() == Some("FAILED")
            || last.failed > 0;
        if failed {
            findings.push(HealthFinding::new(
                FindingLevel::Warning,
                "lastOffloadFailed",
                last.verdict.clone(),
            ));
        }
    }

    let readiness = if findings
        .iter()
        .any(|finding| finding.level == FindingLevel::Critical)
    {
        Readiness::AtRisk
    } else if findings
        .iter()
        .any(|finding| finding.level == FindingLevel::Warning)
    {
        Readiness::Attention
    } else {
        Readiness::Ready
    };

    SourceHealth {
        schema_version: SOURCE_HEALTH_SCHEMA_VERSION,
        checked_at: chrono::Utc::now().to_rfc3339(),
        path: input.path,
        volume: input.volume,
        filesystem: input.probe.filesystem,
        mount_point: input.probe.mount_point,
        read_only: input.probe.read_only,
        smart: input.probe.smart,
        last_offload: input.last_offload,
        findings,
        readiness,
        authorizes_format: false,
    }
}

/// Ask the platform what it knows about the volume behind `path`. Best-effort by
/// contract: any failure degrades to "unknown", never to an error.
pub fn probe_source(path: &std::path::Path) -> SourceProbe {
    #[cfg(target_os = "macos")]
    {
        let Some(info) = super::volume::macos_diskutil_info(path) else {
            return SourceProbe::default();
        };
        parse_macos_diskutil_health(&info)
    }
    #[cfg(windows)]
    {
        windows_probe(path)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        match std::fs::read_to_string("/proc/mounts") {
            Ok(mounts) => parse_proc_mounts(&mounts, path),
            Err(_) => SourceProbe::default(),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        SourceProbe::default()
    }
}

/// Read one `Field:  value` line out of a `diskutil info` block.
fn field(info: &str, name: &str) -> Option<String> {
    info.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim() == name).then(|| value.trim().to_string())
    })
}

/// `diskutil info` output → probe. Pure so the mapping is testable on any host.
pub fn parse_macos_diskutil_health(info: &str) -> SourceProbe {
    let smart_status = field(info, "SMART Status");
    let status = match smart_status.as_deref().map(str::trim) {
        None => SmartStatus::Unavailable,
        Some(value) if value.eq_ignore_ascii_case("Verified") => SmartStatus::Verified,
        Some(value) if value.eq_ignore_ascii_case("Not Supported") => SmartStatus::NotSupported,
        Some(value) if value.eq_ignore_ascii_case("Not Available") => SmartStatus::Unavailable,
        // diskutil prints "Failing" and also vendor-specific failure strings.
        // Anything that is not a known-good answer is treated as a failure, not
        // silently dropped.
        Some(_) => SmartStatus::Failing,
    };
    let smart = SmartReport {
        status,
        source: smart_status.map(|_| "diskutil SMART Status".to_string()),
        model: field(info, "Device / Media Name"),
    };

    // Either flag makes the source unwritable for us, which is what the operator
    // needs to know; the distinction between a locked card and a read-only mount
    // is not actionable here.
    let read_only = match (
        field(info, "Media Read-Only"),
        field(info, "Volume Read-Only"),
    ) {
        (None, None) => None,
        (media, volume) => Some(
            [media, volume]
                .into_iter()
                .flatten()
                .any(|value| value.to_ascii_lowercase().starts_with("yes")),
        ),
    };

    SourceProbe {
        filesystem: field(info, "File System Personality").or_else(|| field(info, "Type (Bundle)")),
        mount_point: field(info, "Mount Point"),
        read_only,
        smart,
    }
}

#[cfg(windows)]
fn windows_probe(path: &std::path::Path) -> SourceProbe {
    use std::time::Duration;

    // Get-Volume is the only supported way to ask this without opening the
    // device, and opening the device is exactly what a non-destructive probe of
    // someone's card must not do.
    let script = format!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-Volume -FilePath '{}' | Select-Object FileSystemType,DriveLetter,HealthStatus,OperationalStatus,FileSystemLabel | ConvertTo-Json -Compress",
        path.display().to_string().replace('\'', "''")
    );
    let output = super::command_runner::output_with_timeout(
        std::process::Command::new("powershell").args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ]),
        Duration::from_secs(5),
    );
    match output {
        Ok(output) if output.status.success() => {
            parse_windows_volume_json(&String::from_utf8_lossy(&output.stdout))
        }
        _ => SourceProbe::default(),
    }
}

/// `Get-Volume | ConvertTo-Json` → probe. Tolerant on purpose: PowerShell emits
/// an object for one volume and an array for several, and field availability
/// varies by Windows build.
#[cfg(any(windows, test))]
pub fn parse_windows_volume_json(json: &str) -> SourceProbe {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(json) else {
        return SourceProbe::default();
    };
    let volume = match &parsed {
        serde_json::Value::Array(items) => match items.first() {
            Some(first) => first.clone(),
            None => return SourceProbe::default(),
        },
        other => other.clone(),
    };
    let text = |key: &str| {
        volume
            .get(key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };

    let health_value = volume.get("HealthStatus");
    let health = text("HealthStatus").or_else(|| {
        health_value
            .and_then(|v| v.as_u64())
            .map(|code| match code {
                0 => "Healthy".to_string(),
                1 => "Warning".to_string(),
                2 => "Unhealthy".to_string(),
                5 => "Unknown".to_string(),
                other => format!("Code({other})"),
            })
    });
    let status = match health.as_deref() {
        None => SmartStatus::Unavailable,
        Some(value) if value.eq_ignore_ascii_case("Healthy") => SmartStatus::Verified,
        Some(value) if value.eq_ignore_ascii_case("Unhealthy") => SmartStatus::Failing,
        Some(value) if value.eq_ignore_ascii_case("Unknown") => SmartStatus::Unavailable,
        // "Warning" and anything unknown stay short of a failure claim.
        Some(_) => SmartStatus::Warning,
    };
    SourceProbe {
        filesystem: text("FileSystemType"),
        mount_point: text("DriveLetter").map(|letter| format!("{letter}:\\")),
        // Get-Volume does not report a read-only mount; leaving this unknown is
        // better than guessing from a writable-looking path.
        read_only: None,
        smart: SmartReport {
            status,
            source: health.map(|_| "Get-Volume HealthStatus".to_string()),
            model: None,
        },
    }
}

/// `/proc/mounts` → probe for the longest mount point covering `path`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub fn parse_proc_mounts(mounts: &str, path: &std::path::Path) -> SourceProbe {
    let target = path.to_string_lossy();
    let mut best: Option<(usize, String, String, bool)> = None;
    for line in mounts.lines() {
        let mut fields = line.split_whitespace();
        let (_device, mount_point, filesystem, options) = match (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next().unwrap_or_default(),
        ) {
            (Some(device), Some(mount_point), Some(filesystem), options) => {
                (device, mount_point, filesystem, options)
            }
            _ => continue,
        };
        let mount_point = unescape_proc_mount_field(mount_point);
        let covers = target == mount_point
            || target.starts_with(&format!("{}/", mount_point.trim_end_matches('/')))
            || mount_point == "/";
        if !covers {
            continue;
        }
        let read_only = options.split(',').any(|option| option == "ro");
        if best
            .as_ref()
            .is_none_or(|(length, _, _, _)| mount_point.len() > *length)
        {
            best = Some((
                mount_point.len(),
                mount_point,
                filesystem.to_string(),
                read_only,
            ));
        }
    }
    match best {
        Some((_, mount_point, filesystem, read_only)) => SourceProbe {
            filesystem: Some(filesystem),
            mount_point: Some(mount_point),
            read_only: Some(read_only),
            smart: SmartReport::unavailable(),
        },
        None => SourceProbe::default(),
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn unescape_proc_mount_field(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let octal = &value[index + 1..index + 4];
            if octal.bytes().all(|byte| (b'0'..=b'7').contains(&byte)) {
                output.push(u8::from_str_radix(octal, 8).unwrap_or(b'?'));
                index += 4;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISKUTIL_CARD: &str = "   Device Identifier:         disk6s1
   Device Node:               /dev/disk6s1
   Device / Media Name:       Sony SD Card Reader
   Mount Point:               /Volumes/A001
   File System Personality:   ExFAT
   Protocol:                  USB
   SMART Status:              Not Supported
   Media Read-Only:           Yes
   Volume Read-Only:          Yes (read-only mount flag set)
   Removable Media:           Removable
";

    fn volume(device_type: DeviceType, is_physical: bool) -> VolumeIdentity {
        VolumeIdentity {
            key: "mac-physical:disk6".into(),
            fingerprint: "mac-volume:abc".into(),
            path: "/Volumes/A001".into(),
            device_type,
            total_bytes: 128_000_000_000,
            available_bytes: 12_000_000_000,
            is_physical,
        }
    }

    fn input(probe: SourceProbe, last_offload: Option<JobListEntry>) -> SourceHealthInput {
        SourceHealthInput {
            path: "/Volumes/A001".into(),
            volume: volume(DeviceType::SD, true),
            probe,
            last_offload,
        }
    }

    fn finished_job(verdict: &str, failed: u64) -> JobListEntry {
        JobListEntry {
            id: "job-1".into(),
            name: "A001".into(),
            status: "completed".into(),
            source_path: "/Volumes/A001".into(),
            created_at: "2026-08-01T10:00:00Z".into(),
            updated_at: "2026-08-01T10:30:00Z".into(),
            verdict: Some(verdict.into()),
            project: String::new(),
            destinations: vec!["/Volumes/Archive".into()],
            total_files: 42,
            copied: 42 - failed,
            failed,
            bytes_copied: 1_000,
        }
    }

    #[test]
    fn a_locked_card_without_smart_is_ready() {
        let probe = parse_macos_diskutil_health(DISKUTIL_CARD);
        assert_eq!(probe.smart.status, SmartStatus::NotSupported);
        assert_eq!(probe.filesystem.as_deref(), Some("ExFAT"));
        assert_eq!(probe.mount_point.as_deref(), Some("/Volumes/A001"));
        assert_eq!(probe.read_only, Some(true));
        assert_eq!(probe.smart.model.as_deref(), Some("Sony SD Card Reader"));

        let health = evaluate(input(probe, None));
        // A reader that hides SMART is the normal case on set: it must not cost
        // the operator a warning.
        assert_eq!(health.readiness, Readiness::Ready);
        assert_eq!(health.findings.len(), 1);
        assert_eq!(health.findings[0].code, "sourceReadOnly");
        assert_eq!(health.findings[0].level, FindingLevel::Info);
        assert!(!health.authorizes_format);
    }

    #[test]
    fn a_failing_drive_is_at_risk_but_never_authorizes_anything() {
        let probe = parse_macos_diskutil_health(
            "   SMART Status:              Failing\n   File System Personality:   APFS\n",
        );
        assert_eq!(probe.smart.status, SmartStatus::Failing);
        let health = evaluate(input(probe, None));
        assert_eq!(health.readiness, Readiness::AtRisk);
        assert_eq!(health.findings[0].code, "smartFailing");
        assert!(!health.authorizes_format);
        // The health report has no verdict field at all — the ladder stays in
        // the orchestrator.
        let rendered = serde_json::to_value(&health).expect("health serializes");
        assert!(rendered.get("verdict").is_none());
        assert_eq!(rendered["authorizesFormat"], serde_json::json!(false));
    }

    #[test]
    fn a_green_smart_result_alone_is_only_ready() {
        let probe = parse_macos_diskutil_health("   SMART Status:              Verified\n");
        assert_eq!(probe.smart.status, SmartStatus::Verified);
        let health = evaluate(input(probe, None));
        assert_eq!(health.readiness, Readiness::Ready);
        assert!(health.findings.is_empty());
        assert!(!health.authorizes_format);
    }

    #[test]
    fn a_failed_previous_job_on_this_source_is_a_warning() {
        let health = evaluate(input(
            SourceProbe::default(),
            Some(finished_job("FAILED", 3)),
        ));
        assert_eq!(health.readiness, Readiness::Attention);
        assert_eq!(health.findings[0].code, "lastOffloadFailed");
        assert_eq!(health.last_offload.expect("kept").id, "job-1");
    }

    #[test]
    fn a_terminated_previous_job_without_a_summary_is_a_warning() {
        let mut job = finished_job("SAFE_TO_FORMAT", 0);
        job.status = "terminated".into();
        job.verdict = None;

        let health = evaluate(input(SourceProbe::default(), Some(job)));

        assert_eq!(health.readiness, Readiness::Attention);
        assert_eq!(health.findings[0].code, "lastOffloadFailed");
    }

    #[test]
    fn a_verified_previous_job_is_evidence_not_a_warning() {
        let health = evaluate(input(
            SourceProbe::default(),
            Some(finished_job("SAFE_TO_FORMAT", 0)),
        ));
        assert_eq!(health.readiness, Readiness::Ready);
        assert!(health.findings.is_empty());
    }

    #[test]
    fn a_disk_image_source_is_flagged_as_not_physical() {
        let mut request = input(SourceProbe::default(), None);
        request.volume = volume(DeviceType::Unknown, false);
        let health = evaluate(request);
        assert_eq!(health.readiness, Readiness::Ready);
        assert_eq!(health.findings[0].code, "sourceNotPhysical");
    }

    #[test]
    fn windows_volume_json_maps_health_and_filesystem() {
        let probe = parse_windows_volume_json(
            r#"{"FileSystemType":"exFAT","DriveLetter":"E","HealthStatus":"Healthy","OperationalStatus":"OK","FileSystemLabel":"A001"}"#,
        );
        assert_eq!(probe.filesystem.as_deref(), Some("exFAT"));
        assert_eq!(probe.mount_point.as_deref(), Some("E:\\"));
        assert_eq!(probe.smart.status, SmartStatus::Verified);
        assert_eq!(
            probe.smart.source.as_deref(),
            Some("Get-Volume HealthStatus")
        );

        let array = parse_windows_volume_json(r#"[{"HealthStatus":"Unhealthy"}]"#);
        assert_eq!(array.smart.status, SmartStatus::Failing);
        let unknown = parse_windows_volume_json(r#"{"HealthStatus":"Warning"}"#);
        assert_eq!(unknown.smart.status, SmartStatus::Warning);
        assert_eq!(
            parse_windows_volume_json("not json").smart.status,
            SmartStatus::Unavailable
        );
    }

    #[test]
    fn proc_mounts_picks_the_longest_matching_mount() {
        let mounts = "/dev/sda1 / ext4 rw,relatime 0 0\n\
                      /dev/sdb1 /media/card exfat ro,nosuid 0 0\n";
        let probe = parse_proc_mounts(mounts, std::path::Path::new("/media/card/DCIM"));
        assert_eq!(probe.filesystem.as_deref(), Some("exfat"));
        assert_eq!(probe.mount_point.as_deref(), Some("/media/card"));
        assert_eq!(probe.read_only, Some(true));
        assert_eq!(probe.smart.status, SmartStatus::Unavailable);
    }

    #[test]
    fn proc_mounts_decodes_escaped_removable_media_paths() {
        let mounts = "/dev/sdb1 /media/My\\040Card exfat ro,nosuid 0 0\n";
        let probe = parse_proc_mounts(mounts, std::path::Path::new("/media/My Card/DCIM"));
        assert_eq!(probe.mount_point.as_deref(), Some("/media/My Card"));
        assert_eq!(probe.filesystem.as_deref(), Some("exfat"));
        assert_eq!(probe.read_only, Some(true));
    }
}

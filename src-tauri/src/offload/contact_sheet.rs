//! Thumbnail contact sheets — a page of frames that lets a person recognize a
//! card, next to the numbers that prove it was copied.
//!
//! Boundaries (roadmap, v0.4):
//! - a thumbnail is a picture of one decode, never proof of anything. This
//!   module reads media and produces an image; it writes no checkpoint, no
//!   manifest and no evidence, and nothing it returns reaches a verdict. Both
//!   `proves_integrity` and `authorizes_format` say so in the payload, because
//!   the question an operator actually asks over a box of cards is the second
//!   one: a grid of healthy frames must never be read as permission to format;
//! - a sheet is built from whatever root is pointed at — a card still in the
//!   reader, or an archive on a shuttle. It is deliberately not tied to a job,
//!   so it can be made before the decision to format, and after a job whose
//!   destination has already been ejected;
//! - a missing decoder is a fact about the tool, never a claim about the
//!   archive. Stock LGPL FFmpeg cannot decode R3D, BRAW, ARRIRAW, X-OCN or
//!   Canon RAW Light, so those clips are reported as `NO_DECODER` and the
//!   wording stays about the decoder;
//! - the sheet is not written into the archive. It is not evidence, so it must
//!   not end up hashed into a future ASC MHL generation, and a source card is
//!   frequently write-protected — which is a property the health card
//!   celebrates rather than works around;
//! - decoding is the first thing ProofCat does that parses hostile bytes with a
//!   large C library. Every decode is a separate short-lived process with a
//!   per-clip deadline, a whole-sheet deadline, capped output and capped pixel
//!   and allocation budgets, and a partially written frame is discarded rather
//!   than shown as a broken picture.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::report::html_escape;

pub const CONTACT_SHEET_SCHEMA_VERSION: u32 = 1;

/// One row per clip, not per file: a frame sequence is thousands of files and
/// one picture. Past this many clips the sheet stops decoding and says so —
/// the counters above it stay exact for the whole root.
pub const SHEET_CLIP_LIMIT: usize = 240;

/// A single clip that will not give up a frame must not hold the sheet. Long
/// enough for a large intra-frame codec on a slow shuttle disk, short enough
/// that a stack of unreadable files still finishes.
pub const CLIP_DEADLINE: Duration = Duration::from_secs(12);

/// The whole sheet is bounded too, because `CLIP_DEADLINE * SHEET_CLIP_LIMIT`
/// is three quarters of an hour of unattended decoding. Clips past the budget
/// are reported as skipped, never silently dropped.
pub const SHEET_DEADLINE: Duration = Duration::from_secs(240);

/// Long edge of a thumbnail. Enough to tell a slate from a lens cap and one
/// camera's look from another's; deliberately not enough to be mistaken for a
/// focus or exposure check.
pub const THUMBNAIL_LONG_EDGE: u32 = 320;

/// A 320px MJPEG frame is tens of kilobytes. A megabyte is already far outside
/// that, so anything larger is a decoder that has stopped making sense.
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// Total frame byte budget across the whole contact sheet so 240 worst-case
/// frames cannot exhaust desktop memory when encoded as Base64 HTML.
pub const MAX_TOTAL_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// FFmpeg emits one stderr line per damaged macroblock. The reader is capped so
/// a corrupt file cannot turn a diagnostic into a memory problem.
pub const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Files that are companions to media rather than media. Skipping them by name
/// costs nothing; trying to decode them costs a process each.
const SIDECAR_EXTENSIONS: &[&str] = &[
    "xml", "txt", "cdl", "ccc", "mhl", "sqlite", "ppn", "bim", "cif", "cpf", "ale", "xmp", "thm",
    "json", "csv", "md5", "sha1", "log", "ini", "dat", "idx", "sub", "smi", "srt", "pek", "db",
];

/// Extensions whose files are frames of one clip rather than clips. One row per
/// directory is what a person reads; ten thousand rows is what a machine reads.
const SEQUENCE_EXTENSIONS: &[&str] = &["dng", "ari", "dpx", "exr", "tif", "tiff", "cri"];

/// Formats no LGPL FFmpeg build can decode. Naming them by extension means the
/// sheet answers instantly instead of paying a process and a deadline to be
/// told the same thing, and it lets the wording stay about the decoder.
const NO_DECODER_EXTENSIONS: &[&str] = &["r3d", "braw", "ari", "arx", "ocn", "crm", "rmf", "vrw"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SheetStatus {
    /// A frame was decoded and embedded.
    Rendered,
    /// No decoder exists for this format in this build. A fact about FFmpeg,
    /// not about the file and not about the archive.
    NoDecoder,
    /// The decoder ran and returned no usable frame. Says the frame could not
    /// be produced here and now; it does not claim the file is damaged.
    NoFrame,
    /// The decoder was still working at the per-clip deadline and was stopped.
    TimedOut,
    /// A companion file — sidecar metadata, checksums, logs. Never decoded.
    Sidecar,
    /// Beyond `SHEET_CLIP_LIMIT`. Counted, not decoded.
    SkippedLimit,
    /// The whole-sheet deadline passed before this clip. Counted, not decoded.
    SkippedDeadline,
    /// No bundled FFmpeg was available, so nothing was decoded at all.
    ToolUnavailable,
}

impl SheetStatus {
    /// Order rows so that what the sheet could *not* show comes first. A grid
    /// that opens on 240 healthy frames hides the fact that the rest of the
    /// card was never looked at; the same discipline the incremental plan and
    /// the chain history use for their sampled listings.
    fn rank(self) -> u8 {
        match self {
            Self::ToolUnavailable => 0,
            Self::TimedOut => 1,
            Self::NoFrame => 2,
            Self::NoDecoder => 3,
            Self::SkippedDeadline => 4,
            Self::SkippedLimit => 5,
            Self::Rendered => 6,
            Self::Sidecar => 7,
        }
    }
}

/// One row of the sheet: a clip, which is usually one file and sometimes a
/// directory of ten thousand frames.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SheetEntry {
    /// Path of the file a frame was taken from, relative to the scanned root.
    pub rel_path: String,
    /// How many files this row stands for. Greater than one for a frame
    /// sequence or a clip spanned across several files.
    pub files: usize,
    /// Total size of every file this row stands for.
    pub size_bytes: u64,
    pub status: SheetStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SheetSummary {
    pub clips: usize,
    pub files: usize,
    pub rendered: usize,
    pub no_decoder: usize,
    pub no_frame: usize,
    pub timed_out: usize,
    pub sidecars: usize,
    pub skipped: usize,
}

/// What the command hands back to the interface: counters, statuses and where
/// the page was written. Never the images — a sheet of 240 frames is megabytes
/// of base64 that has no reason to cross an IPC boundary or live in a view.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContactSheet {
    pub schema_version: u32,
    /// Root the sheet was built from — a card or an archive.
    pub root: String,
    pub generated_at: String,
    pub summary: SheetSummary,
    /// Rows, hardest-to-show first, capped for display the way the plan and the
    /// chain history cap theirs. `summary` stays exact for the whole root.
    pub entries: Vec<SheetEntry>,
    pub entries_truncated: bool,
    /// A thumbnail is a picture of one decode. It says nothing about whether
    /// the bytes match a source or whether an archive is complete.
    pub proves_integrity: bool,
    /// The disclaimer that matters. A page of healthy frames is not permission
    /// to format anything; only the verdict ladder decides that.
    pub authorizes_format: bool,
}

/// Raw result of one decode attempt. The grabber reports what happened and
/// nothing more; deciding what it *means* is a pure function below, so every
/// status is reachable in a test on a machine with no FFmpeg — which is both CI
/// runners.
#[derive(Debug, Clone, Default)]
pub struct GrabOutcome {
    pub timed_out: bool,
    pub spawn_failed: bool,
    pub exit_ok: bool,
    pub frame: Vec<u8>,
    pub stderr: String,
}

/// A JPEG that starts with SOI and ends with EOI. A decode stopped at its
/// deadline yields a truncated frame, and a half-drawn picture in a grid reads
/// as a damaged archive — which is exactly the claim this module must never
/// make. Anything that is not a whole frame is not shown.
fn is_whole_jpeg(frame: &[u8]) -> bool {
    frame.len() > 4 && frame.starts_with(&[0xFF, 0xD8]) && frame.ends_with(&[0xFF, 0xD9])
}

/// What one decode attempt means. Pure, so the stderr wording FFmpeg produces
/// for "there is no video here" is pinned by a test rather than discovered on a
/// set.
pub fn classify_grab(outcome: &GrabOutcome) -> SheetStatus {
    if outcome.spawn_failed {
        return SheetStatus::ToolUnavailable;
    }
    if outcome.timed_out {
        return SheetStatus::TimedOut;
    }
    let stderr = outcome.stderr.to_ascii_lowercase();
    // FFmpeg says these when it understood the container but found nothing it
    // could turn into a picture. That is the decoder's limit, not a defect.
    let no_decoder = stderr.contains("matches no streams")
        || stderr.contains("does not contain any stream")
        || stderr.contains("decoder not found")
        || stderr.contains("invalid data found when processing input")
        || stderr.contains("could not find codec parameters");
    if outcome.exit_ok && is_whole_jpeg(&outcome.frame) {
        return SheetStatus::Rendered;
    }
    if no_decoder {
        SheetStatus::NoDecoder
    } else {
        SheetStatus::NoFrame
    }
}

/// A clip as the sheet counts it: one representative file plus everything that
/// belongs with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipGroup {
    pub rel_path: String,
    pub files: usize,
    pub size_bytes: u64,
    pub extension: String,
}

fn extension_of(rel_path: &str) -> String {
    rel_path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| !ext.is_empty() && ext.len() <= 8 && ext.chars().all(|c| c.is_alphanumeric()))
        .unwrap_or_default()
}

fn split_parent(rel_path: &str) -> (&str, &str) {
    match rel_path.rsplit_once('/') {
        Some((parent, name)) => (parent, name),
        None => ("", rel_path),
    }
}

/// Strip a *spanning* suffix — a separator followed by digits, as in
/// `C0001_01.MP4` beside `C0001.MP4` — so the parts of one clip that a 4 GB
/// filesystem limit split apart land in one group.
///
/// Only a separated suffix is removed, and only one. `C0001` keeps its number:
/// the clip number is the clip's identity, and trimming it would merge every
/// clip on the card into a single row. Cameras that embed the spanning counter
/// without a separator are not guessed at — a wrong grouping hides a clip, and
/// a clip the operator never sees is the one failure this page exists to avoid.
fn sequence_stem(name: &str) -> &str {
    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    let trimmed = stem.trim_end_matches(|c: char| c.is_ascii_digit());
    if trimmed.len() == stem.len() || trimmed.len() < 2 {
        return stem;
    }
    match trimmed.strip_suffix(['_', '-']) {
        Some(base) if !base.is_empty() => base,
        _ => stem,
    }
}

/// Turn a flat file list into the rows a person reads. A frame sequence becomes
/// one row for its directory; a clip spanned over several files becomes one row
/// for the first of them. Pure — no filesystem, no decoder — so the grouping
/// that decides what the operator sees is tested in CI.
pub fn group_clips(files: &[(String, u64)]) -> Vec<ClipGroup> {
    let mut groups: BTreeMap<(String, String), ClipGroup> = BTreeMap::new();
    for (rel_path, size) in files {
        let extension = extension_of(rel_path);
        let (parent, name) = split_parent(rel_path);
        // A frame sequence is keyed by its directory alone: ten thousand DPX
        // files in one folder are one shot, whatever they are named.
        // The extension is part of the key: a clip and its proxy, or a RAW file
        // and the sidecar named after it, are different things that happen to
        // share a stem.
        let key = if SEQUENCE_EXTENSIONS.contains(&extension.as_str()) {
            (parent.to_string(), format!("\u{0}seq.{extension}"))
        } else {
            (
                parent.to_string(),
                format!("{}.{extension}", sequence_stem(name)),
            )
        };
        groups
            .entry(key)
            .and_modify(|group| {
                group.files += 1;
                group.size_bytes = group.size_bytes.saturating_add(*size);
                // Keep the lowest-sorting member as the representative, so the
                // frame comes from the start of a spanned clip.
                if rel_path < &group.rel_path {
                    group.rel_path = rel_path.clone();
                }
            })
            .or_insert(ClipGroup {
                rel_path: rel_path.clone(),
                files: 1,
                size_bytes: *size,
                extension,
            });
    }
    let mut out: Vec<ClipGroup> = groups.into_values().collect();
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

/// Status a clip has before anything is decoded, when its extension already
/// answers the question. Saves a process per file on cards that are mostly
/// sidecars, and lets a RED or ARRI card report a decoder limit instantly
/// instead of after four minutes of deadlines.
pub fn preclassify(group: &ClipGroup) -> Option<SheetStatus> {
    if SIDECAR_EXTENSIONS.contains(&group.extension.as_str()) {
        return Some(SheetStatus::Sidecar);
    }
    if NO_DECODER_EXTENSIONS.contains(&group.extension.as_str()) {
        return Some(SheetStatus::NoDecoder);
    }
    // `image2` reads a printf pattern as a whole sequence. A clip named for one
    // is never handed to the demuxer.
    if group.rel_path.contains('%') {
        return Some(SheetStatus::NoFrame);
    }
    None
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 (RFC 4648 §4). Twenty lines instead of a dependency: the
/// workspace's crate set is audited and license-checked on every release, and a
/// data: URI is not worth widening it.
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(BASE64_ALPHABET[(triple >> 18) as usize & 63] as char);
        out.push(BASE64_ALPHABET[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            BASE64_ALPHABET[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            BASE64_ALPHABET[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn status_label(status: SheetStatus) -> &'static str {
    match status {
        SheetStatus::Rendered => "Frame",
        SheetStatus::NoDecoder => "No decoder for this format",
        SheetStatus::NoFrame => "No frame produced",
        SheetStatus::TimedOut => "Stopped at the deadline",
        SheetStatus::Sidecar => "Sidecar file",
        SheetStatus::SkippedLimit => "Beyond the clip limit",
        SheetStatus::SkippedDeadline => "Beyond the sheet deadline",
        SheetStatus::ToolUnavailable => "No decoder available",
    }
}

/// One self-contained page: no script, no network, no reference to any file
/// beside itself. It is opened by a system browser from a shuttle disk years
/// from now, where the application's own CSP does not apply, so the page
/// carries its own and permits nothing but inline styles and embedded images.
pub fn render_html(sheet: &ContactSheet, frames: &BTreeMap<String, Vec<u8>>) -> String {
    let rows = sheet
        .entries
        .iter()
        .map(|entry| {
            let picture = match frames.get(&entry.rel_path) {
                Some(frame) => format!(
                    "<img alt=\"\" src=\"data:image/jpeg;base64,{}\">",
                    base64_encode(frame)
                ),
                None => format!(
                    "<div class=\"none\">{}</div>",
                    html_escape(status_label(entry.status))
                ),
            };
            let extra = if entry.files > 1 {
                format!(" · {} files", entry.files)
            } else {
                String::new()
            };
            format!(
                "<figure>{picture}<figcaption><b>{}</b><span>{}{}</span></figcaption></figure>",
                html_escape(&entry.rel_path),
                html_escape(&format_size(entry.size_bytes)),
                html_escape(&extra)
            )
        })
        .collect::<String>();
    let counters = [
        ("Clips", sheet.summary.clips.to_string()),
        ("Files", sheet.summary.files.to_string()),
        ("Frames shown", sheet.summary.rendered.to_string()),
        ("No decoder", sheet.summary.no_decoder.to_string()),
        ("No frame", sheet.summary.no_frame.to_string()),
        ("Stopped at deadline", sheet.summary.timed_out.to_string()),
        ("Skipped", sheet.summary.skipped.to_string()),
        ("Sidecars", sheet.summary.sidecars.to_string()),
    ]
    .iter()
    .map(|(label, value)| {
        format!(
            "<div><span>{}</span><b>{}</b></div>",
            html_escape(label),
            html_escape(value)
        )
    })
    .collect::<String>();
    let truncated = if sheet.entries_truncated {
        "<p class=\"warn\">This page lists the hardest-to-show clips first and stops at the display limit. The counters above cover every clip in the root.</p>"
    } else {
        ""
    };
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<title>ProofCat contact sheet — {root}</title>
<style>
body {{ margin: 0; padding: 24px; background: #14161a; color: #e8eaed;
  font: 13px/1.5 -apple-system, "Segoe UI", system-ui, sans-serif; }}
h1 {{ font-size: 16px; margin: 0 0 4px; }}
p {{ color: #9aa0a6; margin: 4px 0 16px; max-width: 70ch; }}
p.warn {{ color: #e8eaed; }}
.counters {{ display: flex; flex-wrap: wrap; gap: 16px; margin-bottom: 20px; }}
.counters div {{ display: flex; flex-direction: column; }}
.counters span {{ color: #9aa0a6; font-size: 11px; }}
.grid {{ display: grid; grid-template-columns: repeat(auto-fill, minmax(200px, 1fr)); gap: 14px; }}
figure {{ margin: 0; background: #1c1f24; border-radius: 6px; overflow: hidden; }}
img {{ display: block; width: 100%; height: auto; background: #000; }}
.none {{ display: flex; align-items: center; justify-content: center; text-align: center;
  min-height: 110px; padding: 8px; color: #9aa0a6; font-size: 11px; }}
figcaption {{ padding: 8px; display: flex; flex-direction: column; gap: 2px; }}
figcaption b {{ font-weight: 600; word-break: break-all; font-size: 11.5px; }}
figcaption span {{ color: #9aa0a6; font-size: 11px; }}
</style></head><body>
<h1>Contact sheet — {root}</h1>
<p>Generated {generated} by ProofCat. Frames are taken from the opening of each clip to help a
person recognize what is on this media. A frame proves nothing: it is not a check of image quality,
it does not show that a copy matches its source, and it is never permission to format anything.
Only a verified offload decides that.</p>
<div class="counters">{counters}</div>
{truncated}
<div class="grid">{rows}</div>
</body></html>"#,
        root = html_escape(&sheet.root),
        generated = html_escape(&sheet.generated_at),
    )
}

/// Decode one frame with an already-resolved FFmpeg. The caller picks the
/// binary — only the application layer knows where the bundled one is — but the
/// argument vector lives here, in the crate that has tests, because every guard
/// in it is load-bearing:
///
/// - `-nostdin` and a null stdin: `command_runner` deliberately does not touch
///   stdin, and a decoder that inherits a terminal will consume it;
/// - `-loglevel error` keeps a corrupt file from filling the capped stderr with
///   one line per damaged macroblock and hiding the real reason;
/// - `-max_alloc`, `-max_pixels` and single-threaded decoding bound a
///   decompression bomb before the buffer is allocated, and keep the peak from
///   multiplying by the core count;
/// - `-probesize`/`-analyzeduration` stop a file with no usable header from
///   being read end to end in search of one — gigabytes of I/O per clip;
/// - `-protocol_whitelist file` and the `file:` prefix: MOV and MP4 can
///   reference external data, and media off a card is bytes somebody else
///   wrote. A thumbnail must not be able to open the network;
/// - `-map 0:V:0` with a capital V excludes attached cover art, so a frame is a
///   frame of the clip and not the poster image stored beside it;
/// - `thumbnail` picks a representative frame instead of the first one, which
///   on real media is a slate, a lens cap or black pre-roll;
/// - the frame comes back on stdout. Nothing is written anywhere: a temporary
///   file under an archive root would show up in the next MHL generation.
pub fn ffmpeg_grab(program: &std::path::Path, input: &std::path::Path) -> GrabOutcome {
    use std::process::{Command, Stdio};

    let scale = format!(
        "thumbnail,scale='if(gt(a,1),{edge},-2)':'if(gt(a,1),-2,{edge})'",
        edge = THUMBNAIL_LONG_EDGE
    );
    let mut command = Command::new(program);
    command
        .args([
            "-nostdin",
            "-hide_banner",
            "-nostats",
            "-loglevel",
            "error",
            "-max_alloc",
            "268435456",
            "-threads",
            "1",
            "-filter_threads",
            "1",
            "-probesize",
            "5000000",
            "-analyzeduration",
            "5000000",
            "-max_pixels",
            "67108864",
            "-protocol_whitelist",
            "file",
            "-i",
        ])
        .arg({
            let mut argument = std::ffi::OsString::from("file:");
            argument.push(input);
            argument
        })
        .args([
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-vf",
            &scale,
            "-f",
            "mjpeg",
            "-q:v",
            "6",
            "-",
        ])
        .stdin(Stdio::null())
        .current_dir(std::env::temp_dir())
        .env_remove("FFREPORT")
        .env_remove("AV_LOG_FORCE_COLOR");

    match super::command_runner::output_with_limits(
        &mut command,
        CLIP_DEADLINE,
        MAX_FRAME_BYTES,
        MAX_STDERR_BYTES,
    ) {
        Ok(output) => GrabOutcome {
            timed_out: false,
            spawn_failed: false,
            exit_ok: output.status.success(),
            frame: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        },
        Err(super::command_runner::CommandError::TimedOut) => GrabOutcome {
            timed_out: true,
            ..GrabOutcome::default()
        },
        Err(error) => GrabOutcome {
            spawn_failed: true,
            stderr: format!("{error:?}"),
            ..GrabOutcome::default()
        },
    }
}

/// Everything the caller has to supply that this module refuses to discover on
/// its own: the wall clock and the decoder.
pub struct SheetInputs<'a> {
    pub root: String,
    pub generated_at: String,
    pub files: Vec<(String, u64)>,
    /// Decodes one clip, given its path relative to the root. Returning
    /// `GrabOutcome::default()` is a decoder that produced nothing.
    pub grab: &'a mut dyn FnMut(&str) -> GrabOutcome,
    /// How much of the whole-sheet budget has been spent. Injected rather than
    /// measured so the deadline path is reachable in a test.
    pub elapsed: &'a mut dyn FnMut() -> Duration,
}

/// Build a sheet. Returns the payload the interface receives and, separately,
/// the frames — which go only into the page and never across an IPC boundary.
pub fn build(inputs: SheetInputs<'_>) -> (ContactSheet, BTreeMap<String, Vec<u8>>) {
    let SheetInputs {
        root,
        generated_at,
        files,
        grab,
        elapsed,
    } = inputs;
    let groups = group_clips(&files);
    let mut summary = SheetSummary {
        clips: groups.len(),
        files: files.len(),
        ..SheetSummary::default()
    };
    let mut frames: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_frame_bytes = 0usize;
    let mut entries = Vec::with_capacity(groups.len());
    let mut decoded = 0usize;

    for group in groups {
        let status = match preclassify(&group) {
            Some(status) => status,
            None if decoded >= SHEET_CLIP_LIMIT || total_frame_bytes >= MAX_TOTAL_FRAME_BYTES => {
                SheetStatus::SkippedLimit
            }
            None if elapsed() >= SHEET_DEADLINE => SheetStatus::SkippedDeadline,
            None => {
                decoded += 1;
                let outcome = grab(&group.rel_path);
                let status = classify_grab(&outcome);
                if status == SheetStatus::Rendered {
                    if total_frame_bytes.saturating_add(outcome.frame.len())
                        <= MAX_TOTAL_FRAME_BYTES
                    {
                        total_frame_bytes += outcome.frame.len();
                        frames.insert(group.rel_path.clone(), outcome.frame);
                        SheetStatus::Rendered
                    } else {
                        SheetStatus::SkippedLimit
                    }
                } else {
                    status
                }
            }
        };
        match status {
            SheetStatus::Rendered => summary.rendered += 1,
            SheetStatus::NoDecoder => summary.no_decoder += 1,
            SheetStatus::NoFrame => summary.no_frame += 1,
            SheetStatus::TimedOut => summary.timed_out += 1,
            SheetStatus::Sidecar => summary.sidecars += 1,
            SheetStatus::SkippedLimit | SheetStatus::SkippedDeadline => summary.skipped += 1,
            SheetStatus::ToolUnavailable => summary.no_frame += 1,
        }
        entries.push(SheetEntry {
            rel_path: group.rel_path,
            files: group.files,
            size_bytes: group.size_bytes,
            status,
        });
    }

    // Hardest-to-show first, so a truncated page never opens on an unbroken
    // wall of frames while the unreadable clips sit below the cut.
    entries.sort_by(|a, b| {
        a.status
            .rank()
            .cmp(&b.status.rank())
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    let entries_truncated = entries.len() > SHEET_CLIP_LIMIT;
    entries.truncate(SHEET_CLIP_LIMIT);
    frames.retain(|path, _| entries.iter().any(|entry| &entry.rel_path == path));

    (
        ContactSheet {
            schema_version: CONTACT_SHEET_SCHEMA_VERSION,
            root,
            generated_at,
            summary,
            entries,
            entries_truncated,
            proves_integrity: false,
            authorizes_format: false,
        },
        frames,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        bytes
    }

    fn rendered(payload: &[u8]) -> GrabOutcome {
        GrabOutcome {
            exit_ok: true,
            frame: jpeg(payload),
            ..GrabOutcome::default()
        }
    }

    fn build_with(
        files: Vec<(String, u64)>,
        mut grab: impl FnMut(&str) -> GrabOutcome,
        mut elapsed: impl FnMut() -> Duration,
    ) -> (ContactSheet, BTreeMap<String, Vec<u8>>) {
        build(SheetInputs {
            root: "/Volumes/A001".into(),
            generated_at: "2026-08-13T10:00:00Z".into(),
            files,
            grab: &mut grab,
            elapsed: &mut elapsed,
        })
    }

    fn file(path: &str) -> (String, u64) {
        (path.to_string(), 1024)
    }

    #[test]
    fn base64_matches_the_rfc_4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        // Every byte value must survive, not just ASCII: a JPEG is arbitrary.
        let all: Vec<u8> = (0u8..=255).collect();
        let encoded = base64_encode(&all);
        assert_eq!(encoded.len(), 344);
        assert!(encoded.ends_with('='));
    }

    #[test]
    fn a_frame_sequence_is_one_clip_and_a_spanned_clip_is_one_clip() {
        let mut files: Vec<(String, u64)> = (0..500)
            .map(|index| file(&format!("A001/SHOT_01/frame_{index:06}.dpx")))
            .collect();
        files.push(file("A001/C0001.MP4"));
        files.push(file("A001/C0001_01.MP4"));
        files.push(file("A001/C0001_02.MP4"));
        files.push(file("A001/C0002.MP4"));

        let groups = group_clips(&files);
        assert_eq!(groups.len(), 3, "sequence + spanned clip + single clip");
        let sequence = groups
            .iter()
            .find(|group| group.extension == "dpx")
            .expect("the sequence is one group");
        assert_eq!(sequence.files, 500);
        let spanned = groups
            .iter()
            .find(|group| group.rel_path == "A001/C0001.MP4")
            .expect("a spanned clip groups on its first file");
        assert_eq!(spanned.files, 3);
    }

    #[test]
    fn a_card_of_formats_no_decoder_handles_costs_no_decode_at_all() {
        let mut asked: Vec<String> = Vec::new();
        let files = vec![
            file("A001/A001_C001.R3D"),
            file("A001/A001_C002.braw"),
            file("A001/A001_C003.crm"),
            file("A001/A001_C001.xml"),
            file("A001/A001_C004.mov"),
        ];
        let (sheet, frames) = build_with(
            files,
            |path| {
                asked.push(path.to_string());
                rendered(b"frame")
            },
            || Duration::ZERO,
        );

        assert_eq!(asked, vec!["A001/A001_C004.mov".to_string()]);
        assert_eq!(sheet.summary.no_decoder, 3);
        assert_eq!(sheet.summary.sidecars, 1);
        assert_eq!(sheet.summary.rendered, 1);
        assert_eq!(frames.len(), 1);
    }

    #[test]
    fn a_decoder_that_stops_or_lies_never_shows_a_broken_picture() {
        let truncated = GrabOutcome {
            exit_ok: true,
            // SOI without EOI: what a decode killed at its deadline leaves.
            frame: vec![0xFF, 0xD8, 0x01, 0x02],
            ..GrabOutcome::default()
        };
        assert_eq!(classify_grab(&truncated), SheetStatus::NoFrame);

        let timed_out = GrabOutcome {
            timed_out: true,
            frame: jpeg(b"half"),
            ..GrabOutcome::default()
        };
        assert_eq!(classify_grab(&timed_out), SheetStatus::TimedOut);

        // Both strings are what the bundled FFmpeg 8.0.3 actually prints: the
        // first for a sound recorder's WAV, the second for a format it has no
        // demuxer for. Each is reported as a limit of the decoder, which is the
        // only claim either one supports.
        let no_stream = GrabOutcome {
            stderr:
                "Stream map '' matches no streams.\nTo ignore this, add a trailing '?' to the map."
                    .into(),
            ..GrabOutcome::default()
        };
        assert_eq!(classify_grab(&no_stream), SheetStatus::NoDecoder);

        let no_demuxer = GrabOutcome {
            stderr:
                "[in#0 @ 0x131e13d90] Error opening input: Invalid data found when processing input"
                    .into(),
            ..GrabOutcome::default()
        };
        assert_eq!(classify_grab(&no_demuxer), SheetStatus::NoDecoder);

        let missing_tool = GrabOutcome {
            spawn_failed: true,
            ..GrabOutcome::default()
        };
        assert_eq!(classify_grab(&missing_tool), SheetStatus::ToolUnavailable);

        // A frame only counts when the decoder both succeeded and produced a
        // whole JPEG.
        assert_eq!(classify_grab(&rendered(b"whole")), SheetStatus::Rendered);
    }

    #[test]
    fn the_sheet_stops_at_its_deadline_and_says_so_instead_of_going_quiet() {
        let files: Vec<(String, u64)> = (0..10)
            .map(|index| file(&format!("A001/C{index:04}.mov")))
            .collect();
        let mut calls = 0usize;
        let (sheet, _) = build_with(
            files,
            |_| {
                calls += 1;
                rendered(b"frame")
            },
            {
                let mut ticks = 0usize;
                move || {
                    ticks += 1;
                    // The budget is gone after the third clip is asked for.
                    if ticks > 3 {
                        SHEET_DEADLINE
                    } else {
                        Duration::ZERO
                    }
                }
            },
        );
        assert_eq!(calls, 3);
        assert_eq!(sheet.summary.rendered, 3);
        assert_eq!(sheet.summary.skipped, 7);
        // Nothing is dropped: every clip is still counted and still listed.
        assert_eq!(sheet.summary.clips, 10);
        assert_eq!(sheet.entries.len(), 10);
    }

    #[test]
    fn what_could_not_be_shown_is_listed_before_what_could() {
        let files = vec![
            file("A001/C0001.mov"),
            file("A001/C0002.R3D"),
            file("A001/C0003.mov"),
        ];
        let (sheet, _) = build_with(
            files,
            |path| {
                if path.ends_with("C0003.mov") {
                    GrabOutcome {
                        timed_out: true,
                        ..GrabOutcome::default()
                    }
                } else {
                    rendered(b"frame")
                }
            },
            || Duration::ZERO,
        );
        let order: Vec<SheetStatus> = sheet.entries.iter().map(|entry| entry.status).collect();
        assert_eq!(
            order,
            vec![
                SheetStatus::TimedOut,
                SheetStatus::NoDecoder,
                SheetStatus::Rendered
            ]
        );
    }

    #[test]
    fn a_file_name_cannot_write_html_into_the_page_it_appears_in() {
        // The source scan already rejects `<` and `>`, so this is the second
        // line of defence, not the first — and it is the one that survives a
        // sheet built from a root the scanner never validated.
        let files = vec![file("A001/A,<clip>&'.mov"), file("A001/%03d.dpx")];
        let (sheet, frames) = build_with(files, |_| rendered(b"frame"), || Duration::ZERO);
        let html = render_html(&sheet, &frames);

        assert!(html.contains("A,&lt;clip&gt;&amp;&#39;.mov"));
        assert!(!html.contains("A,<clip>&'.mov"));
        // A printf pattern is never handed to a demuxer that would read it as a
        // whole sequence.
        assert!(sheet
            .entries
            .iter()
            .any(|entry| entry.rel_path.contains('%') && entry.status == SheetStatus::NoFrame));
    }

    #[test]
    fn the_page_carries_no_script_no_network_and_its_own_policy() {
        let files = vec![file("A001/C0001.mov")];
        let (sheet, frames) = build_with(files, |_| rendered(b"frame"), || Duration::ZERO);
        let html = render_html(&sheet, &frames);

        assert!(!html.contains("<script"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
        assert!(html.contains("default-src 'none'"));
        assert!(html.contains("data:image/jpeg;base64,"));
    }

    #[test]
    fn a_sheet_never_claims_integrity_or_permission_to_format() {
        let files = vec![file("A001/C0001.mov")];
        let (sheet, _) = build_with(files, |_| rendered(b"frame"), || Duration::ZERO);
        let json = serde_json::to_value(&sheet).unwrap();

        assert_eq!(json["schemaVersion"], serde_json::json!(1));
        assert_eq!(json["provesIntegrity"], serde_json::json!(false));
        assert_eq!(json["authorizesFormat"], serde_json::json!(false));
        // The payload the interface receives carries counters and statuses, and
        // not one byte of any picture.
        assert!(!json.to_string().contains("base64"));
        assert_eq!(json["entries"][0]["status"], serde_json::json!("RENDERED"));
    }
}

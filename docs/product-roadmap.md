# Product roadmap

ProofCat is an offline, cross-platform DIT workstation. Its public claims are
limited to guarantees demonstrated by the fault suite, ASC MHL conformance
tests and published release records.

For what already ships in `v0.3.0` and `v0.4.0`, see
[`implementation-status.md`](implementation-status.md),
[`CHANGELOG.md`](../CHANGELOG.md) and
[`release-evidence-v0.4.0.md`](release-evidence-v0.4.0.md). This document
tracks only product direction, guardrails and upcoming releases (`v0.5+`).

## Product direction

1. Preserve a complete camera-card tree and its original timestamps.
2. Produce durable, independently verified replicas and evidence that can be
   inspected without the desktop UI.
3. Make every offload job easy to revisit and support: searchable job history,
   readable event details and a fail-closed redacted support bundle.
4. Add useful set metadata: thumbnails, camera/reel/timecode, operator notes,
   iXML/BWF sound reports and camera-to-sound sync checks.
5. Export open post-production handoff formats such as ALE, FCPXML, CSV and CDL.
6. Keep media, metadata and crash reporting local/offline by default.

## Release order

| Release | Focus | Status |
|---|---|---|
| `v0.3.0` | ArchiveMax, real resume, repair, evidence reports, ASC MHL, physical macOS/Windows matrix | Shipped ([record](release-evidence-v0.3.0.md)) |
| `v0.4.0` | Job history, Source Health & Readiness, incremental forecast, MHL history/diff, operator notes, contact sheets, redacted support bundle, original timestamps, hardened evidence/verdict/path confinement | Shipped ([record](release-evidence-v0.4.0.md)) |
| `v0.5` | **The archive as a catalog** — history search/filtering, standing media overview, copy catalog, cross-archive comparison, dry-run, restore planning, camera presets | Next |
| `v0.6` | **Measured metadata & post-production handoff** — camera/reel/TC extraction, BWF/iXML sound reports, sync checks, ALE/FCPXML/CSV/CDL export, measured SSD small-file tuning | Planned |
| `v0.7` | **Proving the archive over time** — decodability checks, scheduled re-verification, restore drills, local-network shared catalog | Planned |

## Competitive guardrails

- Canary releases may be used later for non-safety UI and updater changes only.
  A canary must never weaken or ambiguously expose the `SAFE_TO_FORMAT` gate.
- Remote URLs, S3/browser sources, cloud workflows, transcoding, VMAF and
  HLS/DASH packaging stay outside the roadmap. They conflict with ProofCat's
  offline-first evidence boundary.
- Automatic FFmpeg installation is not a roadmap item. Native tools remain
  pinned, license-checked, checksum-pinned and provenance-attested.
- Deep MP4 box/sample inspection is deferred until a concrete DIT workflow
  proves the need; it must not displace delivery proof or archive safety work.

## The archive as a catalog (v0.5)

Everything up to `v0.4.0` answers questions about one job. `v0.5` answers them
about the whole archive:

- **search and filtering over the history** by project, shoot day, reel,
  operator, source volume, date and verdict;
- **a standing media overview:** list every attached volume with the same
  read-only assessment as Source Health & Readiness — identity, filesystem,
  write protection, capacity, best-effort health and newest checkpointed job —
  without starting an offload;
- **a catalog of copies** answering *where else does this material exist?* One
  row per source listing every destination written by a checkpointed job and
  when each was last verified;
- **cross-archive comparison** between two destinations built from both ASC MHL
  chains without reading media;
- **a dry run** reporting what a job would read, write and overwrite, and
  whether destinations have enough free space, before touching disk;
- **restore planning:** given material needed back, identify which archives
  hold it and which files each chain covers;
- **camera presets** chosen once per camera rather than reassembled on every
  shoot.

Boundary: a catalog records what was done, not what is readable today. Only
verification reads bytes. The catalog deletes nothing, never recommends
deletion, and never produces `SAFE_TO_FORMAT`.

## Measured metadata and post-production handoff (v0.6)

- Camera, reel, timecode, resolution, codec and frame rate read from the media;
- BWF/iXML validation, shoot sound reports and camera-to-sound sync checks;
- Export to ALE, FCPXML, CSV and CDL;
- Measured tuning of the existing bounded SSD-only small-file concurrency via
  the benchmark harness.

Boundary: operator notes and file-declared metadata stay clearly separated,
because neither is proof. Sound reports and sync checks warn without blocking
copying or altering offload verdicts.

QC definitions remain explicit:

- **QC of the copy** (shipped): independent readback and hash comparison
  (`SAFE_TO_FORMAT`).
- **QC of metadata** (`v0.6`): whether files declare expected set/delivery
  fields.
- **QC of the image** (dropped frames, flash bands, black/frozen frames):
  outside this scope when it would displace archive safety; contact sheets
  remain the lightweight visual check.

## Proving the archive over time (v0.7)

- **Decodability checks:** read each file through a decoder end to end to catch
  truncated recordings or cut-off tails (structural check, reported alongside
  hash verification, never replacing it);
- **Scheduled re-verification:** re-read stored copies on a schedule and keep a
  per-destination verification history;
- **Restore drills:** rehearsed restore confirming material actually comes back
  intact;
- **Local-network shared catalog:** merge histories between workstations on set
  without any cloud service.

Boundary: nothing in `v0.7` softens verification or raises a job to
`SAFE_TO_FORMAT`. Performance claims require reproduction on the checked-in
benchmark harness.

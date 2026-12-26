# Changelog

All notable user-facing changes are documented here. Release notes are written
in English so one technical source stays authoritative.

## [0.4.0] — 2026-12-26

Everything up to 0.3.0 answered questions about the copy running right now.
0.4.0 is about the job after it finishes and the archive it left behind.

- Added offload job history with a job-centric detail view, so a finished job
  stays readable instead of scrolling out of the log. Opening a historical job
  never displays a live "format card now" instruction.
- Added a non-destructive Source Health & Readiness card that evaluates a card
  before anything is written, matching previous jobs by volume fingerprint.
- Added incremental archive: a re-offload is forecast from the destination's
  own ASC MHL chain rather than from a local guess.
- Added MHL history and diff — an archive's ASC MHL chain is read back as a
  history of what each generation actually recorded.
- Added operator and project notes attached to a job.
- Added thumbnail contact sheets for a card or an archive (bounded frame memory
  and overall deadline).
- Added a portable support bundle for one job: redacted job summary, allowlisted
  job events, sanitized tool versions and redacted diagnostics — never source
  media and never unredacted canonical evidence (`containsCanonicalEvidence: false`).
- Added original timestamp preservation. Folder dates and file creation dates
  now survive the copy, so an archive no longer says every folder was shot
  today. A date is metadata, never byte-integrity evidence: failing to restore
  one cannot turn a verified copy into `FAILED`, only withhold `SAFE_TO_FORMAT`
  (leaving `ARCHIVE_VERIFIED`) through the zero-warnings rule.
- Hardened the evidence, copy and verdict layer:
  - `SAFE_TO_FORMAT` is evaluated once after all warnings (including optional
    auto-eject and volume identity re-confirmation) and requires an atomically
    committed persistent local SQLite database.
  - Atomic writers use unique exclusive `.proofcat-*.tmp` files confined inside
    the destination root; destination paths, `ascmhl/`, evidence sidecars and
    timestamp setters refuse symbolic link and Windows reparse-point escapes.
  - ASC MHL manifests omit synthetic `<roothash>` elements (never mislabeling a
    digest algorithm), emit `action="original"` for files newly introduced in
    generation ≥ 2, verify all prior chain entries before appending (refusing
    legacy SHA-256 or tampered chains before copying media), reject empty or
    truncated manifests, enforce XML resource bounds, and preserve exact
    whitespace in `<path>`.
  - Re-verification checks destination volume identities and revokes any live
    `SAFE_TO_FORMAT` UI prompt if verification fails or is interrupted.
  - Support bundles fail closed on unknown fields, statuses, event types, tool
    names and newer bundle schemas.

Note for existing archives: a legacy SHA-256 ASC MHL chain still verifies, but
ProofCat refuses to append a new generation to one during preflight before
writing any media bytes. Relabelling it as C4 would restate an old claim in a
stronger form than the evidence supports.

## [0.3.0] — 2026-07-22

- First full macOS Apple Silicon and Windows x64 release of ProofCat.
- Added ArchiveMax: independent source pre-read, destination read-back,
  fail-closed `SAFE_TO_FORMAT`, resumable checkpoints, MHL and evidence export.
- Added physical-device topology checks so two folders on one disk never count
  as independent backups.
- Added real-hardware Windows qualification and documented the 24-hour macOS
  soak, disconnect, disk-swap, disk-full and kill/resume results.
- Added signed release artifacts and SHA-256 checksum files for both platforms.

[0.4.0]: https://github.com/reynikman/proofcat/releases/tag/v0.4.0
[0.3.0]: https://github.com/reynikman/proofcat/releases/tag/v0.3.0

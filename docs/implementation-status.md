# Offload implementation status (v0.4.0)

This is the single public implementation and qualification status summary for
ProofCat `v0.4.0`. Passing automated tests is necessary, but it does not turn
virtual disks into evidence about real cards, cables or storage drivers.

## Implemented (`v0.3.0` baseline + `v0.4.0`)

- **Verdict & safety model:** UI, CLI and reports distinguish `COPY_COMPLETE`,
  `ARCHIVE_VERIFIED`, `SAFE_TO_FORMAT` and `FAILED`. `SAFE_TO_FORMAT` is
  evaluated once after all warnings (including optional auto-eject and final
  destination volume identity re-confirmation) and requires an atomically
  committed persistent local SQLite database. Historical job records and failed
  re-verifications never display a live "format card now" instruction.
- **Engine & checkpoints (`offload-core`):** shared Rust engine across GUI and
  `proofcat-cli`. SQLite schema v4 stores stable job identity, volume
  fingerprints, snapshots, tasks, observations, replicas and repairs. Resume
  reuses the job, cleans only ProofCat-owned `.proofcat-*.tmp` files, and fails
  closed on changed or ambiguous media.
- **ArchiveMax & repair:** independent source pre-read, copy-read, unique
  exclusive atomic writes confined inside destination roots, durable sync,
  independent destination readback, and targeted repair (max 2 per replica).
- **ASC MHL v2.0:** XXH64 interoperable manifests (BLAKE3 kept in internal
  evidence), C4 directory chains, strict namespace-aware XML verification with
  resource bounds, multi-generation `action="original"` for newly added files,
  preflight chain verification before copying media (refusing legacy SHA-256 or
  tampered chains without writing media), and official `ascmitc/mhl` XSD/verify
  conformance.
- **v0.4.0 archive & post-offload workflows:**
  - Job History with job-centric detail view;
  - Non-destructive Source Health & Readiness matched by volume fingerprint;
  - Incremental Archive forecast from destination ASC MHL chains;
  - MHL History & Generation Diff;
  - Operator & project notes (carried in canonical JSON/HTML/CSV/TXT reports);
  - Bounded-memory thumbnail contact sheets;
  - Fail-closed portable support bundle (`containsCanonicalEvidence: false`,
    redacted summary/events/tool versions/diagnostics, never source media);
  - Original file & directory timestamp preservation (`setattrlist` on macOS,
    `SetFileTime` with reparse-point guard on Windows; metadata-only — failures
    emit warnings that withhold `SAFE_TO_FORMAT` without failing verified bytes).
- **Operator tail:** individual-file selection is not accepted; mixed loose
  files + folders are flagged; auto-eject is default-off and supported only on
  macOS (runs before final verdict calculation so any unsupported platform or
  eject failure withholds `SAFE_TO_FORMAT`).

## Automated qualification gates

Reproducible from the repository:

```text
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
npm ci && npm run check && npm run lint && npm test
cargo deny check advisories bans licenses sources
sh scripts/guard-offload-docs.sh
bash scripts/check-bundled-tools.sh
bash scripts/process-kill-resume.sh
bash scripts/macos-disk-full.sh
```

CI additionally verifies multi-file ASC MHL output against the pinned official
`ascmitc/mhl` XSD schemas and reference verifier.

## Physical qualification & release records

- **v0.3.0 baseline (published 2026-07-22):** full macOS and Windows physical
  matrix, cable disconnect/reconnect, wrong-disk swap, real disk-full, kill +
  resume, and 24-hour physical soak — recorded in [`TEST_REPORT.md`](TEST_REPORT.md)
  and [`release-evidence-v0.3.0.md`](release-evidence-v0.3.0.md).
- **v0.4.0 qualification:** exact commit SHA, Windows 3-physical-disk
  qualification (`exFAT` → `NTFS` + `exFAT`), macOS local APFS diagnostic
  checks, native tool SHA-256 digests, and explicit platform boundaries are
  recorded in [`release-evidence-v0.4.0.md`](release-evidence-v0.4.0.md).
- **Known follow-ups:** 100 GiB physical benchmark; optional Apple Developer ID
  notarization and Windows Authenticode signing (Tauri updater signing is
  active on both platforms).

# ProofCat v0.4.0 — release record

This document is the single provenance and qualification record for ProofCat
`v0.4.0`. The repeatable build and signing procedure is
[`RELEASE.md`](../RELEASE.md).

## Release status and build provenance

- **Publication outcome:** **v0.4.0 is published** (`2026-12-27`) at
  [`reynikman/proofcat v0.4.0`](https://github.com/reynikman/proofcat/releases/tag/v0.4.0)
  (public GitHub tag commit `c3583e339fbf0a84b8bc5a9a5ad2d9ac7a6393ae`, 10
  release assets including Tauri updater `.sig` files, `SHA256SUMS-*`, and
  verified `latest.json`).
- **Artifact build commit (both platforms):** `783d8e6531e614c084494c555bb92fe5a715ad50`.
- **Documentation / release-record boundary:** this record is committed on top
  of `783d8e6531e614c084494c555bb92fe5a715ad50` without modifying any runtime,
  frontend, or bundled tool code. The installers and physical Windows
  qualification evidence below were built and executed strictly from
  `783d8e6531e614c084494c555bb92fe5a715ad50`.
- **Private updater signing key:** retained exclusively on the owner's macOS
  machine; never transferred to Windows or committed to Git. Git contains only
  the public updater trust root in `src-tauri/tauri.conf.json`.

## Automated code and packaging gates (`783d8e6531e614c084494c555bb92fe5a715ad50`)

| Gate | macOS Apple Silicon | Windows 11 x64 |
|---|---|---|
| `npm ci` + `npm run check` + `npm run lint` | PASS (`0` errors, `0` warnings) | PASS (`0` errors, `0` warnings) |
| `pnpm install --frozen-lockfile` (Linux CT / lockfile parity) | PASS (verified with `pnpm 12.21.0`) | — |
| `npm test` (`scripts/run-tests.mjs`) | PASS (`9/9`) | PASS (`9/9`) |
| `cargo fmt --all --check` | PASS | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS | PASS |
| `cargo test --workspace` | PASS (`285/285`: `275` `offload-core` + `10` `proofcat_lib`) | PASS (`270/270`: `260` `offload-core` + `10` `proofcat_lib`, `--test-threads=2`) |
| Bundled native tools & license verification | PASS (`scripts/check-bundled-tools.sh`) | PASS (`tools-windows` SHA-256 verified against `sbom/native-tools-windows.cdx.json`) |
| Tauri bundle metadata (`__TAURI_BUNDLE_TYPE` check) | PASS (no warning) | PASS (patched `msi` and `nsis`, no warning) |
| Release binary builder-path leak scan (`--remap-path-prefix`) | PASS (`0` matches across `proofcat`, `proofcat-cli`, `ProofCat.app`) | PASS (`0` matches across `proofcat.exe`, `proofcat-cli.exe`) |
| Packaged GUI smoke test | PASS (`ProofCat.app` built from `783d8e6`) | PASS (`ProofCat.exe` alive after 4 s startup check) |

Note on `npm audit`: ProofCat ships zero runtime npm dependencies. The 11
transitive advisories reported by `npm audit` belong solely to `devDependencies`
(ESLint / Tauri CLI build tooling) and are not bundled into the application.

## Built and signed release artifacts (`783d8e6531e614c084494c555bb92fe5a715ad50`)

Both platform sets were built with `--no-sign` and `--remap-path-prefix` from
`783d8e6531e614c084494c555bb92fe5a715ad50`. Tauri updater signatures
(`ProofCat.app.tar.gz.sig`, `ProofCat_0.4.0_x64-setup.exe.sig`,
`ProofCat_0.4.0_x64_en-US.msi.sig`) were generated locally on the owner's Mac,
cryptographically verified against the public key in `src-tauri/tauri.conf.json`
(key ID `ca489b45bcbf4869`), and published with `latest.json` and platform
`SHA256SUMS` manifests.

| Platform | Artifact | Size | SHA-256 |
|---|---|---|---|
| macOS arm64 | `ProofCat_0.4.0_aarch64.dmg` | 30.7 MiB (`32,142,718` B) | `74305b4e791d1e6aa965084318d9d9e63dff5b9e90430120748d9888aef07f89` |
| macOS arm64 | `ProofCat.app.tar.gz` | 29.9 MiB (`31,365,642` B) | `0aca17c3ce4cbef0017c529bcec974a361d47ce6f5755368d1681ea1094402a1` |
| Windows x64 | `ProofCat_0.4.0_x64_en-US.msi` | 318.1 MiB (`333,558,100` B) | `d0bc23379047ac7e1b8477e31bd6bd0863ce1421c31e83546e4ba77667f0005a` |
| Windows x64 | `ProofCat_0.4.0_x64-setup.exe` | 311.8 MiB (`326,905,587` B) | `dea7a1f8f449c43fddc4cc7fab4a5120df29e10922bd45049f77a219d0799564` |

Windows installers include the offline Microsoft Edge WebView2 standalone
installer (`"webviewInstallMode": { "type": "offlineInstaller" }`) so field
machines without internet access can install ProofCat offline.

## Real-hardware Windows 11 x64 qualification (`783d8e6531e614c084494c555bb92fe5a715ad50`)

Executed on a dedicated physical Windows 11 x64 host across three independent
physical disks (not VHDs, disk images, or same-disk partitions):

- **Source:** USB exFAT volume (`win-physical:7:1`, 7.42 GiB)
- **Destination 1:** Internal SATA NTFS volume (`win-physical:7:0`, 119.1 GiB)
- **Destination 2:** Independent USB exFAT volume (`win-physical:7:2`, 57.8 GiB)

All five qualification scenarios passed against the compiled `783d8e6` release
CLI (`proofcat-cli.exe`):

1. **Primary 3-disk `archive-max` offload (`scripts/qualify-physical-windows.ps1`):**
   - `qualification.json` and `evidence.json` record exact `commit: 783d8e6531e614c084494c555bb92fe5a715ad50`.
   - Verdict: `SAFE_TO_FORMAT` (`safeToFormat: true`, `warnings: []`,
     `verifiedReplicas: 6`, `verificationFailed: 0`).
   - Preserved `ascmhl_backup/USER_KEEP.TXT` (confirming whole-component
     `ascmhl/` ignore does not skip user folders with `ascmhl` prefix) and
     `DCIM/EMPTY_DIR`.
   - **Timestamp parity (`timestamp-deltas.json`):** `0 s` creation-time and
     modification-time delta across all 8 tested objects (3 files + 5
     directories, including `DCIM/EMPTY_DIR`) on both NTFS and exFAT
     destinations.
   - Emitted ASC MHL manifests omit synthetic `<roothash>` tags and validate
     cleanly via `proofcat-cli verify --all`.
2. **Windows `--auto-eject` fail-closed guard (`autoeject.evidence.json`):**
   - Because Windows auto-eject is intentionally unsupported, `--auto-eject`
     emitted an explicit warning and withheld `SAFE_TO_FORMAT`
     (`verdict: ARCHIVE_VERIFIED`, `safeToFormat: false`, `warnings: 1`).
3. **Pre-1970 timestamp boundary (`withhold-ts.evidence.json`):**
   - Offloading a `1965-05-12` NTFS source to two exFAT destinations (where
     exFAT cannot represent timestamps before `1980-01-01`) preserved the media
     bytes, emitted explicit timestamp warnings (`warnings: 7`), and withheld
     `SAFE_TO_FORMAT` (`verdict: ARCHIVE_VERIFIED`, `safeToFormat: false`).
4. **Backward compatibility with real `v0.3.0` archive (`v030-verify-by-v040.json`):**
   - An archive produced on the same host by the shipped `ProofCat v0.3.0` CLI
     verified cleanly under `v0.4.0` (`success: true`, `failed: 0`).
5. **Legacy SHA-256 chain verify & preflight append refusal (`legacy-append.evidence.json`):**
   - Reading/verifying a legacy SHA-256 `ascmhl_chain.xml` succeeded.
   - Attempting to append new media to that legacy SHA-256 chain failed at
     preflight before writing any media bytes: CLI exited with code `1`,
     `verdict: FAILED`, `copied: 0`, target file absent, and
     `ascmhl_chain.xml` SHA-256 remained byte-identical.

## macOS Apple Silicon verification boundary (`783d8e6531e614c084494c555bb92fe5a715ad50`)

- Executed directly on `783d8e6` on Apple Silicon macOS (local APFS):
  - `scripts/process-kill-resume.sh`: PASS across all 9 crash/resume phases
    (`sourcePreRead`, `copyingData`, `destinationVerify`, `mhl`, etc.).
  - `scripts/macos-disk-full.sh`: PASS (preflight refusal before writing media
    bytes on an undersized APFS disk image).
  - Official reference ASC MHL check (`ascmitc/mhl` pinned commit
    `0fb61f1e4c7c1c3ff422449aa6f091ce0d3b7687`, `ascmhl-debug xsd-schema-check`
    and `ascmhl-debug verify`) on both single-generation and 2-generation
    multi-file ProofCat archives: PASS.
- **Explicit macOS physical-media boundary:** a new 3-disk external USB/SSD
  physical qualification run on macOS was not re-executed for `v0.4.0`. The
  macOS 13-scenario physical matrix and 24-hour soak baseline remain documented
  in [`release-evidence-v0.3.0.md`](release-evidence-v0.3.0.md) and
  [`TEST_REPORT.md`](TEST_REPORT.md); `v0.4.0` changes on macOS are covered by
  the 285 Rust tests, 9 JS tests, local APFS crash/resume + disk-full runs, and
  official `ascmhl-debug` validation above.

## Bundled native tools and SBOMs

- **macOS arm64 (`sbom/native-tools.cdx.json`):**
  - `FFmpeg 8.0.3` (LGPL-2.1-or-later): `3ba6b3874481bb7b058b3f4deb3ae0a31e7e5382395d331e6f68f26a3b8d6788`
  - `ExifTool 13.55` (Artistic-1.0-Perl): `cdb0b870870c69df57e37dfc190ede4f03316d54cc2a9c2ad7c9237df3736cd7`
  - `MediaInfo 26.05` (BSD-2-Clause): `7bc94729eac4adb12b61781f62310bb437298fca3b391db83c90897243a0d8e5`
  - `ZenLib 0.4.41` (Zlib): `41a94c40dc492136df108bca97db97efd592a26bc385429df46b662be1ccec8e`
- **Windows x64 (`sbom/native-tools-windows.cdx.json`):**
  - `FFmpeg 8.0.3` (LGPL-2.1-or-later, cross-compiled LGPL-only): `486a5989aa3e10bdcc4859bb5bb891a27ca03ef8ad78bf23da4cf31d739bd5a3`
  - `FFprobe 8.0.3` (LGPL-2.1-or-later): `691475525e4de24b56a5023bf1c58b31bb16bec4820d56cbd9997bb2cefa353d`
  - `ExifTool 13.55` (Artistic-1.0-Perl, archive SHA-256 `9fadaf5221dcb07a5d018e21c8529e257917d2fad1fdfc8e64855c4fb73293df`): `377499fc2e27f8a890714c6734440646141bd821ca4c305092bd6b6326b4ff49`
  - `MediaInfo 26.05` (BSD-2-Clause, archive SHA-256 `f7f80620ce6d14f4995f0de6f98e3ef18ad29496db01899571152ee3311229f9`): `30f2828a45a1895b033c3cd7784581033327e7b393033c55f4a03bb15cab0d89`

## Known publication boundaries

- Tauri updater signatures verify update integrity; they are not Apple
  Developer ID notarization or Windows Authenticode code signing. First-run OS
  warnings (Gatekeeper / SmartScreen) remain expected.
- Windows physical qualification on `783d8e6` used a lightweight synthetic clip
  plus directory/metadata fixtures; the 9.37 GB multi-file throughput and
  disconnect/disk-swap hardware baseline remains recorded in
  [`release-evidence-v0.3.0.md`](release-evidence-v0.3.0.md).
- On Windows under an elevated Administrator token with `SeRestorePrivilege`
  enabled, Win32 `CreateFileW(FILE_FLAG_BACKUP_SEMANTICS)` bypasses NTFS
  `DENY (WA)` ACEs by OS design; negative permission tests must run under a
  non-elevated token without `SeRestorePrivilege`.

# Release process

The normal release gates are:

1. macOS and Windows CI, clippy, frontend lint and the full fault suite;
2. ASC MHL manifest and chain validation through the pinned official reference;
3. secret scan over the complete Git history;
4. CycloneDX SBOM and third-party notices generated and made available from the
   source tree or release record;
5. LGPL-only FFmpeg build check from `docs/ffmpeg-build.md`;
6. installer/update signatures, SHA-256 checksum files, a generated
   `latest.json` updater feed and a public release record for every published
   artifact;
7. physical-media matrix and 24-hour soak recorded with their exact source
   commits.

## v0.3.0 published state (2026-07-22)

ProofCat 0.3.0 is published at
[`reynikman/proofcat` on GitHub](https://github.com/reynikman/proofcat/releases/tag/v0.3.0).
The platform artifacts were built from `8f84ccf`; their Tauri updater signatures
and SHA-256 checksum files were verified locally and again after upload. The
public release tag is `v0.3.0`; later documentation and CI-only commits on
`main` do not change artifact provenance.

The complete release decision, physical-evidence source SHA and known
publication boundaries are recorded only in
[`docs/release-evidence-v0.3.0.md`](docs/release-evidence-v0.3.0.md).

| Platform | Files that must travel together | Important boundary |
|---|---|---|
| Windows x64 | MSI, NSIS `.exe`, both `.sig`, `SHA256SUMS-windows.txt` | Tauri updater signatures are present; Authenticode is still not configured. |
| macOS Apple Silicon | `.dmg`, `.app.tar.gz`, `.app.tar.gz.sig`, `SHA256SUMS-macos.txt` | Tauri updater signature is present; the app is not Apple Developer ID signed or notarized. |

Do not publish a partial platform set or infer Apple/Authenticode code signing
from a Tauri updater signature.

The v0.3.0 release includes the updater signatures, checksum manifests and a
generated `latest.json` updater feed. It
does not claim Apple notarization, Windows Authenticode, or GitHub build
attestations as release assets. The native-tools SBOM and third-party notices
are versioned in the public source tree.

## Auto-update delivery contract

Auto-update is a release gate, not an optional convenience feature. The app
checks the configured feed at startup and, when a newer signed version is
available, offers the operator a download-and-install action. Installation is
always user-confirmed; ProofCat never silently replaces the running app.

The feed intentionally contains exactly one update package per supported
platform: the macOS `.app.tar.gz` archive and the Windows NSIS `.exe`. The DMG
and MSI remain direct-install options; their checksum and signature files are
release-integrity evidence, not entries in `latest.json`.

For every stable, non-prerelease GitHub Release:

1. the owner signs the macOS updater archive and Windows NSIS installer with
   the same Tauri updater key embedded in the app;
2. `scripts/generate-updater-manifest.mjs` refuses a signature whose key ID
   does not match that public trust root, then writes `latest.json`;
3. the `Publish updater manifest` GitHub workflow repeats the generation,
   uploads/replaces `latest.json`, fetches the public endpoint and checks that
   both platform records are present.

Do not declare a release auto-update-ready until
`/releases/latest/download/latest.json` returns the new version, its two URLs
and its two matching signatures. The private updater key never enters this
workflow or the Windows build VM.

## Release workspace policy

Develop, test and tag releases only from the canonical working checkout (never
from a removable transport drive, copied build folder or old Git bundle).
Owner-machine-only paths (local signing key directory, local release archive
and transport-drive checklists) are kept outside the public documentation in
private operational notes and excluded from Git via `.gitignore`.

## Private source, public release snapshot

Two repositories, one direction. Active development happens in the private
primary repository with full history; the public GitHub repository receives a
clean source snapshot for each release. Nothing flows the other way.

Internal operational files, private CI runner configurations, unpublished
assets and credential maps are excluded mechanically before publishing, and the
snapshot builder refuses to emit a tree if any protected path survives.

The snapshot is a plain directory, not a repository. Turning it into a publish
branch and pushing it stays a deliberate step, taken with the release.

## Reproducible source and cross-platform signing

- A release build or physical qualification starts only from a clean, committed
  worktree. The source commit must be recorded with the resulting artifacts and
  evidence. Evidence from a dirty worktree is useful diagnostic material, but
  is not release provenance and must be regenerated from the committed source.
- The canonical source checkout and the private Tauri updater key stay on the
  release owner's Mac. A Windows machine may build installers from a Git bundle
  exported from that commit, but it never receives the private updater key.
- Windows returns its installers and checksums to the owner. The owner signs
  the MSI and NSIS installer locally with the Tauri signer, verifies the
  checksum set, and publishes the resulting `.sig` beside each artifact.
  Apple notarization is separate from Tauri updater signing.

## Repeatable cross-platform runbook

1. Start from a clean, committed checkout and record the full SHA before any
   build. Export it as a Git bundle for the Windows VM; do not copy an
   uncommitted worktree.
2. On Windows, make the `src-tauri/tools-windows/` directory before ordinary
   compile/test runs. An empty directory only satisfies the Tauri resource
   path; it does **not** mean that MediaInfo, ExifTool or FFmpeg are bundled.
3. Use one Rust installation only. Put the `rustup`/Cargo proxy first in
   `PATH`, select the MSVC stable toolchain, and run `cargo clean` after a
   toolchain switch. Mixing a direct `rustc` with `rustup` causes incompatible
   crate-cache errors (`E0514`).
4. For an ordinary Windows test/build VM, run the format, clippy, workspace
   test, frontend check and lint gates. If the npm-installed Tauri executable
   is missing, stop and repair the package-manager/lockfile state; do not
   silently substitute an arbitrary global CLI.
5. Build Windows installers without the owner key, transfer the completed
   installer files to the owner Mac, then generate Tauri signatures there.
   Sign and checksum the exact files that will be published. Never transfer a
   private updater key to the VM.
6. Build the macOS DMG and updater archive on the owner Mac. Sign the updater
   archive with the same trusted key and verify both platform signatures before
   publishing.
7. Generate `latest.json` with `scripts/generate-updater-manifest.mjs` from the
   macOS updater-archive signature and the Windows NSIS signature. Upload it to
   the GitHub release and fetch the configured `/releases/latest/download/latest.json`
   endpoint before declaring auto-update ready. The release-published workflow
   repeats and verifies this step for future stable releases; a failed workflow
   leaves the release incomplete.
8. Store the full SHA, build commands, checksum files, updater-feed verification
   result, native-tools status and physical-test status in the release record.

## Known traps and release decisions

- Keep both committed JavaScript lockfiles aligned with `package.json`.
  `npm ci` and `pnpm install --frozen-lockfile` are release gates; if either
  reports a mismatch, fix and commit the lockfile in a dedicated change, then
  rebuild both platforms from the resulting commit. Do not mutate locks during
  a release build and call that artifact reproducible.
- A Tauri 2 Windows build with `--no-sign` emits installer files but not a
  signed updater archive. The supported owner-side hand-off for this release is
  to sign the MSI and NSIS installer files individually with the Tauri signer.
- Keep the Rust `tauri` crate pinned to the installed `@tauri-apps/cli` version.
  The bundler warning about a missing `__TAURI_BUNDLE_TYPE` marker is a release
  blocker: it means the updater metadata may not be patched into the installer.
- Build release binaries with `RUSTFLAGS` path remapping (`--remap-path-prefix`)
  for the Cargo home, user home and workspace root so personal build-host paths
  do not leak into distributed executables.
- `TAURI_SIGNING_PRIVATE_KEY_PATH` was not sufficient in the observed build
  environment. CI uses the protected key content variable; local owner-side
  signing uses an explicit private-key path and non-interactive password input.
  Keep both the path and the value out of documentation, shell history and VM.
- A rotated updater key changes the public trust root embedded in
  `tauri.conf.json`. Immediately make a test signature before committing the
  new public key, then rebuild every distributed platform artifact. Rotation
  does not Apple-sign or Authenticode-sign an app.
- `rustsec/audit-check@v2` needs permission to create GitHub check runs. Without
  it, the action can report no Rust vulnerabilities yet fail with `Resource not
  accessible by integration` while publishing its result. Treat that as a CI
  configuration failure, not as a passed security audit; fix the workflow
  permissions and rerun it.
- Do not accept pre-existing native-tool folders or binaries as evidence. Run
  `scripts/assemble-windows-tools.ps1` and the license checks from
  `docs/ffmpeg-build.md`; otherwise describe the package truthfully as built
  without Windows native runtime tools.
- The Windows VM uses DHCP and its QEMU guest agent can be unavailable. Discover
  the current address after boot rather than relying on a recorded IP. A Unicode
  Windows account can also make reverse `scp` unreliable; a binary stream over
  SSH is a verified fallback for a single artifact.

The authoritative procedure and the distinction between diagnostic virtual
tests and release evidence are in `docs/physical-media-qualification.md`.

The checked-in `sbom/native-tools.cdx.json` records bundled native tools. CI
generates the complete source/dependency CycloneDX SBOM. The release-readiness
workflow additionally publishes the pinned ExifTool, MediaInfo and FFmpeg
source archives with checksums and provenance.

Checkpoint schema v4 fails closed when an older unfinished job has only a
path/device key and no media fingerprint. Such a job must be restarted and
verified; it is never silently upgraded into `SAFE_TO_FORMAT` evidence.

Release credentials, signing-key locations, private hosts and infrastructure
runbooks must remain outside this repository. CI receives credentials only from
the protected repository environment.

Public release notes link to the fault matrix, benchmark protocol, guarantees
and known limitations. They do not claim that source media can be formatted
unless the recorded job verdict is `SAFE_TO_FORMAT`.

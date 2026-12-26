# ProofCat v0.3.0 — release record

This is the single status record for the v0.3.0 publication. It replaces older
readiness wording in historical reports; those reports remain evidence, not a
second status authority. The repeatable build procedure is
[`RELEASE.md`](../RELEASE.md).

## Publication outcome

**v0.3.0 is published.** The public release is
[`reynikman/proofcat v0.3.0`](https://github.com/reynikman/proofcat/releases/tag/v0.3.0).
The physical macOS/Windows matrix and the 24-hour soak passed on real media.
The final platform installer sets were rebuilt from `8f84ccf`.

The public GitHub tag `v0.3.0` resolves to `a09be124fac8c569c54bdb13fa8bc89bd97cf335`.
It is a clean public source snapshot; it does not replace the recorded artifact
build provenance. Documentation and CI-only commits may advance `main` after a
release without changing the published installers or this provenance boundary.

This decision does not claim a fact that was not recorded: the physical Windows
qualification record itself was made on `de46c76`, before later maintenance
fixes. That is a provenance boundary, not a failed physical test and not a
reason to rewrite the passed hardware result as “pending”.

Published and upload-verified: 2026-07-22.

## Final source and artifacts

| Item | Exact source | Result |
|---|---|---|
| Code gates: format, clippy, full Rust tests, frontend check and lint | `8f84ccf` | PASS — 131 core + 10 desktop tests |
| macOS Apple Silicon | `8f84ccf` | DMG and updater archive built; archive Tauri-signed; SHA-256 recorded |
| Windows x64 | `8f84ccf` | MSI and NSIS built on the Windows VM with the verified native-tool set; both returned to the owner Mac, Tauri-signed and SHA-256 checked |
| Private updater key | owner Mac only | PASS — key directory is ignored; Git contains only the public updater trust root |
| Public GitHub release | `v0.3.0` | PASS — ten assets uploaded, including `latest.json`; GitHub SHA-256 digests match the local artifacts |

The final artifacts and their `.sig` and `SHA256SUMS` files are retained outside
Git in the owner's local release archive. The Windows build log confirms both
bundle types were patched with Tauri bundle metadata; the earlier missing
`__TAURI_BUNDLE_TYPE` warning is absent.

GitHub requires unique asset names, so the published manifests are named
`SHA256SUMS-macos.txt` and `SHA256SUMS-windows.txt`. Their contents are the
platform `SHA256SUMS` files verified during the release run.

The published `latest.json` feed binds the macOS updater archive and Windows
NSIS installer to their Tauri signatures. The configured updater endpoint was
fetched after upload and returned this feed.

## Real-media qualification already completed

The following was run on real hardware, not VHDs, disk images or partitions:

- macOS Apple Silicon: 13 physical-media scenarios and a clean 24-hour soak;
- Windows x64: 9.37 GB / four real video files, exFAT source to independent
  NTFS and exFAT destinations, ending in `SAFE_TO_FORMAT`;
- cable disconnect during copy and destination read-back, followed by correct
  reconnect/resume;
- wrong physical disk at the same drive letter rejected before copying;
- a real disk-full preflight refusal before the first media byte; and
- process kill + resume in `sourcePreRead`, `copyingData`,
  `destinationVerify` and `mhl`.

The canonical Windows evidence is retained in the owner's local release archive
outside Git; the readable summary is [`TEST_REPORT.md`](TEST_REPORT.md). Its
recorded source is `de46c76`.

After that run, `713dd97` fixed MHL XML entity handling for apostrophes and
strengthened resume-space handling. Those changes have targeted regression
tests plus the complete test suite on `8f84ccf`; they did not change device
identity, disconnect, disk-swap or disk-full logic. We therefore preserve the
physical result as passed while clearly recording the source boundary.

## Known publication boundaries

- Tauri updater signatures are present. They are not Apple Developer ID
  signing/notarization and not Windows Authenticode. Users may see the normal
  Gatekeeper or SmartScreen first-run warning.
- GitHub build attestations and a complete release SBOM are not attached to the
  v0.3.0 release page. The public source includes the native-tools SBOM and
  third-party notices; the release-readiness workflow can generate attestations
  for a later rebuilt release.
- A 100 GiB physical benchmark is a follow-up; the existing throughput result
  is from the documented 10 GiB run.
- A later, exact-SHA physical re-confirmation is welcome additional provenance,
  especially for the apostrophe-path scenario. It is not represented as already
  done and is not a prerequisite for this owner-approved publication.

## Rules for any later rebuild

If source SHA or updater public key changes, rebuild and re-sign both platform
sets from that new SHA and update this record. If only physical evidence is
added, append its exact SHA, topology and logs; do not overwrite historical
evidence or claim that it ran on a different commit.

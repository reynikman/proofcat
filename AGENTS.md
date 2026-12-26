# AGENTS.md — ProofCat

ProofCat copies camera media and issues fail-closed verdicts.
Always answer in Russian. Keep paths, commands, IDs, and API names unchanged.

## Invariant

`SAFE_TO_FORMAT` is the only verdict that may tell the operator the card can be formatted.
It requires `ARCHIVE_VERIFIED`, at least two distinct physical destinations, persisted ASC MHL on every destination, a local evidence snapshot, and no unresolved warning.
Never upgrade `COPY_COMPLETE` or `ARCHIVE_VERIFIED` into `SAFE_TO_FORMAT`.

Canon: `docs/offload-guarantees.md`. Faults that must stay covered: `docs/fault-matrix.md`.
A change under `crates/offload-core` that weakens a guarantee or drops a fault test is a release blocker.

## Do not

- Do not invent a stronger verdict than the evidence supports.
- Do not commit client media, signing keys, DSNs, or tokens.
- Do not treat a green GitLab Linux pipeline as proof of Rust tests (those jobs are manual).

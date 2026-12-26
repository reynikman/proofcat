#!/usr/bin/env bash
# Positive control for the dependency-advisory gate.
#
# `cargo deny check advisories` printing "advisories ok" is only evidence if the
# very same ruleset is known to still reject a real vulnerability. Two things in
# deny.toml could quietly turn that "ok" into "sees nothing":
#
#   * the `[graph] targets` filter, which removes whole platform subtrees, and
#   * the five reviewed `[advisories] ignore` entries.
#
# Widen either one by accident and the gate keeps reporting success on a project
# that has stopped being checked. This script plants a crate carrying a known
# RUSTSEC vulnerability into a throwaway workspace, runs the project's own
# deny.toml against it, and fails if the advisory is not reported.
#
# It deliberately reuses deny.toml rather than a copy: a control that tests a
# different configuration than production proves nothing about production.

set -euo pipefail

# time 0.1.x segfaults through localtime_r; patched in 0.2.23. Classified as a
# vulnerability (CVE-2020-26235), not merely unmaintained, so it must be caught
# even though every informational advisory in this project is ignored on purpose.
readonly CANARY_CRATE=time
readonly CANARY_VERSION=0.1.45
readonly CANARY_ADVISORY=RUSTSEC-2020-0071

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
config="$repo_root/deny.toml"

if [[ ! -f "$config" ]]; then
  echo "Canary cannot run: $config not found" >&2
  exit 1
fi

workspace=$(mktemp -d)
trap 'rm -rf "$workspace"' EXIT

mkdir -p "$workspace/src"
cat >"$workspace/Cargo.toml" <<EOF
[package]
name = "advisory-canary"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
$CANARY_CRATE = "=$CANARY_VERSION"
EOF
printf 'fn main() {}\n' >"$workspace/src/main.rs"

# Resolving the lockfile is enough: cargo-deny reads Cargo.lock and never builds.
if ! cargo generate-lockfile --manifest-path "$workspace/Cargo.toml" >/dev/null 2>&1; then
  echo "Canary cannot run: failed to resolve $CANARY_CRATE $CANARY_VERSION" >&2
  exit 1
fi

# `set -e` would abort the script the moment cargo-deny returns non-zero — which
# is the outcome we are hoping for. Capture the status instead of inheriting it.
report="$workspace/report.txt"
rc=0
cargo deny --config "$config" --manifest-path "$workspace/Cargo.toml" \
  check advisories >"$report" 2>&1 || rc=$?

if [[ $rc -eq 0 ]]; then
  echo "Canary FAILED: the advisory gate accepted $CANARY_CRATE $CANARY_VERSION." >&2
  echo "  $CANARY_ADVISORY is a known vulnerability, so deny.toml has stopped" >&2
  echo "  reporting vulnerabilities. Check [graph] targets and [advisories] ignore." >&2
  exit 1
fi

if ! grep -q "$CANARY_ADVISORY" "$report"; then
  echo "Canary FAILED: cargo-deny exited $rc but never named $CANARY_ADVISORY," >&2
  echo "  so the gate went red for some other reason and the vulnerability itself" >&2
  echo "  may still be invisible. Full report:" >&2
  cat "$report" >&2
  exit 1
fi

echo "Canary OK: deny.toml still rejects $CANARY_ADVISORY ($CANARY_CRATE $CANARY_VERSION)."

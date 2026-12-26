#!/usr/bin/env sh
# Positive control for the secret-scanning gate.
#
# The whole point of .gitleaks.toml is the first line of its own comment: the
# minisign private key that signs ProofCat updates must never reach the
# repository. "no leaks found" only supports that claim if the ruleset is known
# to still fire on such a key. A broken [extend], a typo in the regex, or an
# allowlist path that grew too wide all produce a clean report on a repository
# that has stopped being scanned.
#
# So: plant a fake signing key in a throwaway directory, scan it with the
# project's own config, and fail unless the project-specific rule fires by name.
#
# Written for POSIX sh and uses `gitleaks dir` rather than `gitleaks git`, so it
# runs inside the minimal gitleaks image without needing bash or a git binary.

set -eu

RULE_ID=minisign-private-key

repo_root=$(cd "$(dirname "$0")/.." && pwd)
config="$repo_root/.gitleaks.toml"

if [ ! -f "$config" ]; then
  echo "Canary cannot run: $config not found" >&2
  exit 1
fi

workspace=$(mktemp -d)
trap 'rm -rf "$workspace"' EXIT

# Shaped like a real rsign/minisign secret key file, but the payload is filler.
# Nothing here is a usable key, and it never touches the repository.
#
# The header is split across two variables on purpose. Spelled out in one piece,
# this line would itself match `minisign-private-key`, and the real
# `gitleaks detect` over the repository would report the canary's own bait as a
# leak — the gate would fail on itself rather than on a secret. Verified: that is
# exactly what pipeline 1347 did before this change. Split, no line in this file
# matches the rule, while the file written at runtime still does.
mkdir -p "$workspace/src-tauri"
bait_head='untrusted comment: rsign encrypted '
bait_tail='secret key'
{
  printf '%s%s\n' "$bait_head" "$bait_tail"
  printf '%s\n' 'RWRTY0IyAAAAAENBTkFSWS1QQVlMT0FELU5PVC1BLVJFQUwtS0VZLUZPUi1DSQ=='
} >"$workspace/src-tauri/planted.key"

report="$workspace/report.json"

# `set -e` would abort here the instant gitleaks reports a finding — which is
# exactly the result we want. Capture the status instead of inheriting it.
rc=0
gitleaks dir "$workspace" \
  --config "$config" \
  --report-format json \
  --report-path "$report" \
  --redact \
  --exit-code 1 >"$workspace/log.txt" 2>&1 || rc=$?

if [ "$rc" -eq 0 ]; then
  echo "Canary FAILED: gitleaks accepted a planted minisign signing key." >&2
  echo "  The ruleset in .gitleaks.toml is no longer catching the one secret" >&2
  echo "  this project must never publish. Check [extend], the rule regexes," >&2
  echo "  and whether an [allowlist] path has grown too broad." >&2
  cat "$workspace/log.txt" >&2
  exit 1
fi

# Exiting non-zero is not enough on its own: gitleaks also exits non-zero when the
# config fails to parse, which would look like a working gate while detecting
# nothing. Require the project's own rule to be named in the findings.
if ! grep -q "$RULE_ID" "$report" 2>/dev/null; then
  echo "Canary FAILED: gitleaks exited $rc without reporting rule '$RULE_ID'," >&2
  echo "  so it went red for another reason and the signing-key rule may be" >&2
  echo "  inactive. Full output:" >&2
  cat "$workspace/log.txt" >&2
  exit 1
fi

echo "Canary OK: .gitleaks.toml still catches a planted minisign signing key."

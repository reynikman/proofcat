#!/bin/sh
# Fail if crates/offload-core changed without the guarantee docs.
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$root"
for doc in docs/offload-guarantees.md docs/fault-matrix.md; do
  grep -q SAFE_TO_FORMAT "$doc" || { echo "missing SAFE_TO_FORMAT in $doc" >&2; exit 1; }
done
# Diff base: on the default branch the previous tip (the whole merged change), elsewhere the
# fork point from the default branch. A missing base fails the job instead of passing it.
default=${CI_DEFAULT_BRANCH:-main}
zero=0000000000000000000000000000000000000000
before=${CI_COMMIT_BEFORE_SHA:-$zero}
if [ "${CI_COMMIT_BRANCH:-}" = "$default" ] && [ "$before" != "$zero" ] && git cat-file -e "$before^{commit}" 2>/dev/null; then
  base=$before
elif [ -n "${CI:-}" ]; then
  git fetch --quiet origin "$default"
  base=$(git merge-base HEAD FETCH_HEAD) || { echo "no merge base with $default" >&2; exit 1; }
else
  base=$(git merge-base HEAD "origin/$default") || { echo "no merge base with origin/$default" >&2; exit 1; }
fi
changed=$(git diff --name-only "$base" HEAD)
echo "offload-core docs guard: base $(git rev-parse --short "$base"), $(printf '%s\n' "$changed" | grep -c . || true) file(s) changed"
if echo "$changed" | grep -q -E '^(crates/offload-core|src-tauri/src/offload)/'; then
  echo "$changed" | grep -q '^docs/offload-guarantees.md$' || { echo "offload engine changed without docs/offload-guarantees.md" >&2; exit 1; }
  echo "$changed" | grep -q '^docs/fault-matrix.md$' || { echo "offload engine changed without docs/fault-matrix.md" >&2; exit 1; }
fi
echo "offload-core docs guard ok"

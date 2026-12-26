#!/usr/bin/env bash
# The advisory database the gate just read must actually be recent.
#
# CI caches the RustSec database between runs so the job stops re-cloning it
# every time. `cargo deny check` updates the clone on each run — verified — so
# the cache holds a fresh database rather than a frozen one.
#
# That is a property of today's cargo-deny and today's network, and neither is
# a promise. If a future version stops fetching by default, or a fetch fails
# and falls back to what is on disk, the job still prints "advisories ok" — a
# green gate reading last month's vulnerabilities. Nothing in the output would
# say so.
#
# So the age is checked rather than assumed, after the check has run.

set -euo pipefail

max_age_days=${ADVISORY_DB_MAX_AGE_DAYS:-7}
cargo_home=${CARGO_HOME:-$HOME/.cargo}
db_root="$cargo_home/advisory-dbs"

if [ ! -d "$db_root" ]; then
  echo "Advisory database not found at $db_root" >&2
  echo "  cargo-deny stores it under \$CARGO_HOME; if that moved, this check" >&2
  echo "  is looking in the wrong place and must be fixed, not skipped." >&2
  exit 1
fi

checked=0
newest_age=""
for db in "$db_root"/advisory-db-*; do
  [ -d "$db/.git" ] || continue
  checked=$((checked + 1))

  committed=$(git -C "$db" log -1 --format=%ct 2>/dev/null || echo "")
  if [ -z "$committed" ]; then
    echo "Advisory database at $db has no commits; it is not a usable clone." >&2
    exit 1
  fi

  age_days=$(( ( $(date +%s) - committed ) / 86400 ))
  echo "Advisory database $(basename "$db"): newest advisory is ${age_days}d old."
  if [ -z "$newest_age" ] || [ "$age_days" -lt "$newest_age" ]; then
    newest_age=$age_days
  fi
done

if [ "$checked" -eq 0 ]; then
  echo "No advisory database clone found under $db_root" >&2
  exit 1
fi

if [ "$newest_age" -gt "$max_age_days" ]; then
  echo "" >&2
  echo "STALE: the newest advisory in the database is ${newest_age} days old," >&2
  echo "  over the ${max_age_days}-day limit. RustSec publishes far more often" >&2
  echo "  than that, so the database did not update: the run that just passed" >&2
  echo "  was checked against old data and is not evidence." >&2
  echo "  Check that the fetch is reaching github.com/rustsec/advisory-db," >&2
  echo "  then clear the CI cache for this job." >&2
  exit 1
fi

echo "Advisory database is current (limit: ${max_age_days}d)."

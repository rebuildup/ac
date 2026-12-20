#!/usr/bin/env bash
# validate-fast.sh — worker gate: fmt, clippy, tests, 500-line cap,
# extension JS syntax. Runs on a single OS in the fast/docs-adjacent
# lanes; platform coverage is supplied by the CI matrix in the
# integration/release lanes.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test

find src -name '*.rs' -print0 |
  xargs -0 wc -l |
  awk '$2 != "total" && $1 > 500 { print; bad = 1 } END { exit bad }'

for f in src/resources/*.js; do
  node --check "$f"
done

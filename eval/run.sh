#!/bin/sh
# AC-19 corpus evaluation runner (issue #390).
#
#   eval/run.sh <results_dir> [jobs]
#
# Requires AC_CHARON pointing at the pinned Charon binary (same contract
# as `ac analyze source`). Results land as <results_dir>/<task_id>.json;
# summarize with:
#   cargo run -p ac-eval -- summarize eval/corpus-map.txt <results_dir> <label> [out_dir]
set -eu

OUT=${1:?usage: eval/run.sh <results_dir> [jobs]}
JOBS=${2:-4}
: "${AC_CHARON:?set AC_CHARON to the pinned Charon binary}"

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$ROOT"
mkdir -p "$OUT"
cargo build -q -p ac-eval
BIN=$ROOT/target/debug/ac-eval

export AC_CHARON OUT BIN
awk '{print $1}' eval/corpus-map.txt | xargs -P "$JOBS" -I{} sh -c \
  '"$BIN" run "eval/corpus/$1" "$1" "$OUT/$1.json"' _ {}
echo "wrote $OUT"

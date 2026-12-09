#!/bin/sh
# Populate a capture work dir with a real finished source analysis, then
# corrupt the recorded source hash so the TUI renders `analysis stale`
# against the persisted report (issue #457 VR06).
#
# `ac analyze` runs the same problem-first pipeline the TUI triggers:
# auto spec build, watcher generation record, daemon-side Charon run,
# and a persisted report. Only the recorded digest is then corrupted —
# analysis_run, timestamps, and the report stay real, so the stale
# surface still renders the last known conclusions.
#
# The save watcher would heal a hash mismatch within its poll interval,
# so the scenario pairs this prep with `# watch_ms: 0` — the supported
# AC_ANALYZE_WATCH_MS=0 daemon knob — keeping the stale record stable
# for the capture.
#
# Usage: prep-stale.sh <workdir>   (expects state/, fixture/, ws/)
set -eu

work=$1
ac=${AC_BIN:-ac}

export XDG_STATE_HOME="$work/state"
export XDG_RUNTIME_DIR="$work/state/run"
export AC_ATCODER_FIXTURE_DIR="$work/fixture"
export AC_ANALYZE_WATCH_MS=0
cd "$work"

# Real end-to-end analysis against the fixture: persisted spec, queued
# generation, finished Charon run, on-disk report.
( cd ws/a && "$ac" analyze >/dev/null )

# `ac join` (setup_state) already spawned a daemon with the default
# watcher interval; it would observe the corrupted hash and re-queue a
# real analysis, healing the record before the capture. Stop it before
# patching — the assert replay starts a fresh daemon from the copied
# state with AC_ANALYZE_WATCH_MS=0, so nothing heals it there either.
"$ac" daemon stop >/dev/null 2>&1 || true

# Corrupt only the recorded digest in place: every other field
# (analysis_run, analysis_state, timestamps) stays real so the TUI can
# still resolve the persisted report and render its conclusions.
state_file=ws/.ac/automation.json
[ -f "$state_file" ] || { echo "prep-stale: no automation record" >&2; exit 1; }
sed -i '' \
    -e 's/"analysis_source_hash": "[0-9a-f]*"/"analysis_source_hash": "0000000000000000000000000000000000000000000000000000000000000000"/' \
    "$state_file"
rg -q '"analysis_source_hash": "0{64}"' "$state_file" || {
    echo "prep-stale: hash patch did not apply" >&2; exit 1; }

echo "prep-stale: stale record over real report"

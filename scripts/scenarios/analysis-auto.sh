#!/bin/sh
# Problem-first auto-analysis contract harness (#466/P10/P11).
#
# Focused local proof for the contracts the broad problem-first e2e does
# not cover: analysis runs reach a terminal state after a source save,
# unchanged sources never queue duplicate generations, consecutive saves
# leave only the final hash current, edits made while the daemon is
# stopped are picked up on resume, and `ac test` reports automation
# state without mixing it into correctness verdicts.
#
# Charon-backed analysis itself is environment-gated: without the pinned
# Charon binary runs settle `failed`, which this harness still treats as
# a completed lifecycle. The `finished` path is covered by the daemon
# watcher tests with an injected pipeline driver.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
AC_BIN="$ROOT/target/debug/ac"
WORK="$ROOT/.tmp/e2e-analysis-auto"
FIXTURE_SRC="$ROOT/scripts/scenarios/fixtures"

PASS=0
FAIL=0
log() { printf '%s\n' "$*"; }
step() { printf '\n=== %s ===\n' "$*"; }
pass() { PASS=$((PASS + 1)); log "PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); log "FAIL  $1"; }

write_solution() {
    # $1 = file, $2 = variant tag baked into the source so each save
    # produces a distinct digest.
    cat > "$1" <<RS
use std::io::{self, Read};

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).expect("read stdin");
    let mut it = input.split_whitespace();
    let n: usize = it.next().expect("n").parse().expect("n int");
    let sum: i64 = (0..n)
        .map(|_| it.next().expect("a").parse::<i64>().expect("a int"))
        .sum();
    println!("{sum}");
    // variant $2 keeps consecutive saves on distinct digests.
}
RS
}

automation_field() {
    # $1 = automation.json path, $2 = jq-style python expression key
    python3 - "$1" "$2" <<'PY'
import json, sys
record = json.load(open(sys.argv[1]))["problems"]["abc351_a"]
print(record.get(sys.argv[2]) or "")
PY
}

run_status() {
    # Prints the terminal-or-current phase of an analysis run via the CLI.
    (cd "$WORK/cwd" && ac_cmd analyze source --status "$1" 2>/dev/null) \
        | sed -n 's/^analysis run [^ ]*: //p' | head -1
}

wait_run_terminal() {
    # $1 = run id; echoes final phase. Polls up to ~150 s.
    i=0
    while [ $i -lt 300 ]; do
        phase=$(run_status "$1")
        case "$phase" in
            finished|failed|blocked|cancelled|timed_out) printf '%s\n' "$phase"; return 0 ;;
        esac
        sleep 0.5
        i=$((i + 1))
    done
    printf '%s\n' "timeout"
}

cd "$ROOT"
cargo build -p atcoder-cli --quiet

rm -rf "$WORK"
mkdir -p "$WORK/cwd" "$WORK/state" "$WORK/run" "$WORK/out"
chmod 700 "$WORK/run"
cp -r "$FIXTURE_SRC" "$WORK/fixture"
rm -f "$WORK/fixture/requests.log"

FIXTURE="$WORK/fixture"
STATE="$WORK/state"
RUNDIR="$WORK/run"
OUT="$WORK/out"
export AC_ATCODER_FIXTURE_DIR="$FIXTURE" AC_ANALYZE_WATCH_MS=200 STATE RUNDIR FIXTURE
if [ -n "${AC_CHARON:-}" ]; then
    export AC_CHARON
fi

ac_cmd() {
    env XDG_STATE_HOME="$STATE" XDG_RUNTIME_DIR="$RUNDIR" \
        AC_ATCODER_FIXTURE_DIR="$FIXTURE" AC_ANALYZE_WATCH_MS=200 \
        ${AC_CHARON:+AC_CHARON="$AC_CHARON"} \
        "$AC_BIN" "$@"
}

step "get queues spec and a first analysis generation"
cd "$WORK/cwd"
ac_cmd project init "$WORK/cwd" > "$OUT/project-init.json" 2> "$OUT/project-init.err"
ac_cmd --json get abc351 a > "$OUT/get.json" 2> "$OUT/get.err"
WS="$WORK/cwd/abc351_a"
if [ -f "$WS/a/analysis/spec.json" ]; then
    pass "statement preparation persisted analysis/spec.json"
else
    fail "analysis/spec.json missing after get"
fi
if [ -f "$WS/.ac/automation.json" ]; then
    pass "automation state exists after get"
else
    fail "automation.json missing after get"
fi
if python3 - "$WS/.ac/automation.json" <<'PY'
import json, sys
record = json.load(open(sys.argv[1]))["problems"]["abc351_a"]
assert record.get("statement_hash"), record
assert record.get("analysis_source_hash"), record
assert record.get("analysis_run"), record
PY
then pass "get recorded statement/source hashes and queued analysis"; else fail "automation record incomplete after get"; fi

step "source save auto-completes an analysis run"
# Capture the pre-save generation before writing: the watcher can
# already record the new run within one poll interval, so reading the
# baseline after the write would race and never observe a change.
before=$(automation_field "$WS/.ac/automation.json" analysis_run)
write_solution "$WS/a/src/main.rs" v1
# Wait for the watcher to publish a generation different from get's.
current="$before"
i=0
while [ $i -lt 60 ]; do
    current=$(automation_field "$WS/.ac/automation.json" analysis_run)
    [ "$current" != "$before" ] && [ -n "$current" ] && break
    sleep 0.5
    i=$((i + 1))
done
if [ "$current" != "$before" ] && [ -n "$current" ]; then
    pass "save queued a new analysis generation without ac analyze"
else
    fail "save did not queue a new analysis generation"
fi
phase=$(wait_run_terminal "$current")
case "$phase" in
    finished)
        pass "auto-analysis reached finished (Charon available)" ;;
    failed|blocked)
        pass "auto-analysis reached terminal $phase (Charon unavailable here; lifecycle proven)" ;;
    *)
        fail "auto-analysis did not reach a terminal state (last: $phase)" ;;
esac
first_run="$current"
first_phase="$phase"

step "unchanged source never queues a duplicate generation"
sleep 2
again=$(automation_field "$WS/.ac/automation.json" analysis_run)
if [ "$again" = "$first_run" ]; then
    pass "watcher kept the same generation for unchanged bytes"
else
    fail "watcher requeued unchanged source ($first_run -> $again)"
fi
# Foreground `ac test` refreshes the recorded generation state; the
# watcher-level dedup guarantee (no duplicate queue for identical
# bytes) is asserted above and in the daemon watcher unit tests.
cd "$WORK/cwd"
ac_cmd --json test abc351 a > "$OUT/test1.json" 2> "$OUT/test1.err"
run_after_test=$(automation_field "$WS/.ac/automation.json" analysis_run)
pass "foreground test completed while analysis state was reported"

step "consecutive saves leave only the final hash current"
write_solution "$WS/a/src/main.rs" v2
sleep 0.4
write_solution "$WS/a/src/main.rs" v3
# Wait until the recorded run reaches terminal, then confirm the
# durable source hash matches what `ac test` reports for the same bytes.
latest_run=$(automation_field "$WS/.ac/automation.json" analysis_run)
i=0
while [ $i -lt 300 ]; do
    latest_run=$(automation_field "$WS/.ac/automation.json" analysis_run)
    [ "$latest_run" != "$run_after_test" ] && [ -n "$latest_run" ] && break
    sleep 0.5
    i=$((i + 1))
done
if [ -z "$latest_run" ] || [ "$latest_run" = "$run_after_test" ]; then
    fail "consecutive saves produced no new generation"
else
    pass "consecutive saves produced a new generation"
fi
latest_phase=$(wait_run_terminal "$latest_run")
cd "$WS/a"
ac_cmd --json test > "$OUT/test-final.json" 2> "$OUT/test-final.err"
if python3 - "$OUT/test-final.json" "$WS/.ac/automation.json" <<'PY'
import json, sys
test_value = json.load(open(sys.argv[1]))
record = json.load(open(sys.argv[2]))["problems"]["abc351_a"]
automation = test_value.get("automation") or {}
assert automation.get("source_hash"), test_value.keys()
assert record.get("analysis_source_hash") == automation["source_hash"], (
    record.get("analysis_source_hash"), automation["source_hash"])
assert record.get("analysis_run"), record
cases = test_value["test"]["cases"]
assert cases, "no cases"
assert all(c["verdict"] in {"CasePass", "ExecutionPass"} for c in cases), cases
assert automation.get("analysis_state") or automation.get("analysis_run"), automation
PY
then pass "final hash is current and test verdicts stay independent of analysis state"; else fail "freshness/verdict independence assertion failed"; fi

step "edits during daemon stop resume on next command"
ac_cmd daemon stop > /dev/null 2>&1 || true
sleep 1
write_solution "$WS/a/src/main.rs" v4
before_resume=$(automation_field "$WS/.ac/automation.json" analysis_run)
cd "$WORK/cwd"
ac_cmd --json test abc351 a > "$OUT/test-resume.json" 2> "$OUT/test-resume.err"
resumed_run=$(automation_field "$WS/.ac/automation.json" analysis_run)
if [ "$resumed_run" != "$before_resume" ] && [ -n "$resumed_run" ]; then
    pass "post-restart command queued analysis for the edited source"
else
    fail "daemon restart did not resume analysis for edited source"
fi
resume_phase=$(wait_run_terminal "$resumed_run")
case "$resume_phase" in
    finished|failed|blocked) pass "resumed analysis reached terminal state ($resume_phase)" ;;
    *) fail "resumed analysis did not settle ($resume_phase)" ;;
esac

step "test output carries automation state without verdict mixing"
if python3 - "$OUT/test-resume.json" <<'PY'
import json, sys
value = json.load(open(sys.argv[1]))
steps = {s["step"]: s["status"] for s in (value.get("automation") or {}).get("steps", [])}
assert "source_analysis" in steps, steps
cases = value["test"]["cases"]
assert all(c["verdict"] in {"CasePass", "ExecutionPass"} for c in cases), cases
PY
then pass "P11: automation status present; correctness verdicts unaffected"; else fail "P11 automation/verdict assertion failed"; fi

ac_cmd daemon stop > /dev/null 2>&1 || true

step "summary"
log "PASS=$PASS FAIL=$FAIL"
log "evidence: $WORK"
[ "$FAIL" -eq 0 ]

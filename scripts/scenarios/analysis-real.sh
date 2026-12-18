#!/bin/sh
# Real-analysis proof harness (#466/P10): unlike analysis-auto.sh, which
# treats a terminal `failed` run as lifecycle evidence when Charon is
# absent, this harness requires the pinned Charon binary and proves the
# full chain end to end:
#
#   save -> watcher generation -> daemon run -> finished -> real report
#
# It then verifies, against bytes recomputed independently of ac:
#   - the finished run's report carries the extraction provenance of the
#     pinned Charon/toolchain and a snapshot digest equal to the current
#     problem bytes (result freshness for the final save),
#   - automation's recorded source hash equals the recomputed digest,
#   - a foreground `ac test` measured during an in-flight analysis stays
#     within a generous bound of the idle baseline (performance
#     non-interference) and still reports clean verdicts.
#
# Self-skips (exit 0) when no Charon binary resolves, matching the
# ac-llbc-extract e2e convention: set AC_CHARON=/path/to/charon or have
# `charon` on PATH. CI without Charon simply skips.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
AC_BIN="$ROOT/target/debug/ac"
WORK="$ROOT/.tmp/e2e-analysis-real"
FIXTURE_SRC="$ROOT/scripts/scenarios/fixtures"

PASS=0
FAIL=0
log() { printf '%s\n' "$*"; }
step() { printf '\n=== %s ===\n' "$*"; }
pass() { PASS=$((PASS + 1)); log "PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); log "FAIL  $1"; }

now_ms() { python3 -c 'import time; print(int(time.time() * 1000))'; }

# Digest recomputation, mirroring crates/ac/src/execution/auto_prepare.rs
# `source_digest` and crates/ac-llbc-extract/src/snapshot.rs `digest`.
# Prints "<source_digest>\t<snapshot_digest>" for the problem dir.
compute_digests() {
    python3 - "$1" <<'PY'
import hashlib, os, sys

root = sys.argv[1]
EXCLUDED_DIRS = {"target", "analysis", "testcases"}

# source_digest: Cargo.toml at root + every file under src/, all sorted
# by path components, hashed as rel + NUL + bytes + NUL.
entries = []
manifest = os.path.join(root, "Cargo.toml")
if os.path.isfile(manifest):
    entries.append(("Cargo.toml", manifest))
src = os.path.join(root, "src")
if os.path.isdir(src):
    for dirpath, _dirnames, filenames in os.walk(src):
        for name in filenames:
            path = os.path.join(dirpath, name)
            rel = os.path.relpath(path, root).replace(os.sep, "/")
            entries.append((rel, path))
entries.sort(key=lambda item: item[0].split("/"))
h = hashlib.sha256()
for rel, path in entries:
    h.update(rel.encode())
    h.update(b"\0")
    with open(path, "rb") as fh:
        h.update(fh.read())
    h.update(b"\0")
source_digest = h.hexdigest()

# snapshot digest: *.rs / Cargo.toml / Cargo.lock / build.rs anywhere
# except excluded and dot directories; hashed as
# path + NUL + len(u64 LE) + bytes + NUL over sorted paths.
snap = []
for dirpath, dirnames, filenames in os.walk(root):
    dirnames[:] = sorted(
        d for d in dirnames if d not in EXCLUDED_DIRS and not d.startswith(".")
    )
    for name in filenames:
        if name in ("Cargo.toml", "Cargo.lock", "build.rs") or name.endswith(".rs"):
            path = os.path.join(dirpath, name)
            rel = os.path.relpath(path, root).replace(os.sep, "/")
            snap.append((rel, path))
snap.sort(key=lambda item: item[0])
h = hashlib.sha256()
for rel, path in snap:
    data = open(path, "rb").read()
    h.update(rel.encode())
    h.update(b"\0")
    h.update(len(data).to_bytes(8, "little"))
    h.update(data)
    h.update(b"\0")
print(f"{source_digest}\t{h.hexdigest()}")
PY
}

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
    // variant $2 keeps consecutive saves on distinct digests.
    println!("{sum}");
}
RS
}

automation_field() {
    python3 - "$1" "$2" <<'PY'
import json, sys
record = json.load(open(sys.argv[1]))["problems"]["abc351_a"]
print(record.get(sys.argv[2]) or "")
PY
}

run_status() {
    (cd "$WORK/cwd" && ac_cmd analyze source --status "$1" 2>/dev/null) \
        | sed -n 's/^analysis run [^ ]*: //p' | head -1
}

wait_run_terminal() {
    # $1 = run id; echoes final phase. Real Charon runs can take minutes
    # on a cold sysroot, so poll up to ~5 minutes.
    i=0
    while [ $i -lt 600 ]; do
        phase=$(run_status "$1")
        case "$phase" in
            finished|failed|blocked|cancelled|timed_out) printf '%s\n' "$phase"; return 0 ;;
        esac
        sleep 0.5
        i=$((i + 1))
    done
    printf '%s\n' "timeout"
}

# Resolve the Charon binary the same way the extractor does:
# AC_CHARON (file or directory) then PATH.
resolve_charon() {
    if [ -n "${AC_CHARON:-}" ]; then
        if [ -f "$AC_CHARON" ]; then
            printf '%s\n' "$AC_CHARON"
        elif [ -f "$AC_CHARON/charon" ]; then
            printf '%s\n' "$AC_CHARON/charon"
        fi
        return 0
    fi
    command -v charon 2>/dev/null || true
}

CHARON_BIN=$(resolve_charon)
if [ -z "$CHARON_BIN" ] || [ ! -x "$CHARON_BIN" ]; then
    log "SKIP  no Charon binary (set AC_CHARON=/path/to/charon); real-analysis proof not run"
    exit 0
fi
CHARON_VERSION_OUT=$("$CHARON_BIN" version | head -1 | tr -d '\r')
CHARON_TOOLCHAIN_OUT=$("$CHARON_BIN" toolchain-version | head -1 | tr -d '\r')
log "charon: $CHARON_BIN ($CHARON_VERSION_OUT / $CHARON_TOOLCHAIN_OUT)"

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
export AC_CHARON="$CHARON_BIN"

ac_cmd() {
    env XDG_STATE_HOME="$STATE" XDG_RUNTIME_DIR="$RUNDIR" \
        AC_ATCODER_FIXTURE_DIR="$FIXTURE" AC_ANALYZE_WATCH_MS=200 \
        AC_CHARON="$CHARON_BIN" \
        "$AC_BIN" "$@"
}

PROBLEM_DIR="$WORK/cwd/abc351_a/a"
AUTOMATION="$WORK/cwd/abc351_a/.ac/automation.json"
REPORT_DIR="$STATE/ac/analyze-reports"

step "get queues spec and a template analysis generation"
cd "$WORK/cwd"
ac_cmd project init "$WORK/cwd" > "$OUT/project-init.json" 2> "$OUT/project-init.err"
ac_cmd --json get abc351 a > "$OUT/get.json" 2> "$OUT/get.err"
initial_run=$(automation_field "$AUTOMATION" analysis_run)
if [ -z "$initial_run" ]; then
    fail "get did not queue an analysis generation"
    ac_cmd daemon stop > /dev/null 2>&1 || true
    exit 1
fi
pass "get queued analysis generation $initial_run"
initial_phase=$(wait_run_terminal "$initial_run")
log "template-source analysis settled: $initial_phase"

step "idle baseline: foreground test wall time"
t0=$(now_ms)
( cd "$PROBLEM_DIR" && ac_cmd --json test > "$OUT/test-baseline.json" 2>"$OUT/test-baseline.err" )
t1=$(now_ms)
T_BASE=$((t1 - t0))
log "baseline ac test: ${T_BASE} ms"

step "save drives a real Charon analysis while test runs"
before="$initial_run"
write_solution "$PROBLEM_DIR/src/main.rs" v1
i=0
current=""
while [ $i -lt 600 ]; do
    current=$(automation_field "$AUTOMATION" analysis_run)
    [ -n "$current" ] && [ "$current" != "$before" ] && break
    sleep 0.5
    i=$((i + 1))
done
if [ -z "$current" ] || [ "$current" = "$before" ]; then
    fail "save did not queue an analysis generation"
else
    pass "save queued analysis generation $current"
fi
# Foreground test while the real analysis is in flight.
phase_now=$(run_status "$current")
t2=$(now_ms)
( cd "$PROBLEM_DIR" && ac_cmd --json test > "$OUT/test-during.json" 2>"$OUT/test-during.err" )
t3=$(now_ms)
T_DURING=$((t3 - t2))
phase_after=$(run_status "$current")
log "analysis phase during test: $phase_now -> $phase_after; ac test: ${T_DURING} ms (baseline ${T_BASE} ms)"
phase=$(wait_run_terminal "$current")
if [ "$phase" = "finished" ]; then
    pass "real analysis reached finished with Charon"
else
    fail "real analysis did not finish (phase: $phase)"
fi

step "report provenance, snapshot digest, and automation freshness"
REPORT_JSON=""
if [ -f "$REPORT_DIR/$current.json" ]; then
    REPORT_JSON="$REPORT_DIR/$current.json"
else
    # Fall back to the CLI status read path, which reassembles paged
    # reports into status.report.
    ( cd "$WORK/cwd" && ac_cmd --json analyze source --status "$current" \
        > "$OUT/status-$current.json" 2>"$OUT/status-$current.err" ) || true
    REPORT_JSON="$OUT/status-$current.json"
fi
read -r EXPECTED_SOURCE EXPECTED_SNAPSHOT <<EOF
$(compute_digests "$PROBLEM_DIR")
EOF
if python3 - "$REPORT_JSON" "$EXPECTED_SOURCE" "$EXPECTED_SNAPSHOT" \
    "$CHARON_VERSION_OUT" "$CHARON_TOOLCHAIN_OUT" "$AUTOMATION" "$current" <<'PY'
import json, sys

report_path, expected_source, expected_snapshot, charon_v, charon_tc, automation_path, run_id = sys.argv[1:8]
raw = json.load(open(report_path))
report = raw.get("report", raw)
ex = report["extraction"]
assert ex["snapshot_digest"] == expected_snapshot, (
    "report snapshot_digest != current bytes",
    ex["snapshot_digest"], expected_snapshot)
assert ex["charon_version"].strip() == charon_v.strip(), (
    ex["charon_version"], charon_v)
assert ex["toolchain_version"].strip() == charon_tc.strip(), (
    ex["toolchain_version"], charon_tc)
assert ex["functions_lowered"] > 0, ex
assert report.get("io_summaries") or report.get("bounds") or report.get("binding"), (
    "report carries no analysis payload")
record = json.load(open(automation_path))["problems"]["abc351_a"]
assert record.get("analysis_source_hash") == expected_source, (
    record.get("analysis_source_hash"), expected_source)
assert record.get("analysis_run") == run_id, record.get("analysis_run")
PY
then
    pass "report provenance + snapshot digest + automation hash match current bytes"
else
    fail "report/freshness assertion failed (see $REPORT_JSON)"
fi

step "final save: result freshness of the last write"
before2=$(automation_field "$AUTOMATION" analysis_run)
write_solution "$PROBLEM_DIR/src/main.rs" v2
i=0
current2=""
while [ $i -lt 600 ]; do
    current2=$(automation_field "$AUTOMATION" analysis_run)
    [ -n "$current2" ] && [ "$current2" != "$before2" ] && break
    sleep 0.5
    i=$((i + 1))
done
if [ -z "$current2" ] || [ "$current2" = "$before2" ]; then
    fail "final save produced no new generation"
else
    pass "final save queued generation $current2"
fi
phase2=$(wait_run_terminal "$current2")
if [ "$phase2" = "finished" ]; then
    pass "final-save analysis reached finished"
else
    fail "final-save analysis did not finish (phase: $phase2)"
fi
REPORT2_JSON=""
if [ -f "$REPORT_DIR/$current2.json" ]; then
    REPORT2_JSON="$REPORT_DIR/$current2.json"
else
    ( cd "$WORK/cwd" && ac_cmd --json analyze source --status "$current2" \
        > "$OUT/status-$current2.json" 2>"$OUT/status-$current2.err" ) || true
    REPORT2_JSON="$OUT/status-$current2.json"
fi
read -r EXPECTED_SOURCE2 EXPECTED_SNAPSHOT2 <<EOF
$(compute_digests "$PROBLEM_DIR")
EOF
if python3 - "$REPORT2_JSON" "$EXPECTED_SOURCE2" "$EXPECTED_SNAPSHOT2" "$AUTOMATION" "$current2" <<'PY'
import json, sys

report_path, expected_source, expected_snapshot, automation_path, run_id = sys.argv[1:6]
raw = json.load(open(report_path))
report = raw.get("report", raw)
assert report["extraction"]["snapshot_digest"] == expected_snapshot, (
    report["extraction"]["snapshot_digest"], expected_snapshot)
record = json.load(open(automation_path))["problems"]["abc351_a"]
assert record.get("analysis_source_hash") == expected_source, (
    record.get("analysis_source_hash"), expected_source)
assert record.get("analysis_run") == run_id, record.get("analysis_run")
PY
then
    pass "final-save report snapshot digest and automation hash are fresh"
else
    fail "final-save freshness assertion failed (see $REPORT2_JSON)"
fi

step "performance non-interference bound"
# Generous bound: catch gross interference (analysis starving the
# foreground path), not scheduler jitter. The measured pair is the
# evidence; the assertion only fails on an order-of-magnitude stall.
LIMIT=$((T_BASE * 4 + 20000))
if [ "$T_DURING" -le "$LIMIT" ]; then
    pass "foreground test during analysis within bound (${T_DURING}ms <= ${LIMIT}ms)"
else
    fail "foreground test during analysis exceeded bound (${T_DURING}ms > ${LIMIT}ms)"
fi
if python3 - "$OUT/test-during.json" <<'PY'
import json, sys
value = json.load(open(sys.argv[1]))
cases = value["test"]["cases"]
assert cases, "no cases"
assert all(c["verdict"] in {"CasePass", "ExecutionPass"} for c in cases), cases
PY
then
    pass "P11: verdicts clean while real analysis ran"
else
    fail "during-analysis test verdicts not clean"
fi

ac_cmd daemon stop > /dev/null 2>&1 || true

step "summary"
log "PASS=$PASS FAIL=$FAIL"
log "timing evidence: baseline=${T_BASE}ms during=${T_DURING}ms"
log "evidence: $WORK"
[ "$FAIL" -eq 0 ]

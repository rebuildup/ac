#!/bin/sh
# Problem-first CLI acceptance harness (#466/P09-P11).
#
# Runs the real `ac` binary against the scripted AtCoder transport. It
# covers arbitrary-cwd target resolution, single-problem preparation,
# automatic sample/spec/case preparation, save-triggered source analysis,
# workspace-less public show, and one-confirm fixture submission. No real
# atcoder.jp traffic or submission is made.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
AC_BIN="$ROOT/target/debug/ac"
WORK="$ROOT/.tmp/e2e-problem-first"
FIXTURE_SRC="$ROOT/scripts/scenarios/fixtures"

PASS=0
FAIL=0
log() { printf '%s\n' "$*"; }
step() { printf '\n=== %s ===\n' "$*"; }
pass() { PASS=$((PASS + 1)); log "PASS  $1"; }
fail() { FAIL=$((FAIL + 1)); log "FAIL  $1"; }
check_file() {
    if [ -f "$2" ]; then pass "$1"; else fail "$1 (missing: $2)"; fi
}

write_solution() {
    cat > "$1" <<'RS'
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
}
RS
}


write_contest_schedule() {
    start=$(TZ=Asia/Tokyo date +"%Y-%m-%d 00:00:00+0900")
    cat > "$1/catalog/contests.html" <<HTML
<!doctype html>
<html><body>
<table class="table table-striped table-bordered">
<tbody>
<tr>
<td><a href="/contests/abc351">Fixture Contest 351</a></td>
<td>$start</td>
<td>7 days</td>
<td>Rated (Div. 1)</td>
</tr>
</tbody>
</table>
</body></html>
HTML
}

write_dynamic_fixtures() {
    fixture_dir=$1
    source=$2
    size=$(wc -c < "$source" | tr -d ' ')
    now=$(TZ=Asia/Tokyo date +"%Y-%m-%d %H:%M:%S+0900")
    cat > "$fixture_dir/entries/submissions_me.html" <<HTML
<!doctype html>
<html><body>
<table class="table table-striped">
<tbody>
<tr>
<td>$now</td>
<td><a href="/contests/abc351/tasks/abc351_a">A - Sum</a></td>
<td><a href="/users/me">me</a></td>
<td>Rust</td>
<td>-</td>
<td>${size} Byte</td>
<td>AC</td>
<td>10 ms</td>
<td>100 KB</td>
<td><a href="/contests/abc351/submissions/987654">Details</a></td>
</tr>
</tbody>
</table>
</body></html>
HTML
    {
        printf '%s\n' '<!doctype html><html><body><h1>Submission #987654</h1>'
        printf '%s' '<pre id="submission-code">'
        perl -pe 's/&/&amp;/g; s/</&lt;/g; s/>/&gt;/g' "$source"
        printf '%s\n' '</pre></body></html>'
    } > "$fixture_dir/entries/submission_detail.html"
}

cd "$ROOT"
cargo build -p atcoder-cli --quiet

rm -rf "$WORK"
mkdir -p "$WORK/cwd" "$WORK/state" "$WORK/run" "$WORK/out"
chmod 700 "$WORK/run"
cp -r "$FIXTURE_SRC" "$WORK/fixture"
write_contest_schedule "$WORK/fixture"
rm -f "$WORK/fixture/requests.log"

FIXTURE="$WORK/fixture"
STATE="$WORK/state"
RUNDIR="$WORK/run"
OUT="$WORK/out"
"$AC_BIN" project init "$WORK" > "$OUT/project-init.txt" 2>&1 || {
    log "FAIL  ac project init failed"; cat "$OUT/project-init.txt" >&2; exit 1; }
export AC_ATCODER_FIXTURE_DIR="$FIXTURE" AC_ANALYZE_WATCH_MS=200 STATE RUNDIR FIXTURE
if [ -n "${AC_CHARON:-}" ]; then
    export AC_CHARON
fi

ac_cmd() {
    env XDG_STATE_HOME="$STATE" XDG_RUNTIME_DIR="$RUNDIR" \
        AC_ATCODER_FIXTURE_DIR="$FIXTURE" AC_ANALYZE_WATCH_MS=200 \
        ${AC_CHARON:+AC_CHARON="$AC_CHARON"} \
        "$AC_BIN" --project "$WORK" "$@"
}

step "get one problem from arbitrary cwd"
cd "$WORK/cwd"
ac_cmd --json get abc351 a > "$OUT/get.json" 2> "$OUT/get.err"
WS="$WORK/cwd/abc351_a"
check_file "single-problem workspace metadata" "$WS/.ac/workspace.json"
check_file "problem a source scaffold" "$WS/a/src/main.rs"
if [ ! -e "$WS/b" ]; then
    pass "get does not materialize unrelated contest problems"
else
    fail "get materialized unrelated problem b"
fi
if python3 - "$OUT/get.json" <<'PY'
import json, sys
value = json.load(open(sys.argv[1], encoding="utf-8"))
steps = {step["step"]: step["status"] for step in value["automation"]["steps"]}
assert steps.get("samples") == "ran", steps
assert steps.get("spec") == "ran", steps
assert steps.get("cases") == "ran", steps
assert steps.get("system_cases") in {"written", "not_found", "failed"}, steps
assert steps.get("source_analysis") in {"queued", "running", "finished", "failed"}, steps
assert value["automation"]["statement_hash"], value["automation"]
PY
then pass "get automatically prepares samples, spec, cases, and analysis"; else fail "automatic preparation assertion failed"; fi

step "external-editor save triggers a new analysis generation"
before=$(python3 - "$WS/.ac/automation.json" <<'PY'
import json, sys
record = json.load(open(sys.argv[1], encoding="utf-8"))["problems"]["abc351_a"]
print(record.get("analysis_run") or "none")
PY
)
write_solution "$WS/a/src/main.rs"
after="$before"
for _ in $(seq 1 50); do
    after=$(python3 - "$WS/.ac/automation.json" <<'PY'
import json, sys
record = json.load(open(sys.argv[1], encoding="utf-8"))["problems"]["abc351_a"]
print(record.get("analysis_run") or "none")
PY
)
    [ "$after" != "$before" ] && break
    sleep 0.2
done
if [ "$before" != "$after" ]; then
    pass "source save enqueued a new analysis generation without ac analyze"
else
    fail "source save did not change the analysis generation within 10 seconds ($before)"
fi

step "test target resolution and automatic cases"
cd "$WORK/cwd"
ac_cmd --json test abc351 a > "$OUT/test-qualified.json" 2> "$OUT/test-qualified.err"
cd "$WS"
ac_cmd --json test a > "$OUT/test-root-label.json" 2> "$OUT/test-root-label.err"
cd "$WS/a"
ac_cmd --json test > "$OUT/test-bare.json" 2> "$OUT/test-bare.err"
if python3 - "$OUT" <<'PY'
import json, pathlib, sys
out = pathlib.Path(sys.argv[1])
for name in ["test-qualified.json", "test-root-label.json", "test-bare.json"]:
    value = json.loads((out / name).read_text(encoding="utf-8"))
    cases = value["test"]["cases"]
    assert len(cases) >= 7, (name, len(cases))
    assert all(case["verdict"] in {"CasePass", "ExecutionPass"} for case in cases), (name, cases)
    assert any(case["kind"] == "sample" for case in cases), name
    assert any(case["kind"] == "generated" for case in cases), name
    steps = {step["step"]: step["status"] for step in value["automation"]["steps"]}
    assert steps.get("spec") in {"cached", "ran"}, (name, steps)
    assert steps.get("cases") in {"cached", "ran"}, (name, steps)
    assert steps.get("system_cases") in {"cached", "written", "not_found", "failed"}, (name, steps)
    assert "source_analysis" in steps, (name, steps)
PY
then pass "qualified/root-label/bare tests use the same binding and automatic cases"; else fail "test acceptance assertions failed"; fi

cd "$WORK/cwd"
ac_cmd --json cases abc351 a > "$OUT/cases.json" 2> "$OUT/cases.err"
if python3 - "$OUT/cases.json" <<'PY'
import json, sys
value = json.load(open(sys.argv[1], encoding="utf-8"))
cases = value["cases"]
assert len(cases) >= 7, cases
assert {case["kind"] for case in cases} >= {"sample", "generated"}, cases
PY
then pass "cases exposes generated/sample provenance"; else fail "cases provenance assertion failed"; fi

step "public show does not create a workspace"
mkdir -p "$WORK/public-cwd" "$WORK/public-state" "$WORK/public-run" "$WORK/public-project"
chmod 700 "$WORK/public-run"
"$AC_BIN" project init "$WORK/public-project" > /dev/null 2>&1
cd "$WORK/public-cwd"
env XDG_STATE_HOME="$WORK/public-state" XDG_RUNTIME_DIR="$WORK/public-run" \
    AC_ATCODER_FIXTURE_DIR="$FIXTURE" \
    "$AC_BIN" --project "$WORK/public-project" --json show abc351 a > "$OUT/show-public.json" 2> "$OUT/show-public.err"
if [ ! -e "$WORK/public-cwd/.ac" ] && [ ! -e "$WORK/public-cwd/abc351_a" ]; then
    pass "show leaves the cwd without workspace state"
else
    fail "show created workspace state in cwd"
fi
if python3 - "$OUT/show-public.json" <<'PY'
import json, sys
value = json.load(open(sys.argv[1], encoding="utf-8"))
assert value["problem"] == "abc351_a", value
assert value.get("public") is True, value
assert value["statements"], value
PY
then pass "qualified public problem statement is readable without preparation"; else fail "public show assertion failed"; fi

step "one-confirm fixture submission"
printf 'e2e-fixture-session\n' | ac_cmd --json auth import > "$OUT/auth_import.json" 2> "$OUT/auth_import.err"
write_dynamic_fixtures "$FIXTURE" "$WS/a/src/main.rs"
cd "$WS/a"
IS_WINDOWS=0
case "$(uname -s 2>/dev/null)" in MINGW*|MSYS*|CYGWIN*|Windows*) IS_WINDOWS=1;; esac
if [ "$IS_WINDOWS" = 1 ]; then
    ac_cmd --json submit preview > "$OUT/submit-preview.json" 2> "$OUT/submit-preview.err"
    ac_cmd --json submit send > "$OUT/submit-send.json" 2> "$OUT/submit-send.err"
    if [ -s "$OUT/submit-send.json" ]; then
        pass "bare submit completed after explicit preview+send"
    else
        fail "submit preview/send failed"; cat "$OUT/submit-send.err" >&2
    fi
else
if python3 - "$AC_BIN" "$OUT/submit-pty.log" <<'PY'
import os, pty, select, subprocess, sys, time
ac, log_path = sys.argv[1:3]
env = os.environ.copy()
env.update({
    "XDG_STATE_HOME": os.environ["STATE"],
    "XDG_RUNTIME_DIR": os.environ["RUNDIR"],
    "AC_ATCODER_FIXTURE_DIR": os.environ["FIXTURE"],
    "AC_ANALYZE_WATCH_MS": "200",
})
master, slave = pty.openpty()
proc = subprocess.Popen([ac, "submit"], stdin=slave, stdout=slave, stderr=slave,
                        cwd=os.getcwd(), env=env, close_fds=True)
os.close(slave)
output = bytearray()
sent = False
deadline = time.time() + 45
while time.time() < deadline:
    if proc.poll() is not None and not select.select([master], [], [], 0)[0]:
        break
    ready, _, _ = select.select([master], [], [], 0.2)
    if ready:
        try:
            chunk = os.read(master, 4096)
        except OSError:
            break
        if not chunk:
            break
        output.extend(chunk)
        if (not sent) and b"[y/N]" in output:
            os.write(master, b"y\n")
            sent = True
    if proc.poll() is not None and not ready:
        break
if proc.poll() is None:
    proc.kill()
    proc.wait()
os.close(master)
open(log_path, "wb").write(output)
if not sent:
    print("submit confirmation prompt was not reached", file=sys.stderr)
    sys.exit(1)
sys.exit(proc.returncode or 0)
PY
then pass "bare submit completed after one explicit confirmation"; else fail "bare submit pty flow failed"; fi
fi
posts=$(grep -c '^>>> POST https://atcoder.jp/contests/abc351/submit$' "$FIXTURE/requests.log" 2>/dev/null || true)
if [ "$posts" = "1" ]; then
    pass "exactly one fixture POST occurred after confirmation"
else
    fail "unexpected fixture submit POST count: $posts"
fi

ac_cmd daemon stop > /dev/null 2>&1 || true
env XDG_STATE_HOME="$WORK/public-state" XDG_RUNTIME_DIR="$WORK/public-run"     AC_ATCODER_FIXTURE_DIR="$FIXTURE" "$AC_BIN" --project "$WORK/public-project" daemon stop > /dev/null 2>&1 || true

step "summary"
log "PASS=$PASS FAIL=$FAIL"
log "evidence: $WORK"
[ "$FAIL" -eq 0 ]

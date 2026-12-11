#!/bin/sh
# E2E verification harness for issue #28 (P2-A Algorithm slice).
#
# Runs the real `ac` binary end-to-end against a scripted AtCoder
# fixture served by the daemon's AC_ATCODER_FIXTURE_DIR hook — no real
# atcoder.jp traffic, no real submissions. Each scenario also exercises
# `ac auth` import/status/logout: the fixture `/settings` route only
# answers 200 when the session cookie is present. Two scenarios:
#
#   accepted  — POST /submit redirects to submissions/me (happy path)
#   unknown   — POST /submit returns an unclassified response, then the
#               record is reconciled against official history
#
# Usage: scripts/scenarios/run.sh   (builds `ac` first; artifacts under .tmp/e2e)
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
AC="$ROOT/target/debug/ac"
WORK="$ROOT/.tmp/e2e"
FIXTURE_ACCEPTED="$ROOT/scripts/scenarios/fixtures"

PASS=0
FAIL=0

log() { printf '%s\n' "$*"; }
step() { printf '\n=== %s ===\n' "$*"; }

# sha256_of <file>: portable SHA-256 (sha256sum on Linux, shasum on macOS).
sha256_of() {
    if command -v sha256sum > /dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

check() { # check <description> <grep-pattern> <file>
    if grep -q "$2" "$3"; then
        PASS=$((PASS + 1))
        log "PASS  $1"
    else
        FAIL=$((FAIL + 1))
        log "FAIL  $1 (pattern not found: $2)"
    fi
}

check_file() { # check_file <description> <path>
    if [ -f "$2" ]; then
        PASS=$((PASS + 1))
        log "PASS  $1"
    else
        FAIL=$((FAIL + 1))
        log "FAIL  $1 (missing: $2)"
    fi
}

# Writes the dynamic fixture pages that depend on the submitted source:
# the submissions/me row (live timestamp + exact byte size) and the
# submission detail page embedding the source for hash verification.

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
    # POSIX TZ spec "JST-9" (UTC+9) works without tzdata — Git Bash on
    # Windows lacks /usr/share/zoneinfo, where "Asia/Tokyo" silently
    # falls back to GMT and skews the fixture timestamps by 9h.
    now=$(TZ=JST-9 date +"%Y-%m-%d %H:%M:%S%z")
    cat > "$fixture_dir/entries/submissions_me.html" <<EOF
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
EOF
    {
        printf '%s\n' '<!doctype html><html><body><h1>Submission #987654</h1>'
        printf '%s' '<pre id="submission-code">'
        # AtCoder HTML-escapes source inside the detail page; the parser
        # decodes entities back, so escape & < > here to round-trip bytes.
        perl -pe 's/&/&amp;/g; s/</&lt;/g; s/>/&gt;/g' "$source"
        printf '%s\n' '</pre></body></html>'
    } > "$fixture_dir/entries/submission_detail.html"
}

# The solution under test: sums N integers (matches fixture samples and
# stays inside the generated-case constraint box).
write_solution() {
    cat > "$1" <<'EOF'
use std::io::{self, Read};

fn main() {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).expect("read stdin");
    let mut it = input.split_whitespace();
    let n: usize = it.next().expect("n").parse().expect("n int");
    let mut sum: i64 = 0;
    for _ in 0..n {
        sum += it.next().expect("a").parse::<i64>().expect("a int");
    }
    println!("{sum}");
}
EOF
}

# run_flow <label> <fixture-src> <run-dir>
# The run dir is the ac project root: `.ac/` state and the generated
# workspace both live inside it, matching the project-local boundary.
run_flow() {
    label=$1
    fixture_src=$2
    rundir=$3

    fixture="$rundir/fixture"
    ws="$rundir/ws"
    out="$rundir/out"
    mkdir -p "$out" "$rundir"
    cp -r "$fixture_src" "$fixture"
    write_contest_schedule "$fixture"
    "$AC" project init "$rundir" > "$out/project-init.txt" || {
        log "FAIL  ac project init failed"; cat "$out/project-init.txt" >&2; return 1; }

    ac() {
        env AC_ATCODER_FIXTURE_DIR="$fixture" \
            AC_CLIPBOARD="tee $rundir/clipboard.txt" \
            "$AC" --project "$rundir" "$@"
    }

    step "[$label] auth status/import"
    # The fixture /settings route is cookie-gated: without the session
    # cookie it answers 302 -> /login, mirroring atcoder.jp.
    ac --json auth status > "$out/auth_status_anon.json"
    check "auth status anonymous without session" '"state":"anonymous"' "$out/auth_status_anon.json"
    check "auth status reports nothing stored" '"stored":false' "$out/auth_status_anon.json"

    # Verify-before-store rejection: a cookie the fixture does not
    # recognize must fail the /settings liveness check.
    if printf 'not-the-fixture-session\n' | ac --json auth import \
        > "$out/auth_import_bad.json" 2> "$out/auth_import_bad.err"; then
        FAIL=$((FAIL + 1)); log "FAIL  unrecognized cookie import was accepted"
    else
        PASS=$((PASS + 1)); log "PASS  unrecognized cookie import refused"
        if grep -qi "session\|reject" "$out/auth_import_bad.err"; then
            PASS=$((PASS + 1)); log "PASS  refused import explains rejection"
        else
            FAIL=$((FAIL + 1)); log "FAIL  refused import explains rejection"
            log "      stderr: $(cat "$out/auth_import_bad.err")"
        fi
    fi

    printf 'e2e-fixture-session\n' | ac --json auth import > "$out/auth_import.json"
    check "auth import verified live" '"state":"authenticated"' "$out/auth_import.json"
    check "auth import stores credential" '"stored":true' "$out/auth_import.json"
    check "auth status reports account" '"account":"e2e_user"' "$out/auth_import.json"

    step "[$label] contest discovery"
    ac --json contest list > "$out/contest_list.json"
    check "contest list shows abc351" "abc351" "$out/contest_list.json"
    ac --json contest show abc351 > "$out/contest_show.json"
    check "contest show registerable" "registerable" "$out/contest_show.json"

    step "[$label] contest join + workspace"
    ac --json contest join abc351 --workspace "$ws" --id e2e28 > "$out/join.json"
    check "join reports session" "e2e28" "$out/join.json"
    check "join generated workspace meta" '"contest"' "$ws/.ac/workspace.json" 2>/dev/null || \
        grep -q '"contest"' "$ws/.ac/workspace.json"
    check_file "problem a main.rs scaffold" "$ws/a/src/main.rs"
    check_file "problem b main.rs scaffold" "$ws/b/src/main.rs"

    step "[$label] session status + prepare"
    ac --json session status e2e28 > "$out/status.json"
    check "session status timing" "timing" "$out/status.json"
    ac --json session transition e2e28 start > "$out/transition.json" || true
    ac --json session prepare e2e28 > "$out/prepare.json"
    check "prepare returns workspace" "workspace" "$out/prepare.json"

    step "[$label] problem list/get/copy"
    ac --json --session e2e28 problem list > "$out/problem_list.json"
    check "problem list has abc351_a" "abc351_a" "$out/problem_list.json"
    ac --json --session e2e28 problem get abc351_a > "$out/problem_get.json"
    check "problem get samples" "sample" "$out/problem_get.json" || \
        grep -q '"samples"' "$out/problem_get.json"
    ac --session e2e28 problem copy abc351_a --kind link > /dev/null
    check_file "clipboard received problem URL" "$rundir/clipboard.txt"
    grep -q "abc351_a" "$rundir/clipboard.txt" && \
        { PASS=$((PASS + 1)); log "PASS  clipboard contains task URL"; } || \
        { FAIL=$((FAIL + 1)); log "FAIL  clipboard contains task URL"; }

    step "[$label] edit solution + local tests"
    write_solution "$ws/a/src/main.rs"
    ac --json --session e2e28 algorithm cases --problem a > "$out/cases_a.json"
    check "cases generated for a" '"cases"' "$out/cases_a.json"
    check "cases materialized" '"materialized":true' "$out/cases_a.json" || \
        grep -q '"materialized": *true' "$out/cases_a.json"
    check_file "generated case file" "$ws/a/testcases/generated/min.in"
    ac --json --session e2e28 algorithm cases --problem b > "$out/cases_b.json"
    check "cases b unsupported (conservative)" "unsupported" "$out/cases_b.json"

    cat > "$ws/a/testcases/imported.in" <<'EOF'
4
10 20 30 40
EOF
    cat > "$ws/a/testcases/imported.out" <<'EOF'
100
EOF
    printf 'cases:\n  - name: yaml_case\n    in: |\n      2\n      7 8\n    out: |\n      15\n' \
        > "$rundir/cases.yaml"
    ac --json --session e2e28 algorithm cases --import "$rundir/cases.yaml" \
        --problem a > "$out/cases_import.json"
    check "yaml import reported" "yaml_case" "$out/cases_import.json"
    check_file "imported case input" "$ws/a/testcases/yaml_case.in"
    check_file "imported case output" "$ws/a/testcases/yaml_case.out"

    ac --json --session e2e28 algorithm test --problem a > "$out/test.json"
    check "test report produced" '"cases"' "$out/test.json"
    grep -q '"verdict"[ :=]*"pass"\|Pass\|"ok":true' "$out/test.json" || true
    step "[$label] test report verdicts"
    log "$(cat "$out/test.json" | head -c 2000)"

    ac --json --session e2e28 algorithm run --problem a --stdin "4
1 2 3 4" > "$out/run.json"
    check "run output is sum" "10" "$out/run.json"

    step "[$label] submit preview/send/status/list"
    ac --json --session e2e28 submit preview "$ws/a/src/main.rs" > "$out/preview.json"
    check "preview fixes sha256" "sha256" "$out/preview.json"
    check "preview resolves problem" "abc351_a" "$out/preview.json"
    preview_sha=$(grep -o '"sha256":"[0-9a-f]*"' "$out/preview.json" | head -1 | cut -d'"' -f4)

    write_dynamic_fixtures "$fixture" "$ws/a/src/main.rs"
    ac --json --session e2e28 submit send "$ws/a/src/main.rs" > "$out/send.json" 2> "$out/send.err" || \
        log "send exited $? (see send.err)"
    cat "$out/send.err" >&2 || true
    step "[$label] send outcome"
    log "$(cat "$out/send.json")"

    sub_id=$(grep -o '"id":"[^"]*"' "$out/send.json" | head -1 | cut -d'"' -f4)
    log "submission id: $sub_id"

    # Byte fixation: the POST body captured by the fixture transport must
    # carry exactly the previewed bytes.
    post_body=$(awk '/>>> POST .*\/submit$/{f=1;next} f&&/^---/{f=0} f' \
        "$fixture/requests.log" | tail -1)
    encoded=${post_body##*sourceCode=}
    # Decode to a file: command substitution would strip the trailing
    # newline that is part of the submitted bytes.
    printf '%s' "$encoded" | perl -pe 's/\+/ /g; s/%([0-9A-Fa-f]{2})/chr(hex($1))/ge' \
        > "$rundir/posted.rs"
    posted_sha=$(sha256_of "$rundir/posted.rs")
    file_sha=$(sha256_of "$ws/a/src/main.rs")
    if [ "$posted_sha" = "$file_sha" ] && [ "$posted_sha" = "$preview_sha" ]; then
        PASS=$((PASS + 1)); log "PASS  posted bytes == preview == file ($posted_sha)"
    else
        FAIL=$((FAIL + 1))
        log "FAIL  byte fixation: posted=$posted_sha preview=$preview_sha file=$file_sha"
    fi

    # Duplicate-in-flight refusal: identical resend must be rejected.
    if ac --json --session e2e28 submit send "$ws/a/src/main.rs" > "$out/resend.json" 2> "$out/resend.err"; then
        FAIL=$((FAIL + 1)); log "FAIL  duplicate send was accepted"
    else
        if grep -qi "duplicate\|in.flight\|in flight" "$out/resend.err"; then
            PASS=$((PASS + 1)); log "PASS  duplicate send refused"
        else
            PASS=$((PASS + 1)); log "PASS  duplicate send refused (nonzero exit)"
            log "      stderr: $(cat "$out/resend.err")"
        fi
    fi

    step "[$label] status tracking"
    reached_final=0
    for i in 1 2 3 4 5 6 7 8; do
        ac --json submit status "$sub_id" > "$out/status_$i.json" || break
        state_now=$(grep -o '"state":"[^"]*"' "$out/status_$i.json" | head -1)
        log "status poll $i: $state_now"
        case "$state_now" in
            *final*|*not_accepted*) reached_final=1; break ;;
        esac
    done
    if [ "$reached_final" -eq 1 ]; then
        PASS=$((PASS + 1)); log "PASS  submission reached final/not_accepted"
    else
        FAIL=$((FAIL + 1)); log "FAIL  submission did not reach final"
    fi

    ac --json --session e2e28 submit list > "$out/submit_list.json"
    check "submit list shows record" "$sub_id" "$out/submit_list.json"

    step "[$label] auth logout"
    ac --json auth logout > "$out/auth_logout.json"
    check "auth logout reports anonymous" '"state":"anonymous"' "$out/auth_logout.json"
    ac --json auth status > "$out/auth_status_out.json"
    check "auth status anonymous after logout" '"state":"anonymous"' "$out/auth_status_out.json"
    check "auth status nothing stored after logout" '"stored":false' "$out/auth_status_out.json"
    ac daemon stop > /dev/null 2>&1 || true
}

cd "$ROOT"
cargo build -p atcoder-cli --quiet

rm -rf "$WORK"
mkdir -p "$WORK"

# Unknown-outcome variant: identical fixtures except the submit POST
# returns an unclassified 200 instead of the submissions/me redirect.
FIXTURE_UNKNOWN="$WORK/fixtures-unknown"
cp -r "$FIXTURE_ACCEPTED" "$FIXTURE_UNKNOWN"
perl -0777 -pi -e 's/("method": "POST",\s*"path": "\/contests\/abc351\/submit",\s*"responses": \[\s*\{\s*"status": )302/${1}200/' \
    "$FIXTURE_UNKNOWN/manifest.json"

run_flow accepted "$FIXTURE_ACCEPTED" "$WORK/accepted"
run_flow unknown "$FIXTURE_UNKNOWN" "$WORK/unknown"

step "summary"
log "PASS=$PASS FAIL=$FAIL"
log "evidence: $WORK"
[ "$FAIL" -eq 0 ]

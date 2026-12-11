#!/bin/sh
# tty-evidence harness runner (issue #255).
#
# Reproduces the real-TTY operation evidence recorded for issue #243
# (docs/verification/release-0-3-0-candidate.md) from a clean git clone.
# Each scenario drives `ac tui` inside an expect-managed pseudo terminal
# (stty rows 40 cols 120) against fixture transports — no real
# atcoder.jp traffic and no real submissions unless TTY_REAL=1 is set
# (manual anonymous-evidence mode, see README.md).
#
# Usage:
#   scripts/tty-evidence/run.sh [all|alg|adopt|ahc|anon|realpractice|
#                               badnet|ana|alg1|alg2|editor|authimp|
#                               adopt|adopt2|ahc-submit|ana|
#                               ana3|anaspec ...]
#
# Groups: alg = v2home+v2alg, adopt = adopt+adopt2,
#         ahc = v2heur + ahc-submit (authenticated send),
#         ana = anaspec+ana+ana3 (anaspec needs no charon; ana* do),
#         all = all fixture scenarios (incl. authimp).
#
# Environment:
#   AC_BIN               ac binary to test (default: target/debug/ac;
#                        run.sh builds it first unless
#                        TTY_EVIDENCE_SKIP_BUILD=1)
#   TTY_EVIDENCE_WORK    run root for project state/out/fixtures
#                        (default: <repo>/.tmp/tty-evidence, git-ignored)
#   TTY_REAL=1           real atcoder.jp mode; only `anon` and
#                        `realpractice` are allowed (anonymous GETs;
#                        realpractice drives a full practice-join
#                        flow on a completed contest, issue #276)
#   AC_CHARON            pinned charon binary; required for ana scenarios
#
# Outputs under <work>/out/: ts-*.txt typescripts, offsets-*.txt record
# points, screens-*/ rebuilt 40x120 screens, *.log expect transcripts,
# clipboard-*.txt, editor.log, fixtures/*/requests.log.
set -eu

DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$DIR/../.." && pwd)
WORK=${TTY_EVIDENCE_WORK:-$ROOT/.tmp/tty-evidence}
AC_BIN=${AC_BIN:-$ROOT/target/debug/ac}

if [ "${TTY_REAL:-0}" = "1" ]; then
    # Real-site mode is a manual evidence path for the anonymous-entry
    # scenarios only; never let it near submit-capable scenarios.
    case "$*" in
        anon|realpractice) ;;
        *)
            echo "tty-evidence: TTY_REAL=1 only supports 'anon' and 'realpractice'" >&2
            exit 2 ;;
    esac
    # Never leak a fixture transport into real-site mode.
    unset AC_ATCODER_FIXTURE_DIR
fi

command -v expect >/dev/null 2>&1 || {
    echo "tty-evidence: 'expect' not found (install expect/tcl)" >&2; exit 1; }
command -v rustc >/dev/null 2>&1 || {
    echo "tty-evidence: 'rustc' not found (run 'mise install')" >&2; exit 1; }

mkdir -p "$WORK/out" "$WORK/fixtures" "$WORK/bin"

# --- build the binary under test -------------------------------------
if [ "${TTY_EVIDENCE_SKIP_BUILD:-0}" != "1" ] && [ "$AC_BIN" = "$ROOT/target/debug/ac" ]; then
    (cd "$ROOT" && cargo build -p atcoder-cli --quiet)
fi
[ -x "$AC_BIN" ] || { echo "tty-evidence: ac binary not found: $AC_BIN" >&2; exit 1; }

# --- build the screen rebuilder (single-file Rust; AGENTS.md bans new
#     .py scripts, so the scratch vt100dump.py is ported to vt100dump.rs)
if [ ! -x "$WORK/bin/vt100dump" ] || [ "$DIR/vt100dump.rs" -nt "$WORK/bin/vt100dump" ]; then
    rustc --edition 2021 -O "$DIR/vt100dump.rs" -o "$WORK/bin/vt100dump"
fi

# --- stage fixture copies --------------------------------------------
# The fixture transport appends requests.log into its directory, so the
# committed fixture dirs must stay pristine; each run gets fresh copies.
# fixtures/bad intentionally has no manifest.json (transport open fails
# -> gateway-unavailable evidence).
prepare_fixtures() {
    rm -rf "$WORK/fixtures/alg" "$WORK/fixtures/ahc" "$WORK/fixtures/bad"
    cp -R "$ROOT/scripts/scenarios/fixtures" "$WORK/fixtures/alg"
    cp -R "$DIR/fixtures/ahc" "$WORK/fixtures/ahc"
    mkdir -p "$WORK/fixtures/bad"
    # Dynamic pages depend on the submitted source; regenerate them the
    # same way scripts/scenarios/run.sh does (issue #255 acceptance).
    "$DIR/write_dynamic_fixtures.sh" "$WORK/fixtures/alg" "$DIR/solutions/main.rs" abc351 abc351_a "A - Sum"
    # ahc-submit's promoted heuristic candidate is solutions/solver.rs
    # (221 bytes, task ahc999_a); the submissions/me row must carry a
    # live timestamp and that exact size or official-id resolution
    # never matches and the record stays 'accepted' forever.
    "$DIR/write_dynamic_fixtures.sh" "$WORK/fixtures/ahc" "$DIR/solutions/solver.rs" ahc999 ahc999_a "A"
}

export TTY_EVIDENCE_DIR=$DIR
export TTY_EVIDENCE_WORK=$WORK
export AC_BIN
if [ "${TTY_REAL:-0}" != "1" ]; then
    export TTY_FIXTURE_ALG=$WORK/fixtures/alg
    export TTY_FIXTURE_AHC=$WORK/fixtures/ahc
    export TTY_FIXTURE_BAD=$WORK/fixtures/bad
fi

# --- helpers ----------------------------------------------------------
RESULTS=$WORK/out/results.tsv
: > "$RESULTS"

record_result() { # record_result <name> <PASS|FAIL|SKIP> <reason>
    printf '%s\t%s\t%s\n' "$1" "$2" "$3" >> "$RESULTS"
    case "$2" in
        PASS) echo "tty-evidence: PASS $1" ;;
        SKIP) echo "tty-evidence: SKIP $1 ($3)" ;;
        *)    echo "tty-evidence: FAIL $1 ($3)" >&2 ;;
    esac
}

# Rebuilds screens and verifies every declared checkpoint was recorded.
# Returns 0 on success, prints the failure reason and returns 1 otherwise.
verify_scenario() { # verify_scenario <name>
    local name=$1 reason=""
    local ts=$WORK/out/ts-$name.txt
    local offsets=$WORK/out/offsets-$name.txt
    local required=$WORK/out/required-$name.txt
    local screens=$WORK/out/screens-$name
    if [ ! -s "$offsets" ]; then
        echo "no offsets-$name.txt (scenario recorded nothing)"
        return 1
    fi
    if [ -f "$required" ]; then
        local cp
        while IFS= read -r cp; do
            [ -n "$cp" ] || continue
            if ! awk -v c="$cp" '$1==c{found=1} END{exit !found}' "$offsets"; then
                echo "required checkpoint '$cp' was never recorded"
                return 1
            fi
        done < "$required"
    fi
    rm -rf "$screens"
    if ! "$WORK/bin/vt100dump" "$ts" "$offsets" "$screens" > /dev/null 2>&1; then
        echo "screen rebuild failed"
        return 1
    fi
    # Normalize machine-specific absolute paths so outputs compare
    # cleanly across runs and machines.
    local f
    for f in "$screens"/*.txt; do
        [ -f "$f" ] || continue
        sed -e "s|$WORK/state-adopt/ws-adopt-long|<adopt-ws>|g" \
            -e "s|$WORK|<work>|g" \
            -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/state-adopt/ws-adopt-long|<adopt-ws>|g" \
            -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/state-adopt2/ws|<adopt-ws>|g" \
            -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/tty-evidence|<work>|g" \
            -e "s|$ROOT|<repo>|g" \
            -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/target/debug/ac|<repo>/target/debug/ac|g" \
            -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/target/release/ac|<repo>/target/release/ac|g" \
            "$f" > "$f.norm" && mv "$f.norm" "$f"
    done
    if [ -z "$(find "$screens" -name '*.txt' -print -quit 2>/dev/null)" ]; then
        echo "screen rebuild produced no screens"
        return 1
    fi
    return 0
}

run_exp() { # run_exp <script-basename-without-.exp>; returns 0/1/2(skip)
    name=$1
    echo "=== tty-evidence: $name ==="
    script=$(find "$DIR" -name "$name.exp" -print -quit)
    if [ -z "$script" ]; then
        record_result "$name" FAIL "scenario script not found"
        return 1
    fi
    # Drop stale artifacts so a previous run's screens/offsets can never
    # be mistaken for this run's evidence (issue #482).
    rm -f "$WORK/out/ts-$name.txt" "$WORK/out/offsets-$name.txt" \
        "$WORK/out/required-$name.txt" "$WORK/out/$name.log"
    rm -rf "$WORK/out/screens-$name"
    local rc=0
    expect -f "$script" > "$WORK/out/$name.log" 2>&1 || rc=$?
    if [ "$rc" -ne 0 ]; then
        record_result "$name" FAIL "expect exited $rc (see out/$name.log)"
        # Still rebuild screens for post-mortem inspection.
        verify_scenario "$name" > /dev/null 2>&1 || true
        return 1
    fi
    local why=""
    if ! why=$(verify_scenario "$name"); then
        record_result "$name" FAIL "$why"
        return 1
    fi
    record_result "$name" PASS ""
    return 0
}

state_exists() { [ -d "$WORK/state-$1" ]; }

# Top up a problem's analyzed source with dead functions so the
# Charon compile stays in flight long enough for the scripted cancel.
# The cancel token is only polled while the charon child runs —
# lowering and binding ignore it — so the window must cover the
# compile phase, not just total run time. Release builds finish
# 20k trivial fns in ~7s total (charon only a few seconds of that),
# which let scripted `x` land after extraction. 100k keeps charon
# busy ~15-30s cold. $1 = problem dir (a|b), $2 = target fn count;
# fn appends are idempotent (only the missing tail) but a per-call
# nonce always lands so the snapshot digest stays cold.
topup_ana_fns() {
    local prob=$1 target=$2 main_rs have i
    main_rs=$(find "$WORK/state-alg/.ac/workspaces" -path "*/$prob/src/main.rs" \
        2>/dev/null | head -1)
    [ -n "$main_rs" ] || return 0
    have=$(grep -c 'fn tty_dead_' "$main_rs" || true)
    # A per-call nonce keeps the snapshot digest (and therefore the
    # llbc/analysis caches) cold on every run.sh invocation — without
    # it a second `all` run would hit the cached report and finish
    # before the scripted cancel/running window can be observed.
    {
        echo ""
        echo "// tty-evidence-nonce-$(date +%s)-$$: keeps the analysis"
        echo "// snapshot digest unique per harness run."
        if ! grep -q 'tty-evidence-slow-marker' "$main_rs"; then
            echo "// tty-evidence-slow-marker: dead code that slows the"
            echo "// Charon compile so the analysis run stays observable."
        fi
        i=$have
        while [ "$i" -lt "$target" ]; do
            echo "fn tty_dead_$i() -> i64 { $i }"
            i=$((i + 1))
        done
    } >> "$main_rs"
    echo "tty-evidence: topped up $main_rs to $target dead fns (was $have)"
}

ANA_PREPARED=0
prep_ana() {
    [ "$ANA_PREPARED" = "1" ] && return 0
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; return 1; }
    [ -n "${AC_CHARON:-}" ] || {
        echo "tty-evidence: AC_CHARON not set; ana scenarios need the pinned" >&2
        echo "  charon binary (see README.md). Skipping." >&2; return 0; }
    # The analysis daemon must inherit AC_CHARON/RUST_MIN_STACK from this
    # run's environment; restart so a stale daemon spawned without them
    # cannot serve the scenario.
    "$AC_BIN" --project "$WORK/state-alg" daemon restart \
        > "$WORK/out/daemon-restart.log" 2>&1 || \
        echo "tty-evidence: daemon restart failed; ana may not run" >&2
    # Persist the Problem Spec for abc351_a (single-session fallback
    # resolves state-alg's only session). anaspec builds the spec
    # through the TUI earlier in the group (#269); only fall back to
    # the CLI when no persisted spec exists yet (standalone ana run).
    spec_json=$(find "$WORK/state-alg/.ac/workspaces" -path '*a/analysis/spec.json' \
        2>/dev/null | head -1)
    if [ -z "$spec_json" ]; then
        env AC_ATCODER_FIXTURE_DIR="$TTY_FIXTURE_ALG" \
            "$AC_BIN" --project "$WORK/state-alg" analyze spec build a \
            > "$WORK/out/spec-build.log" 2>&1 || \
            echo "tty-evidence: spec build failed (see spec-build.log)" >&2
    else
        echo "tty-evidence: spec already persisted by anaspec ($spec_json); skipping CLI spec build"
    fi
    # Release builds finish small fixture analyses quickly, which makes
    # the running window hard to observe for the cancel /
    # non-interference evidence. Enlarge the analyzed source so the
    # Charon compile keeps the run in flight long enough to cancel and
    # scroll (see topup_ana_fns for why the count is this large).
    topup_ana_fns a 100000
    ANA_PREPARED=1
}

# --- scenario implementations ----------------------------------------
sc_alg1() { prepare_fixtures; run_exp alg1; }

sc_alg2() {
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; record_result alg2 FAIL "state-alg missing (run alg1 first)"; return 1; }
    prepare_fixtures
    # alg2 runs authenticated: alg2.exp imports the fixture credential
    # through the hidden `ac auth import` CLI (the TUI has no cookie
    # paste, ADR-0019) — the same value scripts/scenarios/run.sh uses;
    # fixture /settings is cookie-gated.
    run_exp alg2
}

sc_adopt_long() {
    prepare_fixtures
    rm -rf "$WORK/state-adopt/ws-adopt-long"
    mkdir -p "$WORK/state-adopt"
    cp -R "$DIR/fixtures/adopt-ws" "$WORK/state-adopt/ws-adopt-long"
    ADOPT_WS="$WORK/state-adopt/ws-adopt-long" run_exp adopt   # long-path variant
}
sc_adopt_short() {
    prepare_fixtures
    rm -rf "$WORK/state-adopt2/ws"
    mkdir -p "$WORK/state-adopt2"
    cp -R "$DIR/fixtures/adopt-ws" "$WORK/state-adopt2/ws"
    ADOPT_WS="$WORK/state-adopt2/ws" run_exp adopt2            # shorter-name variant
}

sc_ahc_submit() {
    # ahc-submit.exp resumes the state-v2heur session (joined contest,
    # prepared toolset, seed set, x1 experiment, promoted candidate)
    # and drives only the authenticated send path. The v1 ahc-join /
    # ahc-flow scripts were retired: v2heur covers the same join ->
    # toolset -> seed -> experiment -> eval -> compare -> promote ->
    # anonymous-submit-rejection ground on the same ahc999 fixture.
    state_exists v2heur || { echo "tty-evidence: state-v2heur missing; run 'v2heur' first" >&2; record_result ahc-submit FAIL "state-v2heur missing (run v2heur first)"; return 1; }
    prepare_fixtures
    run_exp ahc-submit
}

sc_authimp() { prepare_fixtures; run_exp authimp; }

sc_editor() {
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; record_result editor FAIL "state-alg missing (run alg1 first)"; return 1; }
    prepare_fixtures
    run_exp editor
}

sc_anon()    { prepare_fixtures; run_exp anon; }
# TUI v2 migration evidence (issue #453): gated shell, Home/Discover/join.
sc_v2home() { prepare_fixtures; run_exp v2home; }
# TUI v2 evidence (issue #454): Algorithm workspace tabs and flows.
sc_v2alg() { prepare_fixtures; run_exp v2alg; }
# TUI v2 evidence (issue #456): Status, browser auth, Help and palette.
sc_v2status() { prepare_fixtures; run_exp v2status; }

sc_v2heur() { prepare_fixtures; run_exp v2heur; }
# realpractice is TTY_REAL-only (guarded above); no fixtures.
sc_realpractice() {
    if [ "${TTY_REAL:-0}" != "1" ]; then
        record_result realpractice SKIP "requires TTY_REAL=1 (real atcoder.jp)"
        return 2
    fi
    run_exp realpractice
}
sc_badnet()  { prepare_fixtures; run_exp badnet; }

sc_ana() {
    prep_ana || { record_result "$1" FAIL "prerequisite state-alg missing (run alg1 first)"; return 1; }
    if [ "$ANA_PREPARED" != "1" ]; then
        # prep_ana prints the reason (missing AC_CHARON / state-alg);
        # record an explicit SKIP instead of silently passing (#482).
        record_result "$1" SKIP "prep_ana unavailable (see log above)"
        return 2
    fi
    case "$1" in
        ana3)
            # ana.exp just populated the llbc/cargo caches for the
            # 100k-fn source, so ana3's identical snapshot would
            # finish in ~2s and the scripted cancel could never land
            # inside Charon. Top up again: the new snapshot digest
            # forces a cold compile, and the larger crate keeps the
            # extraction window wide.
            topup_ana_fns a 140000
            ;;
        ana4)
            # Oversized-report evidence (#265): problem b gets its own
            # dead-code top-up so its snapshot digest is cold and its
            # ~90k-bound report far exceeds the 16 MiB IPC inline
            # limit — the TUI must page it via source.analyze.report.
            topup_ana_fns b 30000
            ;;
    esac
    run_exp "$1"
}

# Spec build driven from the TUI only (issue #269): unlike prep_ana
# this never runs `ac analyze spec build`, so it must not depend on
# AC_CHARON either — spec.build parses the statement, not the source.
sc_anaspec() {
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; record_result anaspec FAIL "state-alg missing (run alg1 first)"; return 1; }
    prepare_fixtures
    run_exp anaspec
}

# --- dispatch ---------------------------------------------------------
if [ $# -eq 0 ]; then
    set -- all
fi

expand() {
    for arg in "$@"; do
        case "$arg" in
            all)   echo alg1 alg2 editor authimp adopt adopt2 anon badnet anaspec ana ana3 ana4 v2home v2alg v2heur ahc-submit v2status ;;
            alg)   echo v2home v2alg ;;
            adopt) echo adopt adopt2 ;;
            ahc)   echo v2heur ahc-submit ;;
            ana)   echo anaspec ana ana3 ana4 ;;
            v2)     echo v2home v2alg v2heur v2status ;;
            *)     echo "$arg" ;;
        esac
    done
}

for name in $(expand "$@"); do
    case "$name" in
        alg1)     sc_alg1 ;;
        alg2)     sc_alg2 ;;
        editor)   sc_editor ;;
        authimp)  sc_authimp ;;
        adopt)    sc_adopt_long ;;
        adopt2)   sc_adopt_short ;;
        ahc-submit) sc_ahc_submit ;;
        anon)     sc_anon ;;
        v2home)   sc_v2home ;;
        v2alg)    sc_v2alg ;;
        v2heur)   sc_v2heur ;;
        v2status) sc_v2status ;;
        realpractice) sc_realpractice ;;
        badnet)   sc_badnet ;;
        ana|ana3|ana4) sc_ana "$name" ;;
        anaspec)  sc_anaspec ;;
        *) echo "tty-evidence: unknown scenario '$name'" >&2; exit 2 ;;
    esac || true
    # record_result inside run_exp already tallied PASS/FAIL/SKIP;
    # `|| true` keeps `set -e` from aborting the batch on a scenario
    # failure so the remaining scenarios still run.
done

echo "tty-evidence: --- summary ---"
awk -F '\t' '{ printf "%-14s %-4s %s\n", $1, $2, $3 }' "$RESULTS"
n_pass=$(awk -F '\t' '$2=="PASS"' "$RESULTS" | wc -l | tr -d ' ')
n_skip=$(awk -F '\t' '$2=="SKIP"' "$RESULTS" | wc -l | tr -d ' ')
n_fail=$(awk -F '\t' '$2=="FAIL"' "$RESULTS" | wc -l | tr -d ' ')
echo "tty-evidence: PASS=$n_pass SKIP=$n_skip FAIL=$n_fail"
echo "tty-evidence: Evidence under $WORK/out"
[ "$n_fail" -eq 0 ] || exit 1
exit 0

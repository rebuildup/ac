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
#                               adopt|adopt2|ahc-join|ahc-flow|ana|
#                               ana3|anaspec ...]
#
# Groups: alg = v2home+v2alg, adopt = adopt+adopt2,
#         ahc = ahc-join + toolset prepare + ahc-flow,
#         ana = anaspec+ana+ana3 (anaspec needs no charon; ana* do),
#         all = all fixture scenarios (incl. authimp).
#
# Environment:
#   AC_BIN               ac binary to test (default: target/debug/ac;
#                        run.sh builds it first unless
#                        TTY_EVIDENCE_SKIP_BUILD=1)
#   TTY_EVIDENCE_WORK    run root for state/out/fixtures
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
    "$DIR/write_dynamic_fixtures.sh" "$WORK/fixtures/alg" "$DIR/solutions/main.rs"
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
run_exp() { # run_exp <script-basename-without-.exp>
    name=$1
    echo "=== tty-evidence: $name ==="
    script=$(find "$DIR" -name "$name.exp" -print -quit)
    expect -f "$script" > "$WORK/out/$name.log" 2>&1 || {
        echo "tty-evidence: $name exited $? (see $WORK/out/$name.log)" >&2
    }
    # Rebuild the screen at every recorded offset, then normalize
    # machine-specific absolute paths so outputs compare cleanly.
    if [ -f "$WORK/out/offsets-$name.txt" ]; then
        "$WORK/bin/vt100dump" "$WORK/out/ts-$name.txt" \
            "$WORK/out/offsets-$name.txt" "$WORK/out/screens-$name" \
            > /dev/null
        # The TUI truncates long paths keeping the tail, so normalize
        # both full paths and their truncated remnants (any run of path
        # characters ending in the known suffix).
        for f in "$WORK/out/screens-$name"/*.txt; do
            [ -f "$f" ] || continue
            sed -e "s|$WORK/ws-adopt-long|<adopt-ws>|g" \
                -e "s|$WORK|<work>|g" \
                -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/ws-adopt-long|<adopt-ws>|g" \
                -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/tty-evidence|<work>|g" \
                -e "s|$ROOT|<repo>|g" \
                -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/target/debug/ac|<repo>/target/debug/ac|g" \
                -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/target/release/ac|<repo>/target/release/ac|g" \
                -e "s|/tmp/ac-tty-adopt|<adopt-ws>|g" \
                -e "s|[A-Za-z0-9_./-][A-Za-z0-9_./-]*/ac-tty-adopt|<adopt-ws>|g" \
                "$f" > "$f.norm" && mv "$f.norm" "$f"
        done
    fi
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
# idempotent (only appends the missing tail).
topup_ana_fns() {
    local prob=$1 target=$2 main_rs have i
    main_rs=$(find "$WORK/state-alg/ac" -path "*/$prob/src/main.rs" \
        -not -path '*/.ac/*' 2>/dev/null | head -1)
    [ -n "$main_rs" ] || return 0
    have=$(grep -c 'fn tty_dead_' "$main_rs" || true)
    [ "$have" -lt "$target" ] || return 0
    {
        if ! grep -q 'tty-evidence-slow-marker' "$main_rs"; then
            echo ""
            echo "// tty-evidence-slow-marker: dead code that slows the"
            echo "// Charon compile so the analysis run stays observable."
        fi
        i=$have
        while [ "$i" -lt "$target" ]; do
            echo "fn tty_dead_$i() -> i64 { $i }"
            i=$((i + 1))
        done
    } >> "$main_rs"
    echo "tty-evidence: enlarged $main_rs to $target dead fns (was $have)"
}

ANA_PREPARED=0
prep_ana() {
    [ "$ANA_PREPARED" = "1" ] && return 0
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; return 1; }
    [ -n "${AC_CHARON:-}" ] || {
        echo "tty-evidence: AC_CHARON not set; ana scenarios need the pinned" >&2
        echo "  charon binary (see README.md). Skipping." >&2; return 0; }
    # Persist the Problem Spec for abc351_a (single-session fallback
    # resolves state-alg's only session). anaspec builds the spec
    # through the TUI earlier in the group (#269); only fall back to
    # the CLI when no persisted spec exists yet (standalone ana run).
    spec_json=$(find "$WORK/state-alg/ac" -path '*a/analysis/spec.json' \
        2>/dev/null | head -1)
    if [ -z "$spec_json" ]; then
        env XDG_STATE_HOME="$WORK/state-alg" \
            XDG_RUNTIME_DIR="$WORK/state-alg/run" \
            AC_ATCODER_FIXTURE_DIR="$TTY_FIXTURE_ALG" \
            "$AC_BIN" analyze spec build a \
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
    # Former known issue (release-0-3-0-candidate.md section 5.2,
    # fixed by #254 isolate_manifest_workspace): with the state dir
    # inside a cargo workspace the llbc cache could make Charon fail;
    # redirect the cache outside the repo anyway so the harness does
    # not depend on where the work dir lives.
    llbc="$WORK/state-alg/ac/cache/llbc"
    mkdir -p "$(dirname "$llbc")"
    # The shared ${TMPDIR} cache may hold stale extractions from earlier
    # runs (llbc fails with "File exists" on them); it is a pure cache,
    # so drop it before repopulating. The target must exist *before* the
    # symlink is made: ac-llbc-extract's create_dir_all fails with
    # EEXIST when it meets a dangling symlink.
    llbc_cache="${TMPDIR:-/tmp}/ac-tty-llbc"
    rm -rf "$llbc_cache"
    mkdir -p "$llbc_cache"
    # Replace whatever is at $llbc (old symlink or a real dir left by an
    # earlier spec build) with the cache symlink.
    rm -rf "$llbc"
    ln -s "$llbc_cache" "$llbc"
    ANA_PREPARED=1
}

# --- scenario implementations ----------------------------------------
sc_alg1() { prepare_fixtures; run_exp alg1; }

sc_alg2() {
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; return 1; }
    prepare_fixtures
    # alg2 runs authenticated: alg2.exp imports the fixture credential
    # inside the TUI itself (status -> i -> paste, #271) — the same
    # value scripts/scenarios/run.sh uses; fixture /settings is cookie-gated.
    run_exp alg2
}

sc_adopt_long() {
    prepare_fixtures
    rm -rf "$WORK/ws-adopt-long"
    cp -R "$DIR/fixtures/adopt-ws" "$WORK/ws-adopt-long"
    ADOPT_WS="$WORK/ws-adopt-long" run_exp adopt   # long-path variant
}
sc_adopt_short() {
    prepare_fixtures
    rm -rf /tmp/ac-tty-adopt
    cp -R "$DIR/fixtures/adopt-ws" /tmp/ac-tty-adopt
    ADOPT_WS=/tmp/ac-tty-adopt run_exp adopt2      # short-path variant
}

sc_ahc_join() { prepare_fixtures; run_exp ahc-join; }

sc_ahc_flow() {
    state_exists ahc || { echo "tty-evidence: state-ahc missing; run 'ahc' (ahc-join) first" >&2; return 1; }
    # Toolset prepare runs inside the TUI (`p` on the hub) since
    # #271: DaemonToolFetcher honors AC_ATCODER_FIXTURE_DIR, so the
    # task-page archive link and the zip itself are served from the
    # fixture manifest — no `ac heuristic toolset prepare` pre-step.
    run_exp ahc-flow
}

sc_ahc_submit() {
    state_exists ahc || { echo "tty-evidence: state-ahc missing; run 'ahc' (ahc-join) first" >&2; return 1; }
    # The fixture credential is imported inside the TUI by
    # ahc-submit.exp itself (status -> i -> paste, #271) — no CLI
    # `ac auth import` pre-step. ahc-flow.exp stays anonymous and
    # records the auth-required rejection; this scenario drives the
    # real send -> outcome path.
    prepare_fixtures
    run_exp ahc-submit
}

sc_authimp() { prepare_fixtures; run_exp authimp; }

sc_editor() {
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; return 1; }
    prepare_fixtures
    run_exp editor
}

sc_anon()    { prepare_fixtures; run_exp anon; }
# TUI v2 migration evidence (issue #453): gated shell, Home/Discover/join.
sc_v2home() { prepare_fixtures; run_exp v2home; }
# TUI v2 evidence (issue #454): Algorithm workspace tabs and flows.
sc_v2alg() { prepare_fixtures; run_exp v2alg; }
# TUI v2 evidence (issue #456): Status, masked auth, Help and palette.
sc_v2status() { prepare_fixtures; run_exp v2status; }

sc_v2heur() { prepare_fixtures; run_exp v2heur; }
# realpractice is TTY_REAL-only (guarded above); no fixtures.
sc_realpractice() { run_exp realpractice; }
sc_badnet()  { prepare_fixtures; run_exp badnet; }

sc_ana() {
    prep_ana || return $?
    [ "$ANA_PREPARED" = "1" ] || return 0   # charon missing -> skipped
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
    state_exists alg || { echo "tty-evidence: state-alg missing; run 'alg' (alg1) first" >&2; return 1; }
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
            all)   echo alg1 alg2 editor authimp adopt adopt2 ahc-join ahc-flow ahc-submit anon badnet anaspec ana ana3 ana4 ;;
            alg)   echo v2home v2alg ;;
            adopt) echo adopt adopt2 ;;
            ahc)   echo ahc-join ahc-flow ahc-submit ;;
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
        ahc-join) sc_ahc_join ;;
        ahc-flow) sc_ahc_flow ;;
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
    esac
done

echo "tty-evidence: done. Evidence under $WORK/out"

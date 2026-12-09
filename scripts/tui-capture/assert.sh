#!/bin/sh
# State-assert pass for the TUI v2 capture scenarios (issue #457).
#
# For every scenario (or the named subset) this replays the scenario's
# key sequence in a real pty via assert.exp, rebuilds the final screen
# text with vt100dump, and fails unless every `# assert: <substring>`
# line appears. A scenario without asserts still proves the tape
# replays cleanly.
#
# Usage: scripts/tui-capture/assert.sh [scenario|all]
#
# Env: same as run.sh (AC_BIN, CAP_WORK, AC_CHARON, ...). Asserts run
# at 120x36 — the canonical review size; geometry is not under test.
set -eu

TUI_CAPTURE_LIB=1
. "$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)/run.sh"

EXPECT=${EXPECT:-expect}
DUMP=$WORK/vt100dump
ROWS=36 COLS=120

ensure_dump() {
    if [ ! -x "$DUMP" ]; then
        rustc -O "$ROOT/scripts/tty-evidence/vt100dump.rs" -o "$DUMP"
    fi
}

assert_one() { # assert_one <scenario-name>
    local name=$1 spec work ts offsets screen asserts a rc=0
    spec=$SCEN_DIR/$name.txt
    [ -f "$spec" ] || { echo "no scenario $name" >&2; return 2; }
    work=$WORK/assert-$name
    rm -rf "$work"; mkdir -p "$work"
    # Resolve charon before prepare_work: `ac join` inside setup_state
    # spawns the per-state daemon whose env is fixed at spawn. Stub
    # kinds (sleep/fail) produce deterministic running/failed states.
    local charon=
    unset AC_CHARON
    case "$(meta "$spec" charon)" in
        ""|0|none) ;;
        *)
            charon=$(charon_for_spec "$spec")
            [ -n "$charon" ] && [ -x "$charon" ] && export AC_CHARON=$charon
            ;;
    esac
    prepare_work "$work" "$spec" dark || return 1
    ts=$work/session.ts
    offsets=$work/offsets.txt
    screen=$work/final.txt
    asserts=$(sed -n 's/^# assert: //p' "$spec")

    echo "=== assert $name"
    local watch_ms
    watch_ms=$(meta "$spec" watch_ms)
    (cd "$work" && env \
        AC_BIN="$AC_BIN" \
        XDG_STATE_HOME="$work/state" \
        XDG_RUNTIME_DIR="$work/state/run" \
        AC_ATCODER_FIXTURE_DIR="$work/fixture" \
        AC_CLIPBOARD=true AC_EDITOR=true \
        ${charon:+AC_CHARON="$charon"} \
        ${watch_ms:+AC_ANALYZE_WATCH_MS="$watch_ms"} \
        "$EXPECT" "$ROOT/scripts/tui-capture/assert.exp" \
            "$spec" "$ts" "$offsets" "$ROWS" "$COLS") || {
        echo "ASSERT-DRIVER-FAIL $name"; return 1; }

    "$DUMP" "$ts" "$offsets" "$work" "$ROWS" "$COLS" >/dev/null
    # vt100dump writes <outdir>/<name>.txt per offsets-file entry:
    # `final` plus one per `Checkpoint <label>` tape command.
    screen=$work/final.txt
    [ -f "$screen" ] || screen=$(ls "$work"/*.txt | grep -v session | head -1)

    # `# assert@<label>: <text>` binds a substring to a mid-tape
    # checkpoint screen; `# assert: <text>` binds to the final screen.
    # Both are required — a checkpoint that never rendered fails.
    local cps
    cps=$(sed -n 's/^# assert@\([^:]*\): .*$/\1/p' "$spec" | sort -u)
    for cp in $cps; do
        [ -f "$work/$cp.txt" ] || {
            echo "  ASSERT-FAIL $name: checkpoint '$cp' never rendered"
            rc=1; continue; }
    done

    # Evaluate final asserts and checkpoint asserts separately.
    local cp_asserts
    cp_asserts=$(sed -n 's/^# assert@\([^:]*\): \(.*\)$/\1\t\2/p' "$spec")
    if [ -z "$asserts" ] && [ -z "$cp_asserts" ]; then
        echo "  ok (no asserts declared; replay clean)"
        return 0
    fi
    printf '%s\n' "$asserts" | while IFS= read -r a; do
        [ -z "$a" ] && continue
        if ! grep -qF -- "$a" "$screen"; then
            echo "  ASSERT-FAIL $name: missing '$a'"
            return 1
        fi
        echo "  ok: $a"
    done || rc=1
    printf '%s\n' "$cp_asserts" | while IFS='	' read -r cp a; do
        [ -z "$a" ] && continue
        if ! grep -qF -- "$a" "$work/$cp.txt" 2>/dev/null; then
            echo "  ASSERT-FAIL $name@$cp: missing '$a'"
            return 1
        fi
        echo "  ok@$cp: $a"
    done || rc=1
    return $rc
}

main() {
    mkdir -p "$WORK"
    ensure_dump
    local names="" a
    if [ "${1:-}" = "all" ] || [ $# -eq 0 ]; then
        names=$(list_scenarios)
    else
        names="$@"
    fi
    local fails=0
    for a in $names; do
        assert_one "$a" || fails=$((fails + 1))
    done
    # Stop per-scenario daemons spawned by the replayed TUIs.
    for a in $names; do
        w=$WORK/assert-$a
        [ -d "$w/state" ] && env \
            XDG_STATE_HOME="$w/state" \
            XDG_RUNTIME_DIR="$w/state/run" \
            "$AC_BIN" daemon stop >/dev/null 2>&1 || true
    done
    echo "assert: failures=$fails"
    [ "$fails" -eq 0 ]
}

main "$@"

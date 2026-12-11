#!/bin/sh
# Same-run state verification for TUI v2 captures (issue #457).
#
# Reads the journal written by the captured `ac tui` process itself
# (AC_TUI_JOURNAL) and checks the scenario's asserts against THAT run —
# never a separate replay. `# assert:` lines must all appear in the
# final journaled frame; `# assert@<label>:` groups must each match a
# single frame, in scenario order (subsequence). A scenario with no
# asserts still requires at least one journaled frame.
#
# Usage:
#   verify-state.sh <scenario-file> <journal-file>
#   verify-state.sh --selftest        # negative-proof regression cases
#
# Exit 0 + one summary line on stdout when every check passes; exit 1
# with VERIFY-FAIL lines otherwise. Intended to gate PNG/manifest
# emission in run.sh — a state miss is a capture failure.
set -eu

SELF_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

# Split a journal into per-frame screen files under $2 plus a headers
# file $2/headers.txt ("<n> <route> <overlay> <link> <gen>").
split_journal() { # split_journal <journal> <outdir>
    local j=$1 out=$2 n=0 cur=""
    rm -rf "$out"; mkdir -p "$out"
    : > "$out/headers.txt"
    while IFS= read -r line; do
        case "$line" in
            "@@@ac-journal "*)
                n=$((n + 1)); cur=$out/f$(printf '%04d' "$n").txt
                : > "$cur"
                hdr=${line#@@@ac-journal }
                set -- $hdr
                # fields: frame=N ts=T route=R overlay=O link=L gen=G
                printf '%s %s %s %s %s\n' \
                    "${1#frame=}" "${3#route=}" "${4#overlay=}" \
                    "${5#link=}" "${6#gen=}" >> "$out/headers.txt" ;;
            "@@@end") cur="" ;;
            *) [ -n "$cur" ] && printf '%s\n' "$line" >> "$cur" ;;
        esac
    done < "$j"
    printf '%s\n' "$n" > "$out/count"
}

# check_spec <spec> <journal> <workdir> — core gate, returns 0/1.
check_spec() {
    local spec=$1 journal=$2 tmp=$3
    local frames final_assert cp_asserts label asserts_file
    frames=$tmp/frames
    split_journal "$journal" "$frames"
    local n
    n=$(cat "$frames/count")
    if [ "$n" -eq 0 ]; then
        echo "VERIFY-FAIL no journaled frames (TUI never painted?)"
        return 1
    fi
    final_assert=$(sed -n 's/^# assert: //p' "$spec")
    cp_asserts=$(sed -n 's/^# assert@\([^:]*\): \(.*\)$/\1	\2/p' "$spec")
    # `# assert@<size>:` (e.g. 120x36) scopes asserts to one capture
    # size — width-dependent content like the bounds detail pane is
    # proven only where it actually renders. Size labels match
    # ^[0-9]+x[0-9]+$ and join the final-frame pool, never the
    # checkpoint subsequence.
    local size_asserts=""
    if [ -n "${VERIFY_SIZE:-}" ]; then
        # `|| true`: the filter's last test is legitimately false for
        # non-matching labels; set -e must not read that as failure.
        size_asserts=$(printf '%s\n' "$cp_asserts" | while IFS='	' read -r l a; do
            printf '%s' "$l" | grep -qE '^[0-9]+x[0-9]+$' || continue
            [ "$l" = "$VERIFY_SIZE" ] && [ -n "$a" ] && printf '%s\n' "$a"
        done || true)
    fi
    cp_asserts=$(printf '%s\n' "$cp_asserts" | while IFS='	' read -r l a; do
        printf '%s' "$l" | grep -qE '^[0-9]+x[0-9]+$' && continue
        [ -n "$l" ] && printf '%s\t%s\n' "$l" "$a"
    done || true)
    [ -n "$size_asserts" ] && final_assert=$(printf '%s\n%s\n' "$final_assert" "$size_asserts" | sed '/^$/d')
    if [ -z "$final_assert" ] && [ -z "$cp_asserts" ]; then
        echo "VERIFY-OK frames=$n matched=none declared=none"
        return 0
    fi
    local matched="" prev=0 fail=0 f i a ok
    # Ordered checkpoint groups: each label's asserts must co-occur in
    # one frame strictly after the previous checkpoint's frame.
    local labels
    labels=$(printf '%s\n' "$cp_asserts" | cut -f1 | awk '!seen[$0]++')
    for label in $labels; do
        ok=""
        for ((i = prev + 1; i <= n; i++)); do
            f=$frames/f$(printf '%04d' "$i").txt
            ok=1
            printf '%s\n' "$cp_asserts" | while IFS='	' read -r l a; do
                [ "$l" = "$label" ] || continue
                [ -z "$a" ] && continue
                grep -qF -- "$a" "$f" || exit 1
            done || ok=
            [ -n "$ok" ] && { prev=$i; matched="$matched $label@$i"; break; }
        done
        if [ -z "$ok" ]; then
            echo "VERIFY-FAIL checkpoint '$label' never reached after frame $prev"
            fail=1
        fi
    done
    # Final asserts bind to the LAST journaled frame — the captured
    # PNG is the tape's end state, so the end state must be proven.
    f=$frames/f$(printf '%04d' "$n").txt
    while IFS= read -r a; do
        [ -z "$a" ] && continue
        if ! grep -qF -- "$a" "$f"; then
            echo "VERIFY-FAIL final frame missing '$a'"
            fail=1
        fi
    done <<EOF2
$final_assert
EOF2
    if [ "$fail" -eq 0 ]; then
        echo "VERIFY-OK frames=$n matched=${matched# }"
        return 0
    fi
    return 1
}

selftest() {
    local tmp; tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    local fails=0
    # journal() <out> <body...>: writes a 2-frame journal; $1 lines are
    # frame texts passed via stdin pairs "frame<TAB>text".
    jwrite() { # jwrite <out> <nframes> then reads "text" lines per frame from stdin
        local out=$1 nf=$2 i=1
        {
            echo "@@@ac-journal frame=$i ts=1 route=x overlay=none link=connected gen=1"
            cat
            echo "@@@end"
        } > "$out"
    }
    spec_ok=$tmp/ok.txt; spec_bad=$tmp/bad.txt
    printf '# state: t\n# assert: Compare\n# assert: solver\n' > "$spec_ok"
    # Case 1 (positive): final frame contains both asserts.
    { echo "@@@ac-journal frame=1 ts=1 route=x overlay=none link=connected gen=1"
      echo "Prepare toolset"
      echo "@@@end"
      echo "@@@ac-journal frame=2 ts=2 route=x overlay=none link=connected gen=2"
      echo "Compare"
      echo "solver baseline"
      echo "@@@end"; } > "$tmp/j-pos"
    check_spec "$spec_ok" "$tmp/j-pos" "$tmp/w1" >/dev/null && r=0 || r=1
    [ "$r" = 0 ] || { echo "SELFTEST-FAIL positive case rejected"; fails=$((fails+1)); }
    # Case 2 (negative: Prepare form accepted as Compare): asserts
    # require "Compare" but journal only ever shows the toolset form.
    { echo "@@@ac-journal frame=1 ts=1 route=x overlay=none link=connected gen=1"
      echo "Prepare toolset"
      echo "contest ahc9994r"
      echo "@@@end"; } > "$tmp/j-neg1"
    check_spec "$spec_ok" "$tmp/j-neg1" "$tmp/w2" >/dev/null && r=0 || r=1
    [ "$r" = 1 ] || { echo "SELFTEST-FAIL prepare-form accepted as compare"; fails=$((fails+1)); }
    # Case 3 (negative: running accepted as source success): asserts
    # need finished-state text; journal shows only "running".
    printf '# state: t\n# assert: finished\n# assert: conclusion\n' > "$spec_bad"
    { echo "@@@ac-journal frame=1 ts=1 route=x overlay=none link=connected gen=1"
      echo "analysis running"
      echo "@@@end"; } > "$tmp/j-neg2"
    check_spec "$spec_bad" "$tmp/j-neg2" "$tmp/w3" >/dev/null && r=0 || r=1
    [ "$r" = 1 ] || { echo "SELFTEST-FAIL running accepted as finished"; fails=$((fails+1)); }
    # Case 4 (negative: checkpoint order). assert@b must come after
    # assert@a in journal order; reversed journal must fail.
    printf '# state: t\n# assert@first: preview\n# assert@second: receipt\n' > "$tmp/spec-ord"
    { echo "@@@ac-journal frame=1 ts=1 route=x overlay=none link=connected gen=1"
      echo "receipt shown"
      echo "@@@end"
      echo "@@@ac-journal frame=2 ts=2 route=x overlay=none link=connected gen=2"
      echo "preview shown"
      echo "@@@end"; } > "$tmp/j-neg3"
    check_spec "$tmp/spec-ord" "$tmp/j-neg3" "$tmp/w4" >/dev/null && r=0 || r=1
    [ "$r" = 1 ] || { echo "SELFTEST-FAIL out-of-order checkpoints accepted"; fails=$((fails+1)); }
    # Case 5 (positive ordered): preview then receipt passes.
    { echo "@@@ac-journal frame=1 ts=1 route=x overlay=none link=connected gen=1"
      echo "preview shown"
      echo "@@@end"
      echo "@@@ac-journal frame=2 ts=2 route=x overlay=none link=connected gen=2"
      echo "receipt shown"
      echo "@@@end"; } > "$tmp/j-pos2"
    check_spec "$tmp/spec-ord" "$tmp/j-pos2" "$tmp/w5" >/dev/null && r=0 || r=1
    [ "$r" = 0 ] || { echo "SELFTEST-FAIL ordered checkpoints rejected"; fails=$((fails+1)); }
    # Case 6 (negative: empty journal).
    : > "$tmp/j-empty"
    check_spec "$spec_ok" "$tmp/j-empty" "$tmp/w6" >/dev/null && r=0 || r=1
    [ "$r" = 1 ] || { echo "SELFTEST-FAIL empty journal accepted"; fails=$((fails+1)); }
    trap - EXIT
    rm -rf "$tmp"
    if [ "$fails" -eq 0 ]; then
        echo "selftest: ok (6 cases)"
        return 0
    fi
    echo "selftest: failures=$fails"
    return 1
}

main() {
    case "${1:-}" in
        --selftest) selftest; exit $? ;;
        "") echo "usage: verify-state.sh <scenario> <journal> | --selftest" >&2; exit 2 ;;
    esac
    spec=$1 journal=$2
    [ -f "$spec" ] || { echo "no scenario $spec" >&2; exit 2; }
    [ -f "$journal" ] || { echo "VERIFY-FAIL journal missing: $journal"; exit 1; }
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    check_spec "$spec" "$journal" "$tmp"
}

main "$@"

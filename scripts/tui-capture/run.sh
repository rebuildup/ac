#!/bin/sh
# TUI v2 real-renderer PNG capture harness (issue #457).
#
# Each scenario under scenarios/ describes one terminal state: meta
# lines (`# key: value`) plus a body of VHS tape commands executed after
# `ac tui` launches. The runner wraps every capture in a fresh isolated
# state dir + fixture transport copy, records the terminal at the
# contract sizes/themes through VHS (a real terminal renderer), extracts
# the final frame as PNG, and appends a manifest entry with the SHA-256,
# state description and reproduction command.
#
# Usage:
#   scripts/tui-capture/run.sh <scenario|all> [WxH] [dark|light]
#   scripts/tui-capture/run.sh --list
#
# Env:
#   AC_BIN       ac binary under test (default: target/debug/ac)
#   VHS          vhs binary (default: vhs on PATH)
#   CAP_OUT      output root (default: docs/verification/tui-v2/captures)
#   CAP_WORK     scratch root (default: .tmp/tui-capture)
#   AC_CHARON    charon binary for analysis scenarios (optional)
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
SCEN_DIR="$ROOT/scripts/tui-capture/scenarios"
OUT=${CAP_OUT:-$ROOT/docs/verification/tui-v2/captures}
WORK=${CAP_WORK:-$ROOT/.tmp/tui-capture}
AC_BIN=${AC_BIN:-$ROOT/target/debug/ac}
if [ -z "${VHS:-}" ]; then
    # Prefer a direct aqua install path; the mise shim can lose its
    # version pin when other tools rewrite the global config.
    VHS=$(ls -d "$HOME"/.local/share/mise/installs/aqua-charmbracelet-vhs/*/vhs_*/vhs 2>/dev/null | sort -V | tail -1)
    VHS=${VHS:-vhs}
fi
FFMPEG=${FFMPEG:-ffmpeg}
MANIFEST=$OUT/manifest.jsonl

# Terminal geometry calibrated against `stty size` inside the rendered
# pty (JetBrainsMono Nerd Font, size 14, padding 0).
size_px() {
    case "$1" in
        120x36) printf '1108 586' ;;
        80x24)  printf '748 408' ;;
        *) echo "unknown size $1" >&2; exit 2 ;;
    esac
}

vhs_theme() {
    case "$1" in
        dark)  echo "Catppuccin Mocha" ;;
        light) echo "Catppuccin Latte" ;;
        *) echo "unknown theme $1" >&2; exit 2 ;;
    esac
}

meta() { # meta <file> <key>
    sed -n "s/^# $2: //p" "$1" | head -1
}

setup_fixture() { # setup_fixture <workdir> <fixture-kind>
    local work=$1 kind=$2
    mkdir -p "$work/fixture"
    case "$kind" in
        alg)
            cp -R "$ROOT/scripts/scenarios/fixtures/." "$work/fixture/"
            "$ROOT/scripts/tty-evidence/write_dynamic_fixtures.sh" \
                "$work/fixture" "$ROOT/scripts/tty-evidence/solutions/main.rs"
            ;;
        ahc)
            cp -R "$ROOT/scripts/tty-evidence/fixtures/ahc/." "$work/fixture/"
            ;;
        bad)
            : # empty dir: fixture transport open fails -> offline state
            ;;
        *) echo "unknown fixture $kind" >&2; exit 2 ;;
    esac
}

setup_state() { # setup_state <workdir> <scenario-file>
    local work=$1 spec=$2 state profile solution fixture join contest
    state=$(meta "$spec" state); profile=${state%%|*}; solution=${state#*|}
    [ "$profile" = "$state" ] && solution=none
    fixture=$(meta "$spec" fixture); fixture=${fixture:-alg}
    case "$profile" in
        joined)      contest=abc351 ;;
        joined-ahc)  contest=ahc999 ;;
        *)           contest= ;;
    esac
    mkdir -p "$work/state/ac" "$work/state/run"
    setup_fixture "$work" "$fixture"
    # Pre-seed the persisted TUI theme for light captures.
    case "${CAP_THEME:-dark}" in
        light) printf 'light\n' > "$work/state/ac/tui-theme" ;;
        *)     printf 'dark\n'  > "$work/state/ac/tui-theme" ;;
    esac
    if [ -n "$contest" ]; then
        # Join through the CLI so the TUI lands on a populated route
        # without replaying the wizard.
        (cd "$work" && env \
            XDG_STATE_HOME="$work/state" \
            XDG_RUNTIME_DIR="$work/state/run" \
            AC_ATCODER_FIXTURE_DIR="$work/fixture" \
            "$AC_BIN" join "$contest" --participation practice \
                --workspace "$work/ws" >/dev/null)
        # Locate the scaffolded problem source and drop in the scenario
        # solution (or leave the scaffold default when none is named).
        main=$(find "$work/ws" -path '*/src/main.rs' -not -path '*/.ac/*' | head -1)
        if [ -n "$main" ] && [ "$solution" != none ] && [ -f "$ROOT/scripts/tty-evidence/solutions/$solution" ]; then
            cp "$ROOT/scripts/tty-evidence/solutions/$solution" "$main"
        fi
        # Failure-verdict variants that have no committed solution file.
        case "$solution" in
            panic.rs)
                printf 'fn main() { panic!("boom"); }\n' > "$main" ;;
            tle.rs)
                printf 'fn main() { loop {} }\n' > "$main" ;;
            ce.rs)
                printf 'fn main( {\n' > "$main" ;;
        esac
    fi
}

run_one() { # run_one <scenario-name> <size> <theme>
    local name=$1 size=$2 theme=$3 spec work tape gif png w h theme_name launch charon
    spec=$SCEN_DIR/$name.txt
    [ -f "$spec" ] || { echo "no scenario $name" >&2; exit 2; }
    read -r w h <<< "$(size_px "$size")"
    theme_name=$(vhs_theme "$theme")
    work=$WORK/$name-$size-$theme
    rm -rf "$work"; mkdir -p "$work"
    CAP_THEME=$theme setup_state "$work" "$spec"

    tape=$work/cap.tape
    gif=$work/cap.gif
    png=$OUT/$(echo "$size" | tr 'x' '-')-$theme/$name.png
    mkdir -p "$(dirname "$png")"

    # `# charon: 1` scenarios need the pinned analyzer; resolve via
    # AC_CHARON, PATH, or the conventional scratch checkout.
    charon=
    if [ "$(meta "$spec" charon)" = 1 ]; then
        if [ -n "${AC_CHARON:-}" ]; then
            charon=$AC_CHARON
        elif command -v charon >/dev/null 2>&1; then
            charon=$(command -v charon)
        elif [ -x "$ROOT/../charon/charon" ]; then
            charon=$ROOT/../charon/charon
        else
            echo "warning: $name requests charon but none resolved" >&2
        fi
    fi

    launch="env XDG_STATE_HOME='$work/state' XDG_RUNTIME_DIR='$work/state/run' AC_ATCODER_FIXTURE_DIR='$work/fixture' AC_CLIPBOARD=true AC_EDITOR=true ${charon:+AC_CHARON='$charon'} '$AC_BIN' tui"
    {
        echo "Output \"$gif\""
        echo "Set Shell \"bash\""
        echo "Set FontFamily \"JetBrainsMono Nerd Font\""
        echo "Set FontSize 14"
        echo "Set Width $w"
        echo "Set Height $h"
        echo "Set Theme \"$theme_name\""
        echo "Set Padding 0"
        # Only the final frame becomes the PNG; 1 fps keeps the GIF
        # small without losing the settled state.
        echo "Set Framerate 1"
        # NOTE: no `Hide` — VHS 2.0.0 records zero frames when the whole
        # tape is hidden (upstream bug); commands echoing is harmless
        # because only the final frame becomes the PNG.
        echo "Type \"$launch\""
        echo "Enter"
        # Generous settle time for daemon spawn + first paint.
        echo "Sleep 12s"
        # Scenario body (VHS commands verbatim).
        grep -v '^#' "$spec" | grep -v '^[[:space:]]*$'
        # Hold the final state briefly, then end the tape; the last
        # frame is the captured surface.
        echo "Sleep 2s"
    } > "$tape"

    echo "=== capture $name $size $theme"
    (cd "$work" && "$VHS" cap.tape >/dev/null 2>&1) || {
        echo "vhs failed for $name" >&2; return 1; }
    "$FFMPEG" -y -v error -sseof -0.4 -i "$gif" -frames:v 1 "$png" || {
        echo "ffmpeg failed for $name" >&2; return 1; }
    sha=$(shasum -a 256 "$png" | cut -d' ' -f1)
    desc=$(meta "$spec" description)
    repro="AC_BIN=$AC_BIN CAP_OUT=$OUT scripts/tui-capture/run.sh $name $size $theme"
    printf '{"file":"%s","sha256":"%s","scenario":"%s","size":"%s","theme":"%s","state":"%s","fixture":"%s","charon":"%s","description":"%s","repro":"%s","code_sha":"%s","binary_sha256":"%s"}\n' \
        "$png" "$sha" "$name" "$size" "$theme" "$(meta "$spec" state)" \
        "$(meta "$spec" fixture)" "${charon:-none}" \
        "$desc" "$repro" "$(git -C "$ROOT" rev-parse HEAD)" \
        "$(shasum -a 256 "$AC_BIN" | cut -d' ' -f1)" >> "$MANIFEST"
    echo "  -> $png"
}

list_scenarios() {
    (cd "$SCEN_DIR" && find . -name '*.txt' | sed 's|^\./||; s|\.txt$||' | sort)
}

main() {
    mkdir -p "$OUT" "$WORK"
    local scen_list="" sizes="" themes=""
    for a in "$@"; do
        case "$a" in
            --list) list_scenarios; exit 0 ;;
            all) scen_list="$scen_list $(list_scenarios)" ;;
            [0-9]*x[0-9]*) sizes="$sizes $a" ;;
            dark|light) themes="$themes $a" ;;
            *) scen_list="$scen_list $a" ;;
        esac
    done
    [ -z "$scen_list" ] && scen_list=" $(list_scenarios)"
    [ -z "$sizes" ] && sizes=" 120x36 "
    [ -z "$themes" ] && themes=" dark "
    for sc in $scen_list; do
        for sz in $sizes; do
            for th in $themes; do
                run_one "$sc" "$sz" "$th"
            done
        done
    done
}

main "$@"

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
#   scripts/tui-capture/run.sh --verify   # re-hash every manifest entry
#
# Env:
#   AC_BIN       ac binary under test (default: target/debug/ac)
#   VHS          vhs binary (default: vhs on PATH)
#   CAP_OUT      output root (default: docs/verification/tui-v2/captures)
#   CAP_WORK     scratch root (default: .tmp/tui-capture)
#   AC_CHARON    charon binary for analysis scenarios (optional)
#
# Sourced by assert.sh (TUI_CAPTURE_LIB=1) for setup_state/meta reuse;
# `main` only runs when the script is executed directly.
set -eu

# `$0` is the caller's shell when sourced (assert.sh); BASH_SOURCE keeps
# ROOT correct in both modes.
SELF=${BASH_SOURCE[0]:-$0}
ROOT=$(CDPATH= cd -- "$(dirname -- "$SELF")/../.." && pwd)
SCEN_DIR="$ROOT/scripts/tui-capture/scenarios"
OUT=${CAP_OUT:-$ROOT/docs/verification/tui-v2/captures}
# Keep the scratch root short: the daemon socket lives at
# <work>/.ac/ac.sock and unix socket paths must stay under
# SUN_LEN (104) — a long CAP_WORK breaks daemon spawn for scenarios
# with long names (silent "Reconnecting…" captures).
WORK=${CAP_WORK:-$ROOT/.tmp/cap}
AC_BIN=${AC_BIN:-$ROOT/target/debug/ac}
if [ -z "${VHS:-}" ]; then
    # Prefer a direct aqua install path; the mise shim can lose its
    # version pin when other tools rewrite the global config.
    VHS=$(ls -d "$HOME"/.local/share/mise/installs/aqua-charmbracelet-vhs/*/vhs_*/vhs 2>/dev/null | sort -V | tail -1)
    VHS=${VHS:-vhs}
fi
FFMPEG=${FFMPEG:-ffmpeg}
MANIFEST=$OUT/manifest.jsonl
# The caller's AC_CHARON pin must survive the per-scenario `unset` in
# run_one: that unset only guards against a resolved binary leaking
# into later not-installed scenarios, while charon resolution itself
# still needs the originally requested value.
AC_CHARON_REQUESTED=${AC_CHARON:-}

# Terminal geometry calibrated against `stty size` inside the rendered
# pty (JetBrainsMono Nerd Font, size 14, padding 0).
size_px() {
    case "$1" in
        120x36) printf '1108 586' ;;
        80x24)  printf '748 408' ;;
        60x20)  printf '572 334' ;;
        100x30) printf '928 497' ;;
        *) echo "unknown size $1" >&2; exit 2 ;;
    esac
}

vhs_theme() {
    case "$1" in
        dark|terminal) echo "Catppuccin Mocha" ;;
        light) echo "Catppuccin Latte" ;;
        *) echo "unknown theme $1" >&2; exit 2 ;;
    esac
}

meta() { # meta <file> <key>
    sed -n "s/^# $2: //p" "$1" | head -1
}

# Charon resolution mirrors scripts/scenarios/analysis-real.sh:
# AC_CHARON (file or dir) then PATH then the conventional scratch
# checkout next to this repository's .tmp dir.
resolve_charon() {
    local requested=${AC_CHARON_REQUESTED:-${AC_CHARON:-}}
    if [ -n "$requested" ]; then
        if [ -f "$requested" ]; then
            printf '%s\n' "$requested"
        elif [ -f "$requested/charon" ]; then
            printf '%s\n' "$requested/charon"
        fi
        return 0
    fi
    if command -v charon >/dev/null 2>&1; then
        command -v charon
        return 0
    fi
    if [ -x "$ROOT/../charon/charon" ]; then
        printf '%s\n' "$ROOT/../charon/charon"
    fi
}

# Resolves the `# charon:` scenario meta to an executable path:
#   1       → pinned binary via AC_CHARON / PATH / scratch checkout
#   sleep   → stub passing the version probes, then hanging on extract
#             (deterministic `running` automation state)
#   fail    → stub passing the probes, then failing extraction
#             (deterministic `failed` automation state)
#   empty/0 → no Charon (analysis surfaces render the not-installed path)
charon_for_spec() { # charon_for_spec <spec-file>
    local spec=$1 kind stub
    kind=$(meta "$spec" charon)
    case "$kind" in
        ""|0|none) return 0 ;;
        sleep|fail)
            stub=$WORK/.charon-stub-$kind
            if [ ! -x "$stub" ]; then
                mkdir -p "$WORK"
                {
                    printf '#!/bin/sh\n'
                    printf 'case "$1" in\n'
                    printf '    version|--version) echo "0.1.331 (capture-stub)";;\n'
                    printf '    toolchain-version) echo "nightly-2026-11-25";;\n'
                    printf '    *)\n'
                    if [ "$kind" = sleep ]; then
                        printf '        exec sleep 300\n'
                    else
                        printf '        echo "capture stub: forced extraction failure" >&2\n'
                        printf '        exit 1\n'
                    fi
                    printf '        ;;\n'
                    printf 'esac\n'
                } > "$stub"
                chmod +x "$stub"
            fi
            printf '%s\n' "$stub"
            ;;
        *) resolve_charon ;;
    esac
}

# Provenance string safe for the manifest: subcommand output only,
# never the local absolute path.
charon_provenance() { # charon_provenance <bin>
    local bin=$1 v t
    v=$("$bin" version 2>/dev/null | head -1 | tr -d '\r')
    t=$("$bin" toolchain-version 2>/dev/null | head -1 | tr -d '\r')
    printf '%s %s\n' "${v:-unknown}" "${t:+toolchain=$t}"
}

setup_fixture() { # setup_fixture <workdir> <fixture-kind>
    local work=$1 kind=$2
    mkdir -p "$work/fixture"
    case "$kind" in
        alg)
            cp -R "$ROOT/scripts/scenarios/fixtures/." "$work/fixture/"
            "$ROOT/scripts/tty-evidence/write_dynamic_fixtures.sh" \
                "$work/fixture" "$ROOT/scripts/tty-evidence/solutions/main.rs" \
                abc351 abc351_a "A - Sum"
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
    # The work dir is the ac project root (#480): `.ac/` holds state,
    # workspaces, cache and the daemon socket; `ws/` stays a plain
    # workspace directory inside the project.
    "$AC_BIN" project init "$work" > "$work/project-init.log" 2>&1 || {
        echo "project init failed for $work (see project-init.log)" >&2; return 1; }
    mkdir -p "$work/ws"
    setup_fixture "$work" "$fixture"
    # Pre-seed the persisted TUI theme for light captures.
    case "${CAP_THEME:-dark}" in
        light)    printf 'light\n'    > "$work/.ac/tui-theme" ;;
        terminal) printf 'terminal\n' > "$work/.ac/tui-theme" ;;
        *)        printf 'dark\n'     > "$work/.ac/tui-theme" ;;
    esac
    if [ -n "$contest" ]; then
        # Join through the CLI so the TUI lands on a populated route
        # without replaying the wizard. `# watch_ms:` applies here too:
        # the join-spawned daemon's lifetime watcher must match the
        # replay daemon's, or it heals records (e.g. a prep-stale hash
        # patch) before the capture copies the state.
        local watch_ms
        watch_ms=$(meta "$spec" watch_ms)
        (cd "$work" && env \
            AC_ATCODER_FIXTURE_DIR="$work/fixture" \
            ${watch_ms:+AC_ANALYZE_WATCH_MS="$watch_ms"} \
            "$AC_BIN" --project "$work" join "$contest" --participation practice \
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

# Full per-capture state setup: fixture + theme + optional join, or a
# cached populated state for `# prep:` scenarios.
prepare_work() { # prepare_work <workdir> <scenario-file> <theme>
    local work=$1 spec=$2 theme=$3 prep cache
    prep=$(meta "$spec" prep)
    if [ -z "$prep" ]; then
        CAP_THEME=$theme setup_state "$work" "$spec" || return 1
    else
        # `# prep: <name>` scenarios reuse a cached populated state built by
        # scripts/tui-capture/prep-<name>.sh (real CLI ops against the
        # fixture), then copy it per capture so theme seeds and daemon
        # lifecycle stay isolated.
        # Cache key is the prep name, not the scenario: every scenario with
        # `# prep: heuristic` shares one populated state.
        cache=$WORK/.prep-$prep
        if [ ! -f "$cache/.done" ]; then
            rm -rf "$cache"; mkdir -p "$cache"
            CAP_THEME=dark setup_state "$cache" "$spec" || return 1
            AC_BIN=$AC_BIN "$ROOT/scripts/tui-capture/prep-$prep.sh" "$cache" || return 1
            "$AC_BIN" --project "$cache" daemon stop >/dev/null 2>&1 || true
            touch "$cache/.done"
        fi
        mkdir -p "$work"
        # Copy the populated project state; the daemon socket/lock are
        # per-process ephemera and must not leak into the replay.
        cp -Rp "$cache/.ac" "$work/.ac"
        rm -f "$work/.ac/ac.sock" "$work/.ac/ac.lock"
        [ -d "$cache/ws" ] && cp -Rp "$cache/ws" "$work/ws"
        [ -d "$cache/fixture" ] && cp -Rp "$cache/fixture" "$work/fixture"
        case "$theme" in
            light)    printf 'light\n'    > "$work/.ac/tui-theme" ;;
            terminal) printf 'terminal\n' > "$work/.ac/tui-theme" ;;
            *)        printf 'dark\n'     > "$work/.ac/tui-theme" ;;
        esac
    fi
    # `# auth: fixture` imports the scripted session credential so submit
    # preview/send exercise the authenticated fixture path (no real
    # AtCoder traffic). Applies to both plain and `# prep:` states.
    if [ "$(meta "$spec" auth)" = fixture ]; then
        printf 'e2e-fixture-session\n' | (cd "$work" && env \
            AC_ATCODER_FIXTURE_DIR="$work/fixture" \
            "$AC_BIN" --project "$work" auth import >/dev/null)
    fi
}

run_one() { # run_one <scenario-name> <size> <theme>
    local name=$1 size=$2 theme=$3 spec work tape gif png w h theme_name launch charon journal run_id verify_json
    spec=$SCEN_DIR/$name.txt
    [ -f "$spec" ] || { echo "no scenario $name" >&2; exit 2; }
    # `# sizes:` restricts the capture matrix for band-dependent
    # scenarios — e.g. docked-sidebar flows cannot run where the
    # sidebar is a picker overlay (Compact/Narrow bands).
    local sizes_meta
    sizes_meta=$(meta "$spec" sizes)
    if [ -n "$sizes_meta" ]; then
        case " $sizes_meta " in
            *" $size "*) ;;
            *) echo "skip $name $size $theme (sizes: $sizes_meta)"; return 0 ;;
        esac
    fi
    read -r w h <<< "$(size_px "$size")"
    theme_name=$(vhs_theme "$theme")
    work=$WORK/$name-$size-$theme
    # Daemons outlive captures by design. A stale daemon rooted in
    # this workdir would survive `rm -rf`, lose its lock/socket
    # inodes, and run a second watcher against the recreated state —
    # observed as an unbounded analysis requeue storm (#457). Kill
    # any process rooted here first; the endpoint check keeps the
    # common no-daemon case free of the directory scan.
    if [ -e "$work/.ac/ac.sock" ]; then
        for pid in $(lsof +D "$work" -d cwd -t 2>/dev/null); do
            kill "$pid" 2>/dev/null || true
        done
        sleep 1
    fi
    rm -rf "$work"; mkdir -p "$work"

    # `# charon:` scenarios need an analyzer (real pin, or a stub for
    # the running/failed states). Resolve and export BEFORE
    # prepare_work: `ac join` inside setup_state spawns the per-state
    # daemon, and the daemon's environment is fixed at spawn — a late
    # AC_CHARON would leave analysis jobs unable to find Charon
    # ("not installed" despite a resolved binary).
    charon=
    # Never inherit AC_CHARON across scenarios in one batch run — a
    # `charon:` scenario would otherwise leak its binary into later
    # scenarios that expect the not-installed path.
    unset AC_CHARON
    case "$(meta "$spec" charon)" in
        ""|0|none) ;;
        *)
            charon=$(charon_for_spec "$spec")
            if [ -z "$charon" ] || [ ! -x "$charon" ]; then
                echo "warning: $name requests charon but none resolved" >&2
                charon=
            else
                export AC_CHARON=$charon
            fi
            ;;
    esac

    prepare_work "$work" "$spec" "$theme" || return 1

    tape=$work/cap.tape
    gif=$work/cap.gif
    png=$OUT/$(echo "$size" | tr 'x' '-')-$theme/$name.png
    mkdir -p "$(dirname "$png")"

    # `# watch_ms:` overrides the daemon's analysis-watcher poll —
    # `0` disables it, which keeps a deliberately stale automation
    # record from being healed before the capture.
    local watch_ms
    watch_ms=$(meta "$spec" watch_ms)
    journal=$work/journal.txt
    launch="env AC_ATCODER_FIXTURE_DIR='$work/fixture' AC_CLIPBOARD=true AC_EDITOR=true AC_TUI_JOURNAL='$journal' ${charon:+AC_CHARON='$charon'} ${watch_ms:+AC_ANALYZE_WATCH_MS='$watch_ms'} '$AC_BIN' --project '$work' tui"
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
        # Scenario body (VHS commands verbatim). `Checkpoint` lines are
        # assert-driver-only markers — VHS would reject them.
        grep -v '^#' "$spec" | grep -v '^Checkpoint ' | grep -v '^[[:space:]]*$'
        # Hold the final state briefly, then end the tape; the last
        # frame is the captured surface.
        echo "Sleep 2s"
    } > "$tape"

    echo "=== capture $name $size $theme"
    (cd "$work" && "$VHS" cap.tape >/dev/null 2>&1) || {
        echo "vhs failed for $name" >&2; return 1; }
    # Same-run state gate: the journal was written by the captured TUI
    # itself, so a state miss fails the capture instead of producing a
    # plausible-looking PNG of the wrong screen (issue #457 review 3).
    local verify_out verify_rc=0
    verify_out=$(VERIFY_SIZE=$size "$ROOT/scripts/tui-capture/verify-state.sh" "$spec" "$journal") || verify_rc=$?
    printf '%s\n' "$verify_out"
    if [ "$verify_rc" -ne 0 ]; then
        echo "state verify failed for $name $size $theme" >&2
        return 1
    fi
    "$FFMPEG" -y -v error -sseof -0.4 -i "$gif" -frames:v 1 "$png" || {
        echo "ffmpeg failed for $name" >&2; return 1; }
    sha=$(shasum -a 256 "$png" | cut -d' ' -f1)
    desc=$(meta "$spec" description)
    fixture_kind=$(meta "$spec" fixture); fixture_kind=${fixture_kind:-alg}
    # State asserts: `# assert: <substring>` lines the companion
    # assert.sh pass must find in the rendered screen text.
    asserts=$(sed -n 's/^# assert: //p' "$spec" | paste -sd'|' -)
    charon_prov=none
    [ -n "$charon" ] && charon_prov=$(charon_provenance "$charon")
    # Debug vs release must be distinguishable in the freeze evidence.
    case "$AC_BIN" in
        */release/*) ac_profile=release ;;
        *)           ac_profile=debug ;;
    esac
    # Repro stays repo-relative; the binary is identified by sha256,
    # not by a local absolute path.
    repro="CAP_OUT=docs/verification/tui-v2/captures scripts/tui-capture/run.sh $name $size $theme"
    json_escape() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'; }
    # run_id ties the PNG to this exact capture execution; verify carries
    # the same-run journal verdict (matched checkpoints + frame numbers).
    run_id="$name-$size-$theme-$(date +%s)"
    verify_json=$(printf '%s' "$verify_out" | sed 's/"/\\"/g')
    printf '{"file":"%s","sha256":"%s","scenario":"%s","size":"%s","theme":"%s","state":"%s","fixture":"%s","charon":"%s","asserts":"%s","verify":"%s","run_id":"%s","description":"%s","repro":"%s","code_sha":"%s","binary_sha256":"%s","profile":"%s"}\n' \
        "${png#$OUT/}" "$sha" "$name" "$size" "$theme" \
        "$(json_escape "$(meta "$spec" state)")" "$fixture_kind" \
        "$(json_escape "$charon_prov")" "$(json_escape "$asserts")" \
        "$verify_json" "$run_id" \
        "$(json_escape "$desc")" "$repro" \
        "$(git -C "$ROOT" rev-parse HEAD)" \
        "$(shasum -a 256 "$AC_BIN" | cut -d' ' -f1)" "$ac_profile" >> "$MANIFEST"
    echo "  -> $png"
    # The TUI spawns a per-project daemon that would otherwise leak
    # for every capture; stop it once the recording is done.
    "$AC_BIN" --project "$work" daemon stop >/dev/null 2>&1 || true
    # State dirs are ~10-50MB each; a full freeze would exhaust the
    # disk, so drop the scratch dir once the PNG and manifest entry
    # are durable. Failed captures return early and keep it for debug.
    rm -rf "$work"
}

list_scenarios() {
    (cd "$SCEN_DIR" && find . -name '*.txt' | sed 's|^\./||; s|\.txt$||' | sort)
}

verify_manifest() {
    # Re-hash every manifest entry; any missing file or digest drift
    # fails the freeze.
    local ok=0 bad=0 line file sha actual png_path
    while IFS= read -r line; do
        file=$(printf '%s' "$line" | sed -n 's/.*"file":"\([^"]*\)".*/\1/p')
        sha=$(printf '%s' "$line" | sed -n 's/.*"sha256":"\([^"]*\)".*/\1/p')
        case "$file" in
            /*) png_path=$file ;;
            *)  png_path=$OUT/$file ;;
        esac
        if [ -z "$file" ] || [ ! -f "$png_path" ]; then
            echo "MISSING $file"; bad=$((bad + 1)); continue
        fi
        actual=$(shasum -a 256 "$png_path" | cut -d' ' -f1)
        if [ "$actual" != "$sha" ]; then
            echo "DIGEST-MISMATCH $file"; bad=$((bad + 1)); continue
        fi
        ok=$((ok + 1))
    done < "$MANIFEST"
    echo "verify: ok=$ok bad=$bad"
    [ "$bad" -eq 0 ]
}

main() {
    mkdir -p "$OUT" "$WORK"
    if [ "${1:-}" = "--verify" ]; then
        verify_manifest
        exit $?
    fi
    local scen_list="" sizes="" themes="" explicit=""
    for a in "$@"; do
        case "$a" in
            --list) list_scenarios; exit 0 ;;
            all) scen_list="$scen_list $(list_scenarios)" ;;
            *@*) explicit="$explicit $a" ;;
            [0-9]*x[0-9]*) sizes="$sizes $a" ;;
            dark|light|terminal) themes="$themes $a" ;;
            *) scen_list="$scen_list $a" ;;
        esac
    done
    # Explicit `scenario@size@theme` triples bypass the cartesian
    # product — used to resume a partial freeze without recapturing
    # completed combos.
    if [ -n "$explicit" ]; then
        for t in $explicit; do
            sc=${t%%@*}; rest=${t#*@}; sz=${rest%%@*}; th=${rest#*@}
            run_one "$sc" "$sz" "$th"
        done
        return 0
    fi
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

if [ "${TUI_CAPTURE_LIB:-}" != 1 ]; then
    main "$@"
fi

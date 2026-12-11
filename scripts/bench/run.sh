#!/bin/sh
# Performance benchmark harness for the v0.4.0 performance contract
# (docs/requirements/quality-acceptance.md §2, issue #409).
#
#   scripts/bench/run.sh <results_dir> [full]
#
# Measures the `ac` binary under test end-to-end on macOS/Linux:
#
#   cli/       per-invocation wall time of local CLI operations
#   ipc/       raw IPC round-trip samples (ac-ipc ipc_bench example)
#   tui/       TUI first-byte/first-frame/input latency + RSS (expect PTY)
#   analyze/   ac analyze source hit/warm/cold timings, cancel latency,
#              concurrent CLI latency, RSS/CPU probes
#   corpus/    per-task ac-eval wall time over eval/corpus ("full" only)
#   summary.md P50/P95/max table vs the contract targets
#
# Environment:
#   AC_BIN         binary under test (default target/release/ac,
#                  falling back to target/debug/ac)
#   IPC_BENCH_BIN  prebuilt ipc_bench example (default: cargo builds it)
#   AC_CHARON      pinned charon binary; required for analyze/corpus
#                  sections (falls back to .tmp/charon/charon if present)
#   BENCH_N        CLI/IPC sample count (default 30)
#   BENCH_IDLE_SECS idle-CPU observation window (default 20)
#   BENCH_WORK     scratch root (default <repo>/.tmp/bench, git-ignored)
#
# The fixture transport (scripts/scenarios/fixtures) keeps everything offline;
# no atcoder.jp traffic and no submissions occur.

set -eu

DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$DIR/../.." && pwd)
OUT=${1:?usage: run.sh <results_dir> [full]}
MODE=${2:-quick}
WORK=${BENCH_WORK:-$ROOT/.tmp/bench}
N=${BENCH_N:-30}
IDLE_SECS=${BENCH_IDLE_SECS:-20}

if [ -z "${AC_BIN:-}" ]; then
    if [ -x "$ROOT/target/release/ac" ]; then
        AC_BIN=$ROOT/target/release/ac
    else
        AC_BIN=$ROOT/target/debug/ac
    fi
fi
[ -x "$AC_BIN" ] || { echo "bench: ac binary not found: $AC_BIN" >&2; exit 1; }

# expect is only needed for the TUI probe; hosts without it (minimal
# Linux/WSL images) skip that section rather than fail the whole run.
HAVE_EXPECT=0
command -v expect >/dev/null 2>&1 && HAVE_EXPECT=1
command -v rustc >/dev/null 2>&1 || {
    echo "bench: 'rustc' not found (run 'mise install')" >&2; exit 1; }

CHARON=${AC_CHARON:-}
if [ -z "$CHARON" ] && [ -x "$ROOT/.tmp/charon/charon" ]; then
    CHARON=$ROOT/.tmp/charon/charon
fi
HAVE_CHARON=0
[ -n "$CHARON" ] && [ -x "$CHARON" ] && HAVE_CHARON=1

# Project-local ac state: the bench work dir is itself the ac project
# root, so state, daemon endpoint, caches, and workspaces all live under
# $WORK/.ac instead of user-global XDG locations.
export AC_ATCODER_FIXTURE_DIR=$WORK/fixture
export AC_CLIPBOARD=true
[ "$HAVE_CHARON" = 1 ] && export AC_CHARON=$CHARON

mkdir -p "$OUT/cli" "$OUT/ipc" "$OUT/tui" "$OUT/analyze" "$OUT/corpus" "$WORK/bin" "$WORK/out"

# --- build the single-file sampler ------------------------------------
if [ ! -x "$WORK/bin/sample" ] || [ "$DIR/sample.rs" -nt "$WORK/bin/sample" ]; then
    rustc --edition 2021 -O "$DIR/sample.rs" -o "$WORK/bin/sample"
fi
SAMPLE=$WORK/bin/sample

# --- helpers ------------------------------------------------------------
now_ms() {
    # perl core on most systems; minimal Linux images may lack
    # Time::HiRes, so fall back to python3 then whole seconds.
    perl -MTime::HiRes=time -e 'printf "%.3f", time*1000' 2>/dev/null && return
    python3 -c 'import time; print(f"{time.time()*1000:.3f}")' 2>/dev/null && return
    echo "$(date +%s)000"
}

ac() { "$AC_BIN" --project "$WORK" "$@"; }

pct() { # pct <file> <p> -> nearest-rank percentile of samples
    sort -n "$1" | awk -v p="$2" '
        { a[NR] = $1 }
        END {
            if (NR == 0) { print "nan"; exit }
            i = int((p / 100.0) * NR + 0.999999)
            if (i < 1) i = 1
            if (i > NR) i = NR
            printf "%.3f", a[i]
        }'
}

stats() { # stats <file> -> "n p50 p95 max"
    f=$1
    n=$(wc -l < "$f" | tr -d ' ')
    [ "$n" = 0 ] && { echo "0 nan nan nan"; return; }
    echo "$n $(pct "$f" 50) $(pct "$f" 95) $(sort -n "$f" | tail -1)"
}

record() { # record <name> <file> -> append summary line
    name=$1; file=$2
    set -- $(stats "$file")
    printf '| %s | %s | %s | %s | %s |\n' "$name" "$1" "$2" "$3" "$4" >> "$OUT/summary.md"
}

sample_cli() { # sample_cli <name> <n> <cmd...>
    name=$1; shift
    n=${1:-$N}; shift || true
    [ "${1:-}" = "--" ] && shift
    "$SAMPLE" --n "$n" --warmup 1 -- "$@" > "$OUT/cli/$name.samples" 2> "$OUT/cli/$name.err" || {
        echo "bench: cli sample $name had failures; see $OUT/cli/$name.err" >&2
    }
}

# --- fixture + workspace ------------------------------------------------
if [ ! -d "$WORK/fixture" ]; then
    cp -r "$ROOT/scripts/scenarios/fixtures" "$WORK/fixture"
fi
"$AC_BIN" project init "$WORK" > "$WORK/out/project-init.txt" || {
    echo "bench: ac project init failed" >&2; cat "$WORK/out/project-init.txt" >&2; exit 1; }
WS=$WORK/ws
if [ ! -f "$WS/.ac/workspace.json" ]; then
    printf 'e2e-fixture-session\n' | ac --json auth import > "$WORK/out/auth.json" || {
        echo "bench: auth import failed" >&2; cat "$WORK/out/auth.json" >&2; exit 1; }
    ac --json contest join abc351 --workspace "$WS" --id bench > "$WORK/out/join.json" || {
        echo "bench: contest join failed" >&2; cat "$WORK/out/join.json" >&2; exit 1; }
    ac --json session prepare bench > "$WORK/out/prepare.json" || {
        echo "bench: session prepare failed" >&2; cat "$WORK/out/prepare.json" >&2; exit 1; }
fi
# Make sure the daemon is warm before timing.
ac --json session list > /dev/null

# --- solution source for analysis ---------------------------------------
# A std-only Rust program exercising several functions so Charon +
# lowering + binding + resource analysis do measurable work.
write_bench_source() {
    {
        cat <<'EOF'
use std::io::{self, Read, Write};

fn read_input() -> Vec<i64> {
    let mut s = String::new();
    io::stdin().read_to_string(&mut s).expect("read");
    s.split_whitespace().map(|t| t.parse().unwrap()).collect()
}

fn prefix_sum(a: &[i64]) -> Vec<i64> {
    let mut out = Vec::with_capacity(a.len() + 1);
    out.push(0);
    for &x in a {
        out.push(out.last().unwrap() + x);
    }
    out
}

fn range_sum(ps: &[i64], l: usize, r: usize) -> i64 {
    ps[r] - ps[l]
}

fn max_subarray(a: &[i64]) -> i64 {
    let mut best = i64::MIN;
    let mut cur = 0i64;
    for &x in a {
        cur = cur.max(x);
        best = best.max(cur);
        if cur < 0 { cur = 0; }
    }
    best
}

fn sort_desc(mut v: Vec<i64>) -> Vec<i64> {
    v.sort_unstable_by(|a, b| b.cmp(a));
    v
}

fn main() {
    let a = read_input();
    let ps = prefix_sum(&a);
    let mut total = 0i64;
    for i in 0..a.len() {
        total += range_sum(&ps, i, i + 1);
    }
    let best = max_subarray(&a);
    let top = sort_desc(a.clone());
    let mut out = io::BufWriter::new(io::stdout());
    writeln!(out, "{} {} {}", total, best, top.iter().take(3).sum::<i64>()).unwrap();
}
EOF
        # Extra functions keep the Charon compile non-trivial; count is
        # tunable via BENCH_EXTRA_FNS (default 0 for the quick pass).
        extra=${BENCH_EXTRA_FNS:-0}
        i=0
        while [ "$i" -lt "$extra" ]; do
            echo "fn bench_fn_$i(x: i64) -> i64 { x.wrapping_mul(31).wrapping_add($i) }"
            i=$((i + 1))
        done
    } > "$WS/a/src/main.rs"
}
write_bench_source

# Persist the Problem Spec once (required by `ac analyze source`).
if [ "$HAVE_CHARON" = 1 ] && [ ! -f "$WS/a/analysis/spec.json" ]; then
    ac analyze spec build a > "$WORK/out/spec_build.txt" 2>&1 || {
        echo "bench: spec build failed; analyze sections will be skipped" >&2
        cat "$WORK/out/spec_build.txt" >&2
        HAVE_CHARON=0
    }
fi

# Daemon pid helper (via `daemon status`, never spawns).
daemon_pid() {
    ac --json daemon status 2>/dev/null | sed -n 's/.*"pid":\([0-9][0-9]*\).*/\1/p' | head -1
}

rss_kb() { # rss_kb <pid>
    [ -n "$1" ] || return 0
    ps -o rss= -p "$1" 2>/dev/null | tr -d ' ' || true
}

# footprint_kb <pid>: physical footprint in KiB. On macOS `ps rss`
# counts malloc deferred-reclaim pages that the kernel can take back
# at any time, inflating post-analysis RSS by tens of MB; footprint
# reports only dirty pages. Empty output off macOS or on failure —
# callers record it alongside rss_kb, never instead of it.
footprint_kb() {
    [ -n "$1" ] || return 0
    [ "$(uname -s)" = "Darwin" ] || return 0
    footprint -p "$1" -f bytes 2>/dev/null \
        | awk '/Footprint:/{for(i=1;i<=NF;i++) if($i ~ /^[0-9]+$/) {printf "%.0f\n", $i/1024; exit}}' || true
}

cpu_secs() { # cumulative cpu seconds of pid
    t=$(ps -o time= -p "$1" 2>/dev/null | tr -d ' ')
    [ -n "$t" ] || { echo 0; return; }
    # formats: ss | mm:ss | hh:mm:ss | dd-hh:mm:ss
    echo "$t" | awk -F'[:-]' '{
        n=NF
        s=$n+0
        if (n>=2) s+=$(n-1)*60
        if (n>=3) s+=$(n-2)*3600
        if (n>=4) s+=$(n-3)*86400
        printf "%.2f", s
    }'
}

DAEMON_PID=$(daemon_pid)

# --- summary header ------------------------------------------------------
{
    echo "# ac performance bench — $(date -u +%Y-%m-%dT%H:%M:%SZ)"
    echo
    echo "- binary: $AC_BIN ($(ac --version 2>/dev/null | head -1 || echo '?'))"
    echo "- platform: $(uname -srm)"
    echo "- charon: ${CHARON:-none}"
    echo "- samples per CLI/IPC metric: $N"
    echo
    echo "| metric | n | P50 ms | P95 ms | max ms |"
    echo "| --- | ---: | ---: | ---: | ---: |"
} > "$OUT/summary.md"

# ======================================================================
# 1. CLI local operations (contract: P95 targets in quality-acceptance §2.1)
# ======================================================================
echo "bench: cli samples"
sample_cli version 10 -- "$AC_BIN" --version
sample_cli completions 10 -- "$AC_BIN" completions bash
sample_cli session_list $N -- "$AC_BIN" --project "$WORK" --json session list
sample_cli problem_list $N -- "$AC_BIN" --project "$WORK" --json --session bench problem list
sample_cli problem_get $N -- "$AC_BIN" --project "$WORK" --json --session bench problem get abc351_a
sample_cli cases_list_only $N -- "$AC_BIN" --project "$WORK" --json --session bench algorithm cases --problem a --list-only
sample_cli daemon_status $N -- "$AC_BIN" --project "$WORK" --json daemon status

for f in "$OUT"/cli/*.samples; do
    [ -f "$f" ] || continue
    record "$(basename "$f" .samples)" "$f"
done

# ======================================================================
# 2. IPC round-trip (contract: 5ms P95)
# ======================================================================
echo "bench: ipc samples"
IPC_BENCH=${IPC_BENCH_BIN:-}
if [ -z "$IPC_BENCH" ]; then
    (cd "$ROOT" && cargo build -q --release -p ac-ipc --example ipc_bench) || {
        echo "bench: ipc_bench build failed; skipping ipc section" >&2
        IPC_BENCH=skip
    }
    IPC_BENCH=$ROOT/target/release/examples/ipc_bench
fi
if [ "$IPC_BENCH" != "skip" ] && [ -x "$IPC_BENCH" ]; then
    SOCK=$WORK/.ac/ac.sock
    "$IPC_BENCH" --socket "$SOCK" --method ping --n "$N" \
        > "$OUT/ipc/ping.samples" 2> "$OUT/ipc/ping.err" || \
        echo "bench: ipc ping failed" >&2
    "$IPC_BENCH" --socket "$SOCK" --method session.list --n "$N" \
        > "$OUT/ipc/session_list.samples" 2> "$OUT/ipc/session_list.err" || \
        echo "bench: ipc session.list failed" >&2
    # auth.status: a daemon-side read with no params (problem.list needs
    # a resolved ResolvedTarget; the CLI problem_list metric covers the
    # heavier join path end-to-end).
    "$IPC_BENCH" --socket "$SOCK" --method auth.status --n "$N" \
        --params '{}' \
        > "$OUT/ipc/auth_status.samples" 2> "$OUT/ipc/auth_status.err" || true
    for f in "$OUT"/ipc/*.samples; do
        [ -f "$f" ] || continue
        record "ipc_$(basename "$f" .samples)" "$f"
    done
else
    echo "| ipc | - | skipped (no ipc_bench) | - | - |" >> "$OUT/summary.md"
fi

# ======================================================================
# 3. Daemon idle RSS + idle CPU
# ======================================================================
echo "bench: idle daemon probes"
if [ -n "$DAEMON_PID" ]; then
    echo "$DAEMON_PID" > "$OUT/analyze/daemon.pid"
    rss_kb "$DAEMON_PID" > "$OUT/analyze/daemon_idle_rss_kb.txt"
    footprint_kb "$DAEMON_PID" > "$OUT/analyze/daemon_idle_footprint_kb.txt"
    # CPU over the observation window (delta of cumulative cpu time).
    c0=$(cpu_secs "$DAEMON_PID")
    sleep "$IDLE_SECS"
    DAEMON_PID=$(daemon_pid)
    c1=$(cpu_secs "$DAEMON_PID")
    awk -v c0="$c0" -v c1="$c1" -v w="$IDLE_SECS" 'BEGIN{
        printf "idle_cpu_pct_one_core %.4f\n", (c1-c0)/w*100
    }' > "$OUT/analyze/daemon_idle_cpu.txt"
    cat "$OUT/analyze/daemon_idle_cpu.txt" >> "$OUT/summary.md"
else
    echo "bench: no daemon pid; idle probes skipped" >&2
fi

# ======================================================================
# 4. TUI first display / input latency / RSS
# ======================================================================
echo "bench: tui probe"
TTY_OUT=$WORK/out/tui_bench.txt
if [ "$HAVE_EXPECT" = 0 ]; then
    echo "bench: 'expect' not found; tui probe skipped" >&2
elif AC_BIN="$AC_BIN" AC_PROJECT="$WORK" TTY_EVIDENCE_WORK=$WORK expect -f "$DIR/tui.exp" > "$TTY_OUT" 2> "$WORK/out/tui_bench.err"; then
    cp "$TTY_OUT" "$OUT/tui/tui_bench.txt"
    grep -E 'first_byte_ms|first_frame_ms|input_ms|rss_kb' "$TTY_OUT" >> "$OUT/summary.md" || true
else
    echo "bench: tui probe failed; see $WORK/out/tui_bench.err" >&2
fi

# ======================================================================
# 5. Analysis: hit / warm / cold / cancel / concurrency / RSS
# ======================================================================
if [ "$HAVE_CHARON" = 1 ]; then
    echo "bench: analysis probes"
    ANALYZE_SRC=$WS/a/src/main.rs
    LLBC_CACHE=$WORK/.ac/cache/llbc

    # 5a. cache-hit path: repeat runs on unchanged input hit the
    # report cache (#418); warm it once, then time repeat runs.
    ac analyze source a --job-timeout-secs 120 > "$WORK/out/analyze_warmup.txt" 2>&1 || {
        echo "bench: initial analyze failed; see $WORK/out/analyze_warmup.txt" >&2
        tail -5 "$WORK/out/analyze_warmup.txt" >&2
    }
    "$SAMPLE" --n 5 --warmup 0 -- "$AC_BIN" analyze source a \
        > "$OUT/analyze/hit.samples" 2> "$OUT/analyze/hit.err" || true
    record analyze_hit "$OUT/analyze/hit.samples"

    # daemon RSS right after cached analyses (leak check baseline)
    DAEMON_PID=$(daemon_pid)
    rss_kb "$DAEMON_PID" > "$OUT/analyze/daemon_rss_after_hit_kb.txt"
    footprint_kb "$DAEMON_PID" > "$OUT/analyze/daemon_footprint_after_hit_kb.txt"

    # 5b. warm re-analysis: mutate the source each run so the snapshot
    # digest (and thus the llbc cache key) changes; toolchain and OS
    # caches stay warm.
    : > "$OUT/analyze/warm.samples"
    i=0
    while [ "$i" -lt 3 ]; do
        printf '\n// bench warm mutation %s\n' "$i" >> "$ANALYZE_SRC"
        t0=$(now_ms)
        ac analyze source a --job-timeout-secs 120 > /dev/null 2>> "$OUT/analyze/warm.err" || true
        t1=$(now_ms)
        awk -v a="$t0" -v b="$t1" 'BEGIN{printf "%.3f\n", b-a}' >> "$OUT/analyze/warm.samples"
        i=$((i + 1))
    done
    record analyze_warm_std "$OUT/analyze/warm.samples"

    # 5c. cold analysis: llbc AND report caches cleared before every
    # run — otherwise the report cache (#418) would serve the repeat
    # `analyze source a` and the "cold" number would measure a hit.
    REPORT_CACHE=$WORK/.ac/cache/analyze
    : > "$OUT/analyze/cold_std.samples"
    i=0
    while [ "$i" -lt 3 ]; do
        rm -rf "$LLBC_CACHE" "$REPORT_CACHE"
        t0=$(now_ms)
        # RSS sampler for the whole ac process family during this run.
        # `comm` prints the full executable path, so match on the
        # basename; a TOTAL marker line per sample feeds the aggregate
        # contract rows (ac family / compiler-included).
        (
            end=$(( $(date +%s) + 120 ))
            while [ "$(date +%s)" -lt "$end" ]; do
                ps -axo pid,rss,comm | awk '
                    {
                        n = split($3, parts, "/")
                        base = parts[n]
                        if (base ~ /^(ac|charon|rustc|cargo|rustdoc|clang|clang\+\+|cc|c\+\+|ld|ld64|ld_prime|rust-lld)$/) {
                            print $1, $2, base
                            total += $2
                            count++
                        }
                    }
                    END { if (count > 0) print "TOTAL", total, "ac-family" }
                ' >> "$OUT/analyze/procs_during_cold.txt"
                sleep 0.2 2>/dev/null || sleep 1
            done
        ) &
        SAMPLER=$!
        ac analyze source a --job-timeout-secs 120 > /dev/null 2>> "$OUT/analyze/cold_std.err" || true
        kill "$SAMPLER" 2>/dev/null || true
        wait "$SAMPLER" 2>/dev/null || true
        t1=$(now_ms)
        awk -v a="$t0" -v b="$t1" 'BEGIN{printf "%.3f\n", b-a}' >> "$OUT/analyze/cold_std.samples"
        # RSS 5s after analysis ends
        sleep 5
        DAEMON_PID=$(daemon_pid)
        rss_kb "$DAEMON_PID" > "$OUT/analyze/daemon_rss_after_cold_$i.txt"
        footprint_kb "$DAEMON_PID" > "$OUT/analyze/daemon_footprint_after_cold_$i.txt"
        i=$((i + 1))
    done
    record analyze_cold_std "$OUT/analyze/cold_std.samples"

    # peak RSS per process name during cold runs, plus the per-sample
    # family total (TOTAL marker lines) for the aggregate contract rows.
    if [ -s "$OUT/analyze/procs_during_cold.txt" ]; then
        awk '$1 == "TOTAL" { if ($2 > total) total = $2; next }
             { rss[$3] = ($2 > rss[$3] ? $2 : rss[$3]) }
             END {
                 for (c in rss) printf "rss_peak_%s_kb %d\n", c, rss[c]
                 if (total > 0) printf "rss_peak_ac_family_kb %d\n", total
             }' "$OUT/analyze/procs_during_cold.txt" | sort >> "$OUT/summary.md"
    fi

    # daemon memory probes: ps RSS counts reclaimable malloc pages on
    # macOS; footprint_kb (when available) is the dirty-page truth.
    {
        for pair in \
            "daemon_idle_rss_kb daemon_idle_rss_kb.txt" \
            "daemon_rss_after_hit_kb daemon_rss_after_hit_kb.txt" \
            "daemon_rss_after_cold_0_kb daemon_rss_after_cold_0.txt" \
            "daemon_rss_after_cold_1_kb daemon_rss_after_cold_1.txt" \
            "daemon_rss_after_cold_2_kb daemon_rss_after_cold_2.txt" \
            "daemon_idle_footprint_kb daemon_idle_footprint_kb.txt" \
            "daemon_footprint_after_hit_kb daemon_footprint_after_hit_kb.txt" \
            "daemon_footprint_after_cold_0_kb daemon_footprint_after_cold_0.txt" \
            "daemon_footprint_after_cold_1_kb daemon_footprint_after_cold_1.txt" \
            "daemon_footprint_after_cold_2_kb daemon_footprint_after_cold_2.txt"; do
            set -- $pair
            v=$(cat "$OUT/analyze/$2" 2>/dev/null | head -1)
            [ -n "$v" ] && echo "$1 $v"
        done
    } >> "$OUT/summary.md"

    # 5d. cancel latency + compute stop + concurrency under analysis.
    # Top up the source so Charon stays busy long enough to observe.
    EXTRA=${BENCH_CANCEL_FNS:-40000}
    {
        cat "$ANALYZE_SRC"
        i=0
        while [ "$i" -lt "$EXTRA" ]; do
            echo "fn cancel_fn_$i(x: i64) -> i64 { x.wrapping_mul(17).wrapping_add($i) }"
            i=$((i + 1))
        done
    } > "$ANALYZE_SRC.big"
    cp "$ANALYZE_SRC" "$ANALYZE_SRC.orig"
    cp "$ANALYZE_SRC.big" "$ANALYZE_SRC"
    rm -rf "$LLBC_CACHE"

    t0=$(now_ms)
    ac --json analyze source a --no-wait --job-timeout-secs 300 \
        > "$WORK/out/analyze_submit.json" 2>&1 || true
    t1=$(now_ms)
    RUN=$(sed -n 's/.*"run"[ :]*"\([^"]*\)".*/\1/p' "$WORK/out/analyze_submit.json" | head -1)
    awk -v a="$t0" -v b="$t1" 'BEGIN{printf "analyze_submit_ms %.3f\n", b-a}' >> "$OUT/summary.md"

    if [ -n "$RUN" ]; then
        # wait until the run reports running, then measure cancel latency
        for i in $(seq 1 100); do
            st=$(ac --json analyze source --status "$RUN" 2>/dev/null | \
                sed -n 's/.*"status"[ :]*"\([^"]*\)".*/\1/p' | head -1)
            [ "$st" = "running" ] && break
            sleep 0.1 2>/dev/null || sleep 1
        done

        # concurrency probe: CLI ops while analysis runs
        : > "$OUT/analyze/concurrent_cli.samples"
        (
            i=0
            while [ "$i" -lt 20 ]; do
                "$SAMPLE" --n 5 --warmup 0 -- "$AC_BIN" --json session list \
                    >> "$OUT/analyze/concurrent_cli.samples" 2>/dev/null || true
                i=$((i + 1))
            done
        ) &
        CONC=$!

        t0=$(now_ms)
        ac --json analyze source --cancel "$RUN" > "$WORK/out/analyze_cancel.json" 2>&1 || true
        t1=$(now_ms)
        awk -v a="$t0" -v b="$t1" 'BEGIN{printf "analyze_cancel_ms %.3f\n", b-a}' >> "$OUT/summary.md"

        # compute stop: poll daemon activity until no analysis/job is
        # running — the authoritative signal (pgrep on comm names is
        # unreliable across platforms and catches unrelated builds).
        t0=$(now_ms)
        i=0
        while [ "$i" -lt 100 ]; do
            active=$("$AC_BIN" --json daemon status 2>/dev/null | \
                grep -o '"running":[0-9]\+' | grep -o '[0-9]\+$' | \
                awk '{s+=$1} END{print s+0}')
            if [ "$active" = "0" ]; then
                break
            fi
            sleep 0.1 2>/dev/null || sleep 1
            i=$((i + 1))
        done
        t1=$(now_ms)
        awk -v a="$t0" -v b="$t1" -v it="$i" 'BEGIN{
            if (it < 100) printf "analyze_stop_ms %.3f\n", b-a
            else print "analyze_stop_ms still_running"
        }' >> "$OUT/summary.md"
        wait "$CONC" 2>/dev/null || true
        record analyze_concurrent_cli_p95 "$OUT/analyze/concurrent_cli.samples"
    fi
    cp "$ANALYZE_SRC.orig" "$ANALYZE_SRC"
    rm -f "$ANALYZE_SRC.big" "$ANALYZE_SRC.orig"

    # 5e. memory accumulation: daemon RSS across repeated analyses.
    : > "$OUT/analyze/daemon_rss_series_kb.txt"
    : > "$OUT/analyze/daemon_footprint_series_kb.txt"
    i=0
    while [ "$i" -lt 5 ]; do
        printf '\n// bench leak check %s\n' "$i" >> "$ANALYZE_SRC"
        ac analyze source a --job-timeout-secs 120 > /dev/null 2>> "$OUT/analyze/concurrent.err" || true
        DAEMON_PID=$(daemon_pid)
        rss_kb "$DAEMON_PID" >> "$OUT/analyze/daemon_rss_series_kb.txt"
        footprint_kb "$DAEMON_PID" >> "$OUT/analyze/daemon_footprint_series_kb.txt"
        i=$((i + 1))
    done
fi

# ======================================================================
# 6. Fixed 40-task corpus per-task wall time + ext/std cold split
# ======================================================================
if [ "$MODE" = "full" ] && [ "$HAVE_CHARON" = 1 ]; then
    echo "bench: corpus eval (this takes a while)"
    EVAL_BIN=$ROOT/target/release/ac-eval
    [ -x "$EVAL_BIN" ] || EVAL_BIN=$ROOT/target/debug/ac-eval
    if [ ! -x "$EVAL_BIN" ]; then
        (cd "$ROOT" && cargo build -q -p ac-eval) || EVAL_BIN=
    fi
    if [ -n "$EVAL_BIN" ]; then
        mkdir -p "$OUT/corpus/results"
        rm -rf "$LLBC_CACHE" 2>/dev/null || true
        LLBC_CACHE=$WORK/.ac/cache/llbc
        # Per-task wall time; first run of each task is a natural cold
        # extraction (content-keyed cache).
        while read -r task kind repo rel; do
            [ -n "$task" ] || continue
            t0=$(now_ms)
            (cd "$WORK" && "$EVAL_BIN" run "$ROOT/eval/corpus/$task" "$task" \
                "$OUT/corpus/results/$task.json") > /dev/null 2>&1 || true
            t1=$(now_ms)
            awk -v t="$task" -v k="$kind" -v a="$t0" -v b="$t1" \
                'BEGIN{printf "%s\t%s\t%.3f\n", t, k, b-a}' \
                >> "$OUT/corpus/per_task.tsv"
        done < "$ROOT/eval/corpus-map.txt"
        awk -F'\t' '{print $3}' "$OUT/corpus/per_task.tsv" | sort -n | tail -1 \
            > "$OUT/corpus/max_task_ms.txt"
        awk -F'\t' '$2=="std"{print $3}' "$OUT/corpus/per_task.tsv" | sort -n | tail -1 \
            > "$OUT/corpus/max_std_ms.txt"
        awk -F'\t' '$2=="ext"{print $3}' "$OUT/corpus/per_task.tsv" | sort -n | tail -1 \
            > "$OUT/corpus/max_ext_ms.txt"
        {
            echo
            echo "## corpus (40 tasks, cold extraction each)"
            echo "- max task ms: $(cat "$OUT/corpus/max_task_ms.txt")"
            echo "- max std ms:  $(cat "$OUT/corpus/max_std_ms.txt")"
            echo "- max ext ms:  $(cat "$OUT/corpus/max_ext_ms.txt")"
        } >> "$OUT/summary.md"
        # warm/cache-hit pass: rerun everything, .llbc cache now warm.
        : > "$OUT/corpus/per_task_warm.tsv"
        while read -r task kind repo rel; do
            [ -n "$task" ] || continue
            t0=$(now_ms)
            (cd "$WORK" && "$EVAL_BIN" run "$ROOT/eval/corpus/$task" "$task" \
                "$OUT/corpus/results/$task.warm.json") > /dev/null 2>&1 || true
            t1=$(now_ms)
            awk -v t="$task" -v k="$kind" -v a="$t0" -v b="$t1" \
                'BEGIN{printf "%s\t%s\t%.3f\n", t, k, b-a}' \
                >> "$OUT/corpus/per_task_warm.tsv"
        done < "$ROOT/eval/corpus-map.txt"
        awk -F'\t' '{print $3}' "$OUT/corpus/per_task_warm.tsv" | sort -n | tail -1 \
            > "$OUT/corpus/max_task_warm_ms.txt"
        echo "- max task warm(ms, llbc cache hit) ms: $(cat "$OUT/corpus/max_task_warm_ms.txt")" \
            >> "$OUT/summary.md"
    fi
fi

# ======================================================================
# teardown: stop the bench daemon so RSS probes are not polluted
# ======================================================================
ac daemon stop > /dev/null 2>&1 || true

echo "bench: done -> $OUT"
echo "---- summary ----"
cat "$OUT/summary.md"

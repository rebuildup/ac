#!/bin/sh
# Populate a capture work dir with a completed heuristic workflow
# (issue #457): toolset ready -> train seed set -> experiment x1 with
# two rustc-built candidates -> finished eval -> promoted winner.
# Runs entirely against the fixture transport; no atcoder.jp traffic.
#
# Usage: prep-heuristic.sh <workdir>   (expects .ac/, fixture/, ws/)
set -eu

work=$1
ac=${AC_BIN:-ac}
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)

# $work is the ac project root (#480): cwd discovery resolves
# .ac/project.json for every command below, including the ws/a
# subshell callers that walk ancestors back to $work.
export AC_ATCODER_FIXTURE_DIR="$work/fixture"
cd "$work"

# Session id of the joined ahc999 session (only session in fresh state).
sid=$("$ac" session list --json | sed -n 's/.*"id":"\(s-[^"]*\)".*/\1/p' | head -1)
[ -n "$sid" ] || { echo "prep-heuristic: no session found" >&2; exit 1; }

# Candidate sources live outside the scaffolded workspace on purpose:
# heuristic candidates are arbitrary pinned .rs files.
cp "$root/scripts/tty-evidence/solutions/solver.rs" "$work/solver.rs"
cp "$root/scripts/tty-evidence/solutions/solver2.rs" "$work/solver2.rs"

"$ac" heuristic toolset prepare \
    --problem a --score-direction max --score-kind absolute \
    --archive-url "file://$work/fixture/batch-tools.zip" \
    --session "$sid" >/dev/null

toolset_id=$("$ac" heuristic toolset list --json \
    | sed -n 's/.*"id":"\([^"]*\)".*/\1/p' | head -1)
[ -n "$toolset_id" ] || { echo "prep-heuristic: no ready toolset" >&2; exit 1; }

seed_id=$("$ac" heuristic seeds define --kind train --range 1 20 1 --json \
    | sed -n 's/.*"id":"\([^"]*\)".*/\1/p' | head -1)
[ -n "$seed_id" ] || { echo "prep-heuristic: seed define failed" >&2; exit 1; }

# A disjoint eval-kind set stays OUT of the experiment manifest:
# `eval --holdout` covers exactly the eval-kind sets the experiment did
# not select on, so attaching it here would empty the holdout pool.
eval_seed_id=$("$ac" heuristic seeds define --kind eval --range 101 120 1 --json \
    | sed -n 's/.*"id":"\([^"]*\)".*/\1/p' | head -1)
[ -n "$eval_seed_id" ] || { echo "prep-heuristic: eval seed define failed" >&2; exit 1; }

# The owning session is persisted on the record; without it the TUI's
# session-scoped experiment list never sees x1.
"$ac" --session "$sid" heuristic experiment define x1 \
    --toolset "$toolset_id" --seed-set "$seed_id" \
    --candidate "solver=$work/solver.rs" \
    --candidate "solver2=$work/solver2.rs" \
    --build solver=rustc --build solver2=rustc \
    --snapshot copy >/dev/null

"$ac" heuristic eval x1 --wait >/dev/null
# Holdout evidence for the Evaluation surface: same candidates on the
# eval-kind seeds they were not selected on.
"$ac" heuristic eval x1 --holdout --wait >/dev/null

# solver2 prints 1 vs solver's 0 under a maximize contract, so it is
# the winner the flow promotes.
"$ac" heuristic promote x1 --candidate solver2 >/dev/null

echo "prep-heuristic: populated ($toolset_id / $seed_id / x1)"

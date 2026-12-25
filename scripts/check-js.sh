#!/usr/bin/env bash
# check-js.sh — syntax-check every *.js file under DIR.
# `node --check` inspects only its first file argument (later
# arguments become process.argv), so each file needs its own
# invocation via `xargs -n 1`. -print0/-0 keep filenames with
# whitespace intact; pipefail propagates the first failure.
set -euo pipefail

dir="${1:?usage: check-js.sh <dir>}"
if [ -z "$(find "$dir" -name '*.js' -print -quit)" ]; then
    exit 0
fi
find "$dir" -name '*.js' -print0 | xargs -0 -n 1 node --check

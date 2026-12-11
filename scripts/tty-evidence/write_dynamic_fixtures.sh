#!/bin/sh
# Regenerates the dynamic fixture pages that depend on the submitted
# source: the submissions/me row (live timestamp + exact byte size) and
# the submission detail page embedding the source. Ported from
# scripts/scenarios/run.sh so the tty-evidence harness reproduces the same
# dynamic fixture state (issue #255).
#
# The live timestamp and byte size are required for the daemon's
# metadata-based official-id resolution: a static row can never fall
# inside the ±10min match window, leaving submissions stuck in
# 'accepted' (issue #482).
#
# Usage: write_dynamic_fixtures.sh <fixture-dir> <source-file> \
#          <contest> <task-path> <task-label>
set -eu

fixture_dir=$1
source=$2
contest=$3
task=$4
label=$5

size=$(wc -c < "$source" | tr -d ' ')
now=$(TZ=Asia/Tokyo date +"%Y-%m-%d %H:%M:%S+0900")
cat > "$fixture_dir/entries/submissions_me.html" <<EOF
<!doctype html>
<html><body>
<table class="table table-striped">
<tbody>
<tr>
<td>$now</td>
<td><a href="/contests/$contest/tasks/$task">$label</a></td>
<td><a href="/users/me">me</a></td>
<td>Rust</td>
<td>-</td>
<td>${size} Byte</td>
<td>AC</td>
<td>10 ms</td>
<td>100 KB</td>
<td><a href="/contests/$contest/submissions/987654">Details</a></td>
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

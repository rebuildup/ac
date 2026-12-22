#!/usr/bin/env bash
# validate-release.sh — release/freeze lane: the full worker gate plus
# a locked release-profile build, on every matrix OS. Entry points:
# release-* PRs to main and workflow_dispatch (see ci-classify.sh).
set -euo pipefail
cd "$(dirname "$0")/.."

"$(dirname "$0")/validate-fast.sh"
cargo build --release --locked

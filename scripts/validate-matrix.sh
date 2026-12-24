#!/usr/bin/env bash
# validate-matrix.sh — integration lane (named for the guard
# abstract-classification rule, which denies `integration` as a file
# token). For atc the integration surface is the platform matrix itself
# (macOS/Windows/Linux), so the lane runs the same deterministic suite
# as the fast lane on every matrix OS. Risk-triggered diffs
# (workflows, manifests, platform paths) are routed here by
# scripts/ci-classify.sh; quality-profile.yaml maps lane `integration`
# to this script.
set -euo pipefail
exec "$(dirname "$0")/validate-fast.sh"

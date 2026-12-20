#!/usr/bin/env bash
# ci-classify.sh — CI lane classifier for the ADR-0038 lane contract.
#
# Interim repo-local implementation: the common CI router specified by
# aude-skills ADR-0038 / templates/quality does not exist upstream yet
# (rebuildup/aude-skills#349). This script applies the same lane matrix
# declared in quality-profile.yaml so ci.yml stays a thin caller; it is
# replaced by the common router once available.
#
# Reads event context from env vars (set by the route job in ci.yml) and
# prints `lane=` / `matrix=` lines for $GITHUB_OUTPUT.
#
# Env:
#   EVENT_NAME    github.event_name (pull_request | push | workflow_dispatch)
#   GIT_REF       github.ref
#   BASE_REF      github.base_ref (PR only)
#   HEAD_REF      github.head_ref (PR only)
#   PR_BASE_SHA   pull_request.base.sha
#   HEAD_SHA      github.sha
#   BEFORE_SHA    github.event.before (push only)
#   CI_CLASSIFY_FILES  optional newline-separated file list override
#                      (used for local verification; bypasses git diff)
set -euo pipefail

EVENT="${EVENT_NAME:-}"
GIT_REF="${GIT_REF:-}"
BASE_REF="${BASE_REF:-}"
PR_BASE_SHA="${PR_BASE_SHA:-}"
HEAD_SHA="${HEAD_SHA:-}"

lane="fast"

case "$EVENT" in
  workflow_dispatch)
    # Freeze / manual full-matrix entry point.
    lane="release"
    ;;
  pull_request)
    # Anything bound for main gets the release lane (release-* PRs are
    # the only legitimate main-bound PRs).
    if [ "$BASE_REF" = "main" ]; then
      lane="release"
    fi
    ;;
  push)
    # Post-merge light health on the released line only. Pushes to v2
    # carry no CI signal: the ticket flow lands via PRs, which already
    # ran the routed gate on the same tree.
    if [ "$GIT_REF" != "refs/heads/main" ]; then
      lane="skip"
    fi
    ;;
esac

if [ -z "$lane" ]; then
  echo "ci-classify: unexpected event '$EVENT'" >&2
  exit 1
fi

if [ "$lane" = "fast" ] && [ "$EVENT" = "pull_request" ]; then
  if [ -n "${CI_CLASSIFY_FILES:-}" ]; then
    files="$CI_CLASSIFY_FILES"
  elif [ -n "$PR_BASE_SHA" ] && [ -n "$HEAD_SHA" ]; then
    files="$(git diff --name-only "${PR_BASE_SHA}...${HEAD_SHA}" 2>/dev/null || true)"
  else
    files=""
  fi

  if [ -z "$files" ]; then
    # Diff unavailable → heavier lane rather than silently weakening.
    lane="integration"
  else
    docs_only=1
    integration_trigger=0
    while IFS= read -r f; do
      [ -z "$f" ] && continue
      case "$f" in
        *.md|docs/*|LICENSE*|*.png|*.jpg|*.jpeg|*.gif|*.webp|*.svg|*.avif) ;;
        *) docs_only=0 ;;
      esac
      case "$f" in
        .github/workflows/*|quality-profile.yaml|scripts/*|\
        Cargo.toml|*/Cargo.toml|Cargo.lock|*/Cargo.lock|\
        rust-toolchain.toml|mise.toml|\
        src/commands/test/*|src/browser.rs|src/state/*|src/bridge.rs|src/resources/*)
          integration_trigger=1 ;;
      esac
    done <<< "$files"

    if [ "$docs_only" = 1 ]; then
      lane="docs"
    elif [ "$integration_trigger" = 1 ]; then
      lane="integration"
    fi
  fi
fi

case "$lane" in
  docs|fast|skip) os='["ubuntu-latest"]' ;;
  integration|release) os='["ubuntu-latest","macos-latest","windows-latest"]' ;;
  *) echo "ci-classify: bad lane '$lane'" >&2; exit 1 ;;
esac

printf 'lane=%s\nmatrix={"os":%s}\n' "$lane" "$os"

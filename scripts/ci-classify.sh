#!/usr/bin/env bash
# ci-classify.sh — CI lane classifier for the ADR-0038 lane contract.
#
# Interim repo-local implementation: the common CI router specified by
# aude-skills ADR-0038 / templates/quality does not exist upstream yet
# (rebuildup/aude-skills#349). This script reads quality-profile.yaml
# as the single source for lane names and path classifiers so ci.yml
# stays a thin caller; it is replaced by the common router once
# available (waiver in quality-profile.yaml).
#
# Fail-closed contract: unsupported events, unroutable PR bases,
# missing/unparseable profile sections, and empty diffs either error
# out or route to the heavier `integration` lane — never silently to
# `fast`/`docs`.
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

PROFILE="quality-profile.yaml"
if [ ! -f "$PROFILE" ]; then
  echo "ci-classify: $PROFILE not found" >&2
  exit 1
fi

# --- profile extraction (schema_version 1 layout) ---
# paths.<key> list items and lanes.<name> keys; empty result = contract
# violation → fail closed.

path_items() {
  awk -v key="$1" '
    $0 == "paths:" { inp=1; next }
    inp && /^[A-Za-z_]+:/ { exit }
    inp && $0 == "  " key ":" { sec=1; next }
    inp && sec && $0 ~ "^  [A-Za-z_]+:" { sec=0; next }
    inp && sec && $0 ~ "^    - " {
      sub(/^    - "/, ""); sub(/"[[:space:]]*$/, ""); print; next
    }
  ' "$PROFILE"
}

lane_names() {
  awk '
    $0 == "lanes:" { inp=1; next }
    inp && /^[A-Za-z_]+:/ { exit }
    inp && $0 ~ "^  [A-Za-z_]+:" { k=$1; sub(":", "", k); print k }
  ' "$PROFILE"
}

# Expand one profile glob into bash case pattern(s), one per line.
# `*` in a case pattern already crosses `/`, so `**` collapses to `*`;
# `{a,b}` groups expand to alternatives.
glob_cases() {
  local g="$1"
  g="${g#\*\*/}"
  g="${g//\*\*/\*}"
  if [[ "$g" == *\{*\}* ]]; then
    local pre="${g%%\{*}" rest inner post a
    rest="${g#*\{}"
    inner="${rest%%\}*}"
    post="${rest#*\}}"
    local oldifs="$IFS"
    IFS=','
    # shellcheck disable=SC2086
    for a in $inner; do glob_cases "$pre$a$post"; done
    IFS="$oldifs"
  else
    printf '%s\n' "$g"
  fi
}

match_any() {
  local f="$1" p
  shift
  for p in "$@"; do
    # shellcheck disable=SC2254
    case "$f" in $p) return 0 ;; esac
  done
  return 1
}

# --- load contract from profile ---
DOCS_PATS=()
while IFS= read -r raw; do
  [ -z "$raw" ] && continue
  while IFS= read -r cp; do
    [ -n "$cp" ] && DOCS_PATS+=("$cp")
  done < <(glob_cases "$raw")
done < <(path_items docs_only)

TRIG_PATS=()
while IFS= read -r raw; do
  [ -z "$raw" ] && continue
  while IFS= read -r cp; do
    [ -n "$cp" ] && TRIG_PATS+=("$cp")
  done < <(glob_cases "$raw")
done < <(path_items integration_triggers)

if [ "${#DOCS_PATS[@]}" -eq 0 ] || [ "${#TRIG_PATS[@]}" -eq 0 ]; then
  echo "ci-classify: $PROFILE lacks docs_only/integration_triggers" >&2
  exit 1
fi

LANES="$(lane_names)"
if [ -z "$LANES" ]; then
  echo "ci-classify: $PROFILE declares no lanes" >&2
  exit 1
fi

# --- event routing (first match) ---
EVENT="${EVENT_NAME:-}"
GIT_REF="${GIT_REF:-}"
BASE_REF="${BASE_REF:-}"
PR_BASE_SHA="${PR_BASE_SHA:-}"
HEAD_SHA="${HEAD_SHA:-}"

lane=""
case "$EVENT" in
  workflow_dispatch)
    # Freeze / manual full-matrix entry point.
    lane="release"
    ;;
  pull_request)
    case "$BASE_REF" in
      main)
        # Anything bound for main gets the release lane (release-*
        # PRs are the only legitimate main-bound PRs).
        lane="release"
        ;;
      v2 | release-*)
        lane="fast" # provisional; refined by diff classification below
        ;;
      *)
        echo "ci-classify: unroutable PR base '$BASE_REF'" >&2
        exit 1
        ;;
    esac
    ;;
  push)
    # Post-merge light health on the released line only. Pushes to v2
    # carry no CI signal: the ticket flow lands via PRs, which already
    # ran the routed gate on the same tree.
    case "$GIT_REF" in
      refs/heads/main) lane="fast" ;;
      *) lane="skip" ;;
    esac
    ;;
  *)
    echo "ci-classify: unsupported event '$EVENT'" >&2
    exit 1
    ;;
esac

# Diff classification for ordinary ticket PRs (v2 / release-* bases).
if [ "$lane" = "fast" ] && [ "$EVENT" = "pull_request" ]; then
  if [ -n "${CI_CLASSIFY_FILES:-}" ]; then
    files="$CI_CLASSIFY_FILES"
  elif [ -n "$PR_BASE_SHA" ] && [ -n "$HEAD_SHA" ]; then
    if ! files="$(git diff --name-only "${PR_BASE_SHA}...${HEAD_SHA}" 2>/dev/null)"; then
      files=""
    fi
  else
    files=""
  fi

  if [ -z "$files" ]; then
    # Diff unavailable → heavier lane rather than silently weakening.
    lane="integration"
  else
    all_docs=1
    triggered=0
    while IFS= read -r f; do
      [ -z "$f" ] && continue
      # Contract/trigger paths win over docs-only: a .md under
      # scripts/ or .github/workflows/ is still a contract change.
      if match_any "$f" "${TRIG_PATS[@]}"; then
        triggered=1
      fi
      if ! match_any "$f" "${DOCS_PATS[@]}"; then
        all_docs=0
      fi
    done <<< "$files"

    if [ "$triggered" = 1 ]; then
      lane="integration"
    elif [ "$all_docs" = 1 ]; then
      lane="docs"
    fi
  fi
fi

# --- lane validation + runner scope ---
case "$lane" in
  skip) ;; # internal: check job is skipped
  *)
    if ! grep -qx "$lane" <<< "$LANES"; then
      echo "ci-classify: lane '$lane' not declared in $PROFILE" >&2
      exit 1
    fi
    ;;
esac

case "$lane" in
  docs|fast|skip) os='["ubuntu-latest"]' ;;
  integration|release) os='["ubuntu-latest","macos-latest","windows-latest"]' ;;
  *) echo "ci-classify: no runner scope for lane '$lane'" >&2; exit 1 ;;
esac

printf 'lane=%s\nmatrix={"os":%s}\n' "$lane" "$os"

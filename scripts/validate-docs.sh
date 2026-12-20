#!/usr/bin/env bash
# validate-docs.sh — docs lane gate: required canonical docs exist and
# relative Markdown links resolve. No toolchain required.
set -euo pipefail
cd "$(dirname "$0")/.."

fail=0
for f in AGENTS.md README.md docs/v2-design.md; do
  if [ ! -f "$f" ]; then
    echo "validate-docs: missing required doc: $f"
    fail=1
  fi
done
[ "$fail" = 0 ] || exit 1

broken=0
while IFS= read -r md; do
  [ -f "$md" ] || continue
  while IFS= read -r link; do
    case "$link" in
      http://*|https://*|mailto:*|//*|\#*) continue ;;
    esac
    target="${link%%#*}"
    target="${target%%\?*}"
    target="${target%% *}"
    [ -z "$target" ] && continue
    if [ ! -e "$(dirname "$md")/$target" ]; then
      echo "validate-docs: broken link in $md -> $link"
      broken=1
    fi
  done < <(
    grep -oE '\]\([^)]+\)' "$md" |
      sed -E 's/^\]\(//; s/\)$//' || true
  )
done < <(
  printf '%s\n' AGENTS.md README.md docs/*.md 2>/dev/null
)

exit "$broken"

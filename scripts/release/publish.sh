#!/usr/bin/env bash
# crates.io publication helper for the ac workspace (ADR-0011).
#
# Subcommands:
#   order    Print the publish order (dependency leaf -> root) derived
#            from `cargo metadata`. Fails if the graph has a cycle.
#   plan     Print workspace crates whose current version is not yet on
#            crates.io, in publish order.
#   publish  Publish every unpublished crate in order. Idempotent: crates
#            already at the target version on crates.io are skipped, so
#            re-running after a partial failure resumes with the rest.
#            Requires CARGO_REGISTRY_TOKEN (API token) or a configured
#            trusted publisher (OIDC) in the environment.
#   check    PR-gate mode: run `cargo publish --dry-run` per crate.
#            Before the first release, crates whose internal ac-* deps are
#            not yet on crates.io cannot resolve them; for those, fall
#            back to `cargo package --list` packaging validation.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

# Internal (path) dependency names per package, one "name|dep1,dep2" per line.
internal_deps() {
  # `publish = false` crates (e.g. ac-eval) are workspace members but
  # must never enter the publish order; cargo metadata reports them
  # with an empty `publish` list.
  cargo metadata --format-version 1 --no-deps | jq -r '
    [.packages[] | select(.publish != []) | .name] as $members
    | .packages[] | select(.publish != [])
    | .name as $n
    | [(.dependencies // [])[]
       | select(.source == null)
       | .name
       | select(. as $d | $members | index($d))] as $deps
    | "\($n)|\($deps | join(","))"'
}

pkg_version() { # name -> version
  cargo metadata --format-version 1 --no-deps \
    | jq -r --arg n "$1" '.packages[] | select(.name == $n) | .version'
}

# Returns 0 when name/version is on crates.io, 1 when crates.io
# definitively reports it missing (HTTP 404). Any other outcome —
# 403/429 rate limits, 5xx, transport failures — aborts the script
# instead of guessing "unpublished": a false negative would make
# `publish`/`plan` act on a crate that is actually already out.
is_published() { # name version -> success if already on crates.io
  # crates.io rejects the default `curl/x.y` User-Agent with 403;
  # send an identifying UA instead (#190).
  local code attempt
  for attempt in 1 2 3; do
    code="$(curl -sS -o /dev/null -w '%{http_code}' --max-time 30 \
      -A "ac-release-publish (+https://github.com/rebuildup/ac)" \
      "https://crates.io/api/v1/crates/$1/$2" 2>/dev/null || true)"
    case "$code" in
      200) return 0 ;;
      404) return 1 ;;
    esac
    sleep 2
  done
  echo "publish.sh: cannot determine publish state of $1 $2 (http=${code:-none})" >&2
  echo "publish.sh: refusing to treat transport/HTTP errors as unpublished" >&2
  exit 2
}

topo_sort() {
  local dep_lines name dep_csv
  local -a remaining=() order=()
  local emitted=""
  dep_lines="$(internal_deps)"

  while IFS='|' read -r name _; do remaining+=("$name"); done <<<"$dep_lines"

  while ((${#remaining[@]})); do
    local -a next=()
    local progressed=0 c d ready
    for c in "${remaining[@]}"; do
      dep_csv="$(awk -F'|' -v n="$c" '$1==n {print $2}' <<<"$dep_lines")"
      ready=1
      if [[ -n "$dep_csv" ]]; then
        local IFS=','
        for d in $dep_csv; do
          grep -qxF "$d" <<<"$emitted" || { ready=0; break; }
        done
        unset IFS
      fi
      if ((ready)); then
        order+=("$c")
        emitted="${emitted}${c}"$'\n'
        progressed=1
      else
        next+=("$c")
      fi
    done
    ((progressed)) || { echo "dependency cycle detected" >&2; return 1; }
    if ((${#next[@]})); then remaining=("${next[@]}"); else remaining=(); fi
  done
  printf '%s\n' "${order[@]}"
}

publish_order() { topo_sort; }

cmd_order() { publish_order; }

# Evaluate the publish order once up front: `$(publish_order)` runs
# under `set -e`, so a topo_sort failure (e.g. dependency cycle)
# aborts the command with a non-zero status. Feeding the order via
# process substitution (`done < <(publish_order)`) would silently
# swallow that failure and loop over empty input instead.
cmd_plan() {
  local crate ver order
  order="$(publish_order)"
  while read -r crate; do
    ver="$(pkg_version "$crate")"
    is_published "$crate" "$ver" || echo "$crate"
  done <<<"$order"
}

cmd_publish() {
  local crate ver order
  order="$(publish_order)"
  while read -r crate; do
    ver="$(pkg_version "$crate")"
    if is_published "$crate" "$ver"; then
      echo "skip $crate $ver (already published)"
      continue
    fi
    echo "publish $crate $ver"
    cargo publish -p "$crate" --locked
  done <<<"$order"
}

cmd_check() {
  local crate out rc order
  order="$(publish_order)"
  while read -r crate; do
    if out="$(cargo publish --dry-run -p "$crate" --no-verify --allow-dirty 2>&1)"; then
      echo "ok(dry-run) $crate"
      continue
    else
      # `if` without else yields status 0 on a failed condition, so
      # the dry-run exit code must be captured inside `else`.
      rc=$?
    fi
    # Internal ac-* deps that are not yet on crates.io at the required
    # version make registry resolution fail in two shapes: "no matching
    # package named `ac-...`" (name absent) and "failed to select a
    # version for the requirement `ac-...`" (name present at an older
    # version, e.g. the 0.2.0 -> 0.3.0 bump). Both mean the crate cannot
    # dry-run resolve deps pre-release; validate packaging instead.
    if grep -qE 'no matching package named `ac-|failed to select a version for the requirement `ac-' <<<"$out"; then
      # Internal ac-* deps are not on crates.io yet (pre-first-release).
      # Validate packaging contents instead of registry resolution.
      if cargo package --list -p "$crate" --allow-dirty >/dev/null 2>&1; then
        echo "ok(package-list, deps unpublished) $crate"
      else
        echo "FAIL $crate" >&2
        echo "$out" >&2
        exit "$rc"
      fi
    else
      echo "FAIL $crate" >&2
      echo "$out" >&2
      exit "$rc"
    fi
  done <<<"$order"
}

case "${1:-}" in
  order)   cmd_order ;;
  plan)    cmd_plan ;;
  publish) cmd_publish ;;
  check)   cmd_check ;;
  *) echo "usage: $0 {order|plan|publish|check}" >&2; exit 2 ;;
esac

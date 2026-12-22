#!/usr/bin/env bash
# Shared publish step for .github/workflows/crates-publish.yml.
#
# Usage: crates-publish.sh <package-name> <stable-tag>
#
# Environment:
#   CARGO_REGISTRY_TOKEN  required; the chosen auth path's credential.
#                         Missing credential fails closed.
#
# Behavior:
#   1. Resolves the package version from Cargo.toml (the verify job
#      already proved tag == "v" + version).
#   2. Queries the crates.io API for <pkg>/<version>:
#        - 404: the version is unpublished -> `cargo publish --locked`.
#        - 200: the version exists -> download the published .crate,
#          build a fresh local package, and compare extracted contents.
#          Identical -> skip (idempotent re-run). Different -> fail
#          closed; crates.io versions are immutable, so a mismatch
#          means the registry object is not what this source produces.
#        - anything else (network/API error) -> fail closed.
#   3. `cargo publish` itself rejects duplicate versions, so a
#      successful publish can never be doubled.
set -euo pipefail

pkg="$1"
tag="$2"

if [ -z "${CARGO_REGISTRY_TOKEN:-}" ]; then
  echo "CARGO_REGISTRY_TOKEN is not set; refusing to publish without credentials" >&2
  exit 1
fi

ver="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)"
if [ -z "$ver" ]; then
  echo "could not read package version from Cargo.toml" >&2
  exit 1
fi
if [ "v${ver}" != "$tag" ]; then
  echo "tag $tag does not match package version $ver" >&2
  exit 1
fi
echo "publishing ${pkg} ${ver} (tag ${tag})"

# crates.io rejects requests without a descriptive User-Agent.
ua="ac-crates-publish (https://github.com/rebuildup/ac; release automation)"

api="https://crates.io/api/v1/crates/${pkg}/${ver}"
body="$(mktemp)"
code="$(curl -sS -A "$ua" -o "$body" -w '%{http_code}' "$api")"
case "$code" in
  404)
    echo "${pkg} ${ver} is not on crates.io yet; publishing"
    ;;
  200)
    echo "${pkg} ${ver} already exists on crates.io; comparing contents"
    published="$(mktemp -d)"
    local_pkg="$(mktemp -d)"
    curl -sSL -A "$ua" "https://crates.io/api/v1/crates/${pkg}/${ver}/download" -o "$published/pkg.crate"
    cargo package --locked --quiet
    crate_file="target/package/${pkg}-${ver}.crate"
    if [ ! -f "$crate_file" ]; then
      echo "cargo package did not produce ${crate_file}" >&2
      exit 1
    fi
    mkdir -p "$published/x" "$local_pkg/x"
    tar -xzf "$published/pkg.crate" -C "$published/x"
    tar -xzf "$crate_file" -C "$local_pkg/x"
    if diff -r "$published/x" "$local_pkg/x" >/dev/null; then
      echo "published ${pkg} ${ver} is byte-identical in content to this source; skipping publish"
      exit 0
    fi
    echo "${pkg} ${ver} exists on crates.io but its contents differ from this source" >&2
    echo "crates.io versions are immutable; refusing to proceed" >&2
    exit 1
    ;;
  *)
    echo "crates.io API returned HTTP ${code} for ${api}" >&2
    cat "$body" >&2
    exit 1
    ;;
esac
rm -f "$body"

cargo publish --locked

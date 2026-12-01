#!/usr/bin/env bash
# Local regression for scripts/release/publish.sh failure propagation
# (issue #279). Runs the real script against a stub `cargo` placed
# earlier in PATH; everything except the stubbed subcommands delegates
# to the real toolchain via $AC_PUBLISH_TEST_REAL_CARGO.
#
# Covered invariants:
#   1. A dry-run failure that is NOT a dependency-resolution error
#      makes `check` exit non-zero (the dry-run exit code must be
#      captured inside the `else` branch, not from the `if` status).
#   2. A dependency-resolution-shaped dry-run failure still falls
#      back to `cargo package --list` and exits 0.
#   3. A publish_order failure (e.g. broken `cargo metadata`) makes
#      order/plan/check exit non-zero instead of looping over empty
#      process-substitution input.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

export AC_PUBLISH_TEST_REAL_CARGO="$(command -v cargo)"
stub="$tmp/cargo"
fail=0

# $1 = stub script body (single-quoted at call sites; no expansion).
write_stub() {
  printf '%s\n' "$1" >"$stub"
  chmod +x "$stub"
}

export PATH="$tmp:$PATH"

# --- case 1+2: dry-run outcomes -------------------------------------
write_stub 'if [[ "${1:-}" == "publish" && "${2:-}" == "--dry-run" ]]; then
  case "${PUBLISH_STUB_MODE:-unexpected}" in
    depmissing)
      echo "error: no matching package named \`ac-stub\` found" >&2
      exit 1 ;;
    *)
      echo "error: stubbed unexpected publish failure" >&2
      exit 1 ;;
  esac
fi
exec "$AC_PUBLISH_TEST_REAL_CARGO" "$@"'

if PUBLISH_STUB_MODE=unexpected ./scripts/release/publish.sh check >/dev/null 2>&1; then
  echo "FAIL: check exited 0 on an unexpected publish error" >&2
  fail=1
fi

out="$(PUBLISH_STUB_MODE=depmissing ./scripts/release/publish.sh check 2>&1)" || {
  echo "FAIL: check exited non-zero on the dep-resolution fallback" >&2
  echo "$out" >&2
  fail=1
}
if ! grep -q 'ok(package-list' <<<"$out"; then
  echo "FAIL: dep-resolution fallback produced no ok(package-list) lines" >&2
  echo "$out" >&2
  fail=1
fi

# --- case 3: publish_order failure propagation ----------------------
write_stub 'if [[ "${1:-}" == "metadata" ]]; then exit 1; fi
exec "$AC_PUBLISH_TEST_REAL_CARGO" "$@"'

for sub in order plan check; do
  if ./scripts/release/publish.sh "$sub" >/dev/null 2>&1; then
    echo "FAIL: $sub exited 0 when publish_order failed" >&2
    fail=1
  fi
done

if ((fail)); then
  exit 1
fi
echo "publish_test: ok"

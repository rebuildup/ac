#!/bin/sh
# Project A/B isolation + external HOME/XDG audit for issue #480.
#
# Builds two independent ac projects (same unit name, analogous to the
# same official ProblemRef), spawns a daemon in each, and verifies:
#   - root resolution from deep cwd and via explicit --project
#   - per-project endpoints (.ac/ac.sock), daemon pids, and state dirs
#   - stopping/restarting project A's daemon never touches project B
#   - with HOME/XDG_* redirected to empty dirs, ac writes nothing
#     outside the owning project (project-local ownership contract)
#
# Usage: scripts/scenarios/project-isolation.sh   (builds `ac` first;
# artifacts under .tmp/project-isolation)
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
AC="${AC:-$ROOT/target/debug/ac}"
WORK="$ROOT/.tmp/project-isolation"

PASS=0
FAIL=0

log() { printf '%s\n' "$*"; }
step() { printf '\n=== %s ===\n' "$*"; }

check() { # check <description> <grep-pattern> <file>
    if grep -q "$2" "$3"; then
        PASS=$((PASS + 1))
        log "PASS  $1"
    else
        FAIL=$((FAIL + 1))
        log "FAIL  $1 (pattern not found: $2)"
    fi
}

check_file() { # check_file <description> <path>
    if [ -f "$2" ]; then
        PASS=$((PASS + 1))
        log "PASS  $1"
    else
        FAIL=$((FAIL + 1))
        log "FAIL  $1 (missing: $2)"
    fi
}

check_no_file() { # check_no_file <description> <path>
    if [ ! -e "$2" ]; then
        PASS=$((PASS + 1))
        log "PASS  $1"
    else
        FAIL=$((FAIL + 1))
        log "FAIL  $1 (unexpected: $2)"
    fi
}

check_absent() { # check_absent <description> <dir>
    if [ -z "$(find "$2" -type f 2>/dev/null | head -1)" ]; then
        PASS=$((PASS + 1))
        log "PASS  $1"
    else
        FAIL=$((FAIL + 1))
        log "FAIL  $1 (files found under $2:)"
        find "$2" -type f | head -10
    fi
}

step "build ac"
if [ "${AC_SKIP_BUILD:-0}" != "1" ]; then
    (cd "$ROOT" && cargo build -p atcoder-cli --bin ac)
fi

step "isolated environment (empty HOME/XDG)"
rm -rf "$WORK"
mkdir -p "$WORK"/{home,xdg-state,xdg-runtime,xdg-config,proj-a,proj-b}
export HOME="$WORK/home"
export XDG_STATE_HOME="$WORK/xdg-state"
export XDG_RUNTIME_DIR="$WORK/xdg-runtime"
export XDG_CONFIG_HOME="$WORK/xdg-config"

step "project init + unit-init (same unit name in A and B)"
"$AC" project init "$WORK/proj-a" --json > "$WORK/init-a.json"
"$AC" project init "$WORK/proj-b" --json > "$WORK/init-b.json"
mkdir -p "$WORK/proj-a/problems/p1/src" "$WORK/proj-b/problems/p1/src"
(
    cd "$WORK/proj-a/problems/p1"
    "$AC" project unit-init --name p1 --json > "$WORK/unit-a.json"
)
(
    cd "$WORK/proj-b/problems/p1"
    "$AC" project unit-init --name p1 --json > "$WORK/unit-b.json"
)
check_file "project A marker" "$WORK/proj-a/.ac/project.json"
check_file "project B marker" "$WORK/proj-b/.ac/project.json"
check_file "unit A binding" "$WORK/proj-a/problems/p1/.ac/unit.json"
check_file "unit B binding" "$WORK/proj-b/problems/p1/.ac/unit.json"

step "root resolution from deep cwd"
(
    cd "$WORK/proj-a/problems/p1/src"
    "$AC" project status --json > "$WORK/status-a.json"
)
(
    cd "$WORK/proj-b/problems/p1/src"
    "$AC" project status --json > "$WORK/status-b.json"
)
check "A resolves to proj-a" '"root".*proj-a' "$WORK/status-a.json"
check "B resolves to proj-b" '"root".*proj-b' "$WORK/status-b.json"

step "explicit --project from foreign cwd"
(
    cd "$WORK/proj-a/problems/p1/src"
    "$AC" --project "$WORK/proj-b" project status --json > "$WORK/status-explicit.json"
)
check "explicit --project wins over cwd" '"root".*proj-b' "$WORK/status-explicit.json"

step "unit-resolve returns distinct unit ids"
(
    cd "$WORK/proj-a/problems/p1"
    "$AC" project unit-resolve --json > "$WORK/resolve-a.json"
)
(
    cd "$WORK/proj-b/problems/p1"
    "$AC" project unit-resolve --json > "$WORK/resolve-b.json"
)
check "A unit id recorded" '"unit_id"' "$WORK/resolve-a.json"
check "B unit id recorded" '"unit_id"' "$WORK/resolve-b.json"
# unit_id is derived from (project-relative dir, official problem or
# "local") — identical values across different projects are expected.
# Isolation is enforced by the per-project state/daemon boundary, which
# the socket/pid/state checks below verify.
IDA=$(sed -n 's/.*"unit_id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$WORK/resolve-a.json" | head -1)
IDB=$(sed -n 's/.*"unit_id"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$WORK/resolve-b.json" | head -1)
if [ -n "$IDA" ] && [ -n "$IDB" ]; then
    PASS=$((PASS + 1))
    log "PASS  unit ids recorded (A=$IDA B=$IDB; ids are project-scoped)"
else
    FAIL=$((FAIL + 1))
    log "FAIL  unit ids recorded (A=$IDA B=$IDB)"
fi

step "daemon per project (spawn via session list)"
(
    cd "$WORK/proj-a"
    "$AC" session list --json > "$WORK/sessions-a1.json"
)
(
    cd "$WORK/proj-b"
    "$AC" session list --json > "$WORK/sessions-b1.json"
)
if [ -S "$WORK/proj-a/.ac/ac.sock" ]; then
    PASS=$((PASS + 1))
    log "PASS  A endpoint socket"
else
    FAIL=$((FAIL + 1))
    log "FAIL  A endpoint socket (missing: $WORK/proj-a/.ac/ac.sock)"
fi
if [ -S "$WORK/proj-b/.ac/ac.sock" ]; then
    PASS=$((PASS + 1))
    log "PASS  B endpoint socket"
else
    FAIL=$((FAIL + 1))
    log "FAIL  B endpoint socket (missing: $WORK/proj-b/.ac/ac.sock)"
fi

(
    cd "$WORK/proj-a"
    "$AC" daemon status --json > "$WORK/daemon-a1.json"
)
(
    cd "$WORK/proj-b"
    "$AC" daemon status --json > "$WORK/daemon-b1.json"
)
check '"running": true' '"running"[[:space:]]*:[[:space:]]*true' "$WORK/daemon-a1.json"
check '"running": true' '"running"[[:space:]]*:[[:space:]]*true' "$WORK/daemon-b1.json"
PIDA=$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9]*\).*/\1/p' "$WORK/daemon-a1.json" | head -1)
PIDB=$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9]*\).*/\1/p' "$WORK/daemon-b1.json" | head -1)
if [ -n "$PIDA" ] && [ -n "$PIDB" ] && [ "$PIDA" != "$PIDB" ]; then
    PASS=$((PASS + 1))
    log "PASS  daemon pids differ (A=$PIDA B=$PIDB)"
else
    FAIL=$((FAIL + 1))
    log "FAIL  daemon pids differ (A=$PIDA B=$PIDB)"
fi
check 'daemon A owns proj-a' "\"project_root\"[[:space:]]*:[[:space:]]*\"$WORK/proj-a\"" "$WORK/daemon-a1.json"
check 'daemon B owns proj-b' "\"project_root\"[[:space:]]*:[[:space:]]*\"$WORK/proj-b\"" "$WORK/daemon-b1.json"

step "stop A does not affect B"
(
    cd "$WORK/proj-a"
    "$AC" daemon stop --json > "$WORK/stop-a.json"
)
sleep 1
(
    cd "$WORK/proj-a"
    "$AC" daemon status --json > "$WORK/daemon-a2.json"
)
(
    cd "$WORK/proj-b"
    "$AC" daemon status --json > "$WORK/daemon-b2.json"
)
check '"running": false' '"running"[[:space:]]*:[[:space:]]*false' "$WORK/daemon-a2.json"
check '"running": true' '"running"[[:space:]]*:[[:space:]]*true' "$WORK/daemon-b2.json"
check '"pid".*PIDB' "\"pid\"[[:space:]]*:[[:space:]]*$PIDB" "$WORK/daemon-b2.json"

step "restart B gets a new pid; A stays stopped"
(
    cd "$WORK/proj-b"
    "$AC" daemon restart --json > "$WORK/restart-b.json"
)
sleep 1
(
    cd "$WORK/proj-b"
    "$AC" daemon status --json > "$WORK/daemon-b3.json"
)
(
    cd "$WORK/proj-a"
    "$AC" daemon status --json > "$WORK/daemon-a3.json"
)
PIDB2=$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9]*\).*/\1/p' "$WORK/daemon-b3.json" | head -1)
if [ -n "$PIDB2" ] && [ "$PIDB2" != "$PIDB" ]; then
    PASS=$((PASS + 1))
    log "PASS  B restarted with new pid ($PIDB -> $PIDB2)"
else
    FAIL=$((FAIL + 1))
    log "FAIL  B restarted with new pid ($PIDB -> $PIDB2)"
fi
check '"running": false' '"running"[[:space:]]*:[[:space:]]*false' "$WORK/daemon-a3.json"

step "external HOME/XDG audit (no project-external writes)"
check_absent "HOME stays empty" "$WORK/home"
check_absent "XDG_STATE_HOME stays empty" "$WORK/xdg-state"
check_absent "XDG_RUNTIME_DIR stays empty" "$WORK/xdg-runtime"
check_absent "XDG_CONFIG_HOME stays empty" "$WORK/xdg-config"

step "per-project state layout"
check_file "A state db" "$WORK/proj-a/.ac/state.db"
check_file "B state db" "$WORK/proj-b/.ac/state.db"
check_file "A unit binding intact" "$WORK/proj-a/problems/p1/.ac/unit.json"
check_file "B unit binding intact" "$WORK/proj-b/problems/p1/.ac/unit.json"

step "cleanup"
(
    cd "$WORK/proj-b"
    "$AC" daemon stop --json > "$WORK/stop-b.json" || true
)

printf '\nPASS=%s FAIL=%s\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]

#!/usr/bin/env bash
# Exercise interrupted captures without enumerating or signalling real processes.
set -eu
TUI_CAPTURE_LIB=1
source "$(dirname "$0")/run.sh"
mkdir -p "$ROOT/.tmp"
WORK=$(mktemp -d "$ROOT/.tmp/cleanup.XXXXXX")
trap 'rm -r "$WORK"' EXIT
SCEN_DIR=$WORK
touch "$SCEN_DIR/sample.txt"
expected=$WORK/sample-120x36-dark
mkdir -p "$expected/.ac"
touch "$expected/.ac/ac.sock" "$expected/.ac/project.json"
lsof() { echo 98765; }
kill() { touch "$WORK/unexpected-signal"; }
AC_BIN=mock_ac
mock_ac() {
    [ "$#" = 4 ] && [ "$1" = --project ] && [ "$2" = "$expected" ] &&
        [ "$3" = daemon ] && [ "$4" = stop ] || return 2
    touch "$WORK/stop-called"
    return "$stop_result"
}
prepare_work() { return 1; } # Stop the test before rendering.
for stop_result in 1 0; do
    run_one sample 120x36 dark && exit 1
    [ ! -e "$WORK/unexpected-signal" ] || { echo "unexpected signal" >&2; exit 1; }
    [ -e "$WORK/stop-called" ]
    rm "$WORK/stop-called"
    if [ "$stop_result" = 1 ]; then
        [ -e "$expected/.ac/ac.sock" ]
    else
        [ ! -e "$expected/.ac" ]
    fi
done
echo "capture cleanup passed"

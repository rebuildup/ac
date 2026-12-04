#!/bin/sh
# AC_CLIPBOARD stub for the tty-evidence harness: captures stdin to
# $CLIPBOARD_OUT (AC_CLIPBOARD is word-split, never shell-evaluated,
# so redirection must live in a script).
cat > "${CLIPBOARD_OUT:-/dev/null}"

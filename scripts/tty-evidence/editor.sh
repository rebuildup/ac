#!/bin/sh
# AC_EDITOR stub for the tty-evidence harness (issue #255). Records the
# arguments the TUI tried to open and exits immediately, so the editor
# round-trip can be verified without a real editor. The log path comes
# from TTY_EVIDENCE_WORK (exported by run.sh); falls back to ./out.
log="${TTY_EVIDENCE_WORK:-.}/out/editor.log"
mkdir -p "$(dirname "$log")" 2>/dev/null || true
echo "editor-opened args=[$*] at $(date +%T)" >> "$log"
exit 0

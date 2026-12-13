# #532 round 3.1 — exact test-section sizing

Follow-up to round 3 (PRs #537–#539) on the still-open #532. Round 3.1
(PR #540) removed the sticky IPC notice and stopped piling leftover
rows into the focused section's tail; this round removes the last
mid-stack blank rows by making the Test section's height request match
what `draw_tests` actually emits.

All captures are real PTY frames (`.tmp/ptyshot.py`) against the live
daemon of the real project (`/Users/rebui/ac-work/cp`) on deployed
`1155964` (PR #541).

## What changed

- `test_want` previously estimated `4 + warnings + cases` content rows,
  always counting the conditional verdict-summary / failing-case /
  stale-badge lines. On a clean PASS run those lines are absent, so the
  section was allocated ~2 rows it never drew — visible as a blank gap
  between the Test table and the Submissions bar at 80x24.
- `test_want` now mirrors `draw_tests` line-for-line: summary and
  failure lines counted only when `view_text` produces them, the stale
  badge only for a stale report, the CE path counts the verdict label
  plus the build-error excerpt lines, and the no-report branch counts
  the state note plus pending load notes.

## Captures

- `round31-unit-pass-80x24`: `local-check` PASS — Target, Analysis,
  Test and Submissions render contiguously; the only remaining
  whitespace is the intentional bottom margin below the last section.
- `round31-unit-pass-50x18`: same unit in the degraded band — every
  section keeps its bar, summary and first content rows with no holes.
- `round31-unit-wa-80x24`: `abc487/c` WA — verdict summary, `fails …`
  line, flattened spec constraints and `submit auto off · req
  comparable` all visible; sections again contiguous to the footer.

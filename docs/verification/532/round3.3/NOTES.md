# #532 round 3.3 — settled-run notice dedup (`310c509`, PR #551)

Real-PTY frame on deployed `310c509` (`/Users/rebui/ac-work/cp`,
daemon pid 34546), 80x24, `abc426-a/a` — analysis blocked (Charon
not installed).

Before this change every visit to a unit with an already-settled
analysis run set the status-line notice `analysis blocked`, which the
Analysis digest already renders — a permanent footer duplication on
the common blocked path. The notice is now only set when the run was
tracked to completion in the current session.

`round33-unit-wa-80x24`: Submissions (`submit auto off · req
comparable` / `no submissions yet`) now runs directly to the footer;
the duplicate `analysis blocked` line is gone. Compare with
`../round3.2/round32-unit-wa-80x24` (same unit, pre-fix).

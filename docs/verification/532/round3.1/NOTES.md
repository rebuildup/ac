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

## Round 3.1b — submit want + CE/running re-verification (`fa59290`)

`submit_want` was aligned with `draw_submissions` the same way (PR
#543): gate presence, empty state + pending load note, or table
header + rows + selected detail + `submit.status` lines. On the
deployed binary this surfaced `no submissions yet` for a session unit
with zero submissions — previously clipped by the want=1 allocation.

- `round31b-unit-pass-80x24`: `local-check` PASS after restore —
  contiguous sections, `submit n/a` single line.
- `round31b-unit-ce-80x24`: compile error (`main` defined twice) —
  `build FAILED` meta, `CE — build failed · cases not run`, rustc
  excerpt flowing to the Submissions bar with no gaps.
- `round31b-unit-running-80x24`: external `.cargo-lock` hold on
  `local-check/target` — `auto-test running · waiting for cargo lock ·
  26s` in the Test section (#529 stage display preserved).

## Round 3.1c — analysis sub-view wants (`5bc6975`)

The non-digest Analysis sub-views (Spec/Max/Io) shared a flat
`DOC_VIEW_WANT = 60`, so sparse tools hoarded rows they could never
draw — `Analysis · cost` left ~20 blank rows before the Test bar at
80x24. `analysis_sub_want` now sizes each sub-view from its cached
payload (`spec_lines` / `bound_lines` / `io_lines` counts, plus
header and pending-note rows); only the dense Source report view keeps
the tall budget.

- `round31c-analysis-cost-80x24`: `abc487/c` on `Analysis · cost` —
  the section now ends after its six content rows; freed rows flow to
  Target (`dir`/`url` detail lines) and Test (both WA case rows).
- `round31c-unit-digest-80x24`: same unit back on the digest —
  unchanged contiguous layout.

## Round 3.1d — source view want (`288146b`)

`Analysis · source` kept `DOC_VIEW_WANT` even without a report, so a
blocked/failed run (the common Charon-missing case) could hoard ~50
rows for ~10 lines of state/status. `source_view_want` now returns
`source_idle_lines` for idle units, exact `source_state_lines` +
`source_status_lines` counts without a report, and header +
`DOC_VIEW_WANT` only when a finished report exists. The Target
loading state also wants its empty-state rows instead of zero.

- `round31d-analysis-source-80x24`: `abc487/c` on `Analysis · source`
  with blocked analysis — state/status lines then the Test bar
  directly; secondary hint/retry tail lines yield to the row budget
  (the `error:` line stays visible).
- `round31d-analysis-spec-80x24`: `abc487/c` on `Analysis · spec` —
  spec header + provenance then the Test bar, no gaps.

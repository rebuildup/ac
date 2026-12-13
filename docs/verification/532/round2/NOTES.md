# #532 round 2 — remaining visibility/space fixes

Second iteration on the reopened #532. Round 1 (PR #533) fixed section
ordering and removed the statement mainline; this round fixes what the
real screen still got wrong: cryptic constraint text, blank holes in the
degraded bands, mid-word truncation, and duplicated submit lines.

All captures are real PTY frames (`.tmp/ptyshot.py`, pyte screen dump +
PNG) against the live daemon of the real project
(`/Users/rebui/ac-work/cp`), driven by the worktree debug build of this
branch. Unit routes are sessionless work units (`ac / abc487 / C` etc.);
the session route `ac / abc487 / A` exercises the submit gate + table.

## What changed

- `view_text.rs`: spec `constraints` are flattened — `and` nodes recurse
  and `compare` leaves merge into per-variable bound rows, so the real
  spec `1 <= A <= 100` renders as `1. 1 <= A <= 100` instead of
  `and (2 items)`. `global_predicate` rows lead with the predicate name
  (`all_inputs_integer args=0`) and drop the meaningless `on -` target.
- `algorithm.rs`: section heights are need-based (`section_want` +
  `need_heights`) in both the standard band and the degraded
  Slim/Micro compact path — every section gets its bar plus a
  need-proportional share; the focused section only gets the remainder.
  This removes the blank hole where unfocused sections collapsed while
  the focused one absorbed all leftover rows.
- `algorithm.rs`: `draw_styled_lines` truncates with `…` instead of
  silently clipping mid-word (`os er` -> `os…`).
- `algorithm.rs`: sessionless units print a single
  `submit n/a — work unit has no submission target` line (the old
  `no submissions yet` duplicate is gone); the Submit floor is 3 rows so
  session routes keep gate + table header + latest row.
- `algorithm.rs`: `unit_identity` qualifies the bare unit dir with the
  workspace root basename — `abc487/c · src/c.rs` instead of `c ·
  src/c.rs` or the `unit-403d…` hash. Used by both the standard Target
  section and the degraded target row.
- `algorithm.rs`: the Target pipeline line shortens live stage words
  (`waiting for cargo lock` -> `cargo lock`) so the submit gate survives
  truncation at 80 cols; every segment remains fully visible in its own
  section.
- Case table drops the `kind` column below 72 cols so 50-col terminals
  keep name/result/metrics readable.

## Frames

| File | Size | State | Shows |
| --- | --- | --- | --- |
| round2-unit-c-80x24 | 80x24 | stale spec, failed analysis | qualified identity, flattened bounds, single submit n/a |
| round2-unit-c-running-80x24 | 80x24 | auto-test running (cargo lock held ~40s) | `test running · cargo lock` in pipeline + `auto-test running · waiting for cargo lock · Ns` in Test |
| round2-session-a-80x24 | 80x24 | session route, reconciling submission | submit gate + submissions table header + latest row |
| round2-unit-g-60x20 | 60x20 | spec ready, unparsed items | readable constraints incl. `unknown:` fallback rows |
| round2-unit-g-50x18 | 50x18 | degraded compact band | all four section bars + summaries + first constraint rows, no blank holes |

Note: `abc487-mig/g` on unit G is real project state — the `abc487-mig`
directory is a leftover pre-#522-layout copy that the workspace adopted
as its own work units, and contest task G resolves to that binding. The
TUI now shows the true location instead of a bare `g`.

## Known remaining truncation

At 80 cols the Target pipeline line still ellipsizes the tail
(`… req c…`) while a run is in flight — every segment is duplicated in
its own section (Analysis digest line, Test state line, Submit gate
line), so no information is unreachable; scroll/detail lines carry the
absolute paths.

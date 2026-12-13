# #532 Algorithm observation surface — verification

Before/after real-PTY captures of `ac tui` on the work-unit route
`ac / abc487 / B` (`/Users/rebui/ac-work/cp`), deployed binary
`bca7043` (before) vs this branch's release build (after). Navigation:
home → 8×↓ → Enter. `*-testfocus` is the same route with focus moved
Target → Test (`3`).

Sizes: 50×18, 60×20, 80×24 primary; 120×36 wide and 30×8 floor
non-regression.

## Measurement table (80×24 unit-b route)

| Metric | Before | After |
| --- | --- | --- |
| Target section rows | 13 (bar + unit/problem/dir/source/url + `== status ==` + 3 status lines + key hints) | 5 (bar + `b · src/b.rs` + one pipeline line + scrollable dir/url) |
| Analysis chrome | tab strip `[0] Source [1] Spec [2] Max [3] IO` + duplicated `spec ready`/`analysis failed` status lines | section-bar label `Analysis · digest`; single `spec ready · analysis failed` line |
| Test header | `problem` + `profile` + `build` + `warning` + stale badge (5 rows before any verdict) | verdict-first: stale badge → `ac-local/default · lim 2000ms / 1.0GiB · build ok 104ms` → warning; case table owns remaining rows |
| Submissions chrome | `submit gate policy test_only · required comparable · arm off` **and** a second `Submissions` heading + `→ u Submit r Refresh` hints | one `submit n/a — work unit has no submission target` line (unit route) or `submit auto off · req comparable`; compact `no submissions yet` |
| Duplicate facts | `analysis failed · spec ready` in Target status block AND Analysis section; submit gate in Target status block AND Submissions section; absolute dir/source/url in Target AND `e`/detail | each fact rendered once; absolute paths demoted to scroll detail |
| Rows lost on focus move | section heights depended on focus (focused section grew) | 0 — `section_heights` is weight-driven only; Target→Test diff shows only `▸` and footer changes |
| Ops to reach analysis conclusions | Source tab only (fit verdicts/bounds) | digest (default): spec constraints + fit/bound conclusions together; Enter drills to Source; `[`/`]` cycles digest/source/spec/cost/io |

## State coverage

The fixture state is: stale auto-test report (0 cases + warning),
failed analysis (`cannot read src/b`), spec ready, work-unit route
(no submission target). Other states are covered by unit tests in
`view_text.rs` (`test_summary_line_*`, `test_failure_line_*`,
`test_meta_line_*`, `spec_digest_lines_*`) and `primitives.rs`
(`section_heights_is_focus_independent_and_weighted`):

- pass / exec-only / WA+TLE failure verdicts and width fallbacks
- CE build failure (summary suppressed, error owns the section)
- running/queued stage text (`waiting for build slot`, `building`,
  `running cases i/n` via `test_state_note`/`test_state_short`)
- stale badge, interactive session reservation (#504 preserved)
- never-run (`no test run yet` compact line instead of centered block)

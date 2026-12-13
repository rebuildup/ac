# #532 round 3 — pipeline dedup + unit target-resolution fix

Third iteration on the reopened #532, plus a correctness fix found while
capturing evidence. Round 2 (PR #534) fixed constraint readability,
need-based section heights, and submit-line dedup; this round removes
the last duplicated pipeline line and fixes a #522 regression that made
sessionless units report `no cases found`.

All captures are real PTY frames (`.tmp/ptyshot.py`, pyte screen dump +
PNG) against the live daemon of the real project
(`/Users/rebui/ac-work/cp`). Unit routes are sessionless/shared work
units reached from the Home work-unit list; `local-check` is a fully
local unit (`submit n/a`).

## What changed

- PR #537 (`6960ecc`): the Target section no longer repeats the
  pipeline line — identity + source is the single content line; test
  state, analysis state, and submit gate each live only in their own
  section.
- PR #538 (`88dac02`): `UnitProblem` now carries the binding-aware
  `UnitPaths` from `ResolvedUnitTarget::unit_paths()` instead of
  re-detecting the workspace layout from the filesystem. A standalone
  unit whose `Cargo.toml` declares `[package]`+`[workspace]` (the
  `unit-init` template, e.g. `local-check`) was misdetected as a shared
  single-package workspace, so `case_root` became `testcases/<name>`
  and case discovery always returned empty — for both watcher
  auto-test and `ac algorithm test`, and it also skewed
  `algorithm.test.state` freshness/generation matching. Regression
  test: `unit_problem_paths_ignore_standalone_package_manifest`.

## Captures

- `round3-home-80x24`: Home work-unit list on `f804c2c` — the stale
  pre-migration copy `abc487-mig` units are absent from discovery
  (#535), session units `abc487/a`–`g` and `local-check` remain.
- `round3-unit-{a,c,f,g}-80x24`: WA units on `81abbd0` (TUI rendering
  code identical to `f804c2c`; #538 changed daemon internals only) —
  `abc487/x · src/x.rs` identity, flattened spec constraints, Charon
  `analysis blocked`, `submit auto off · req comparable`.
- `round3-unit-pass-80x24` / `round3-unit-pass-50x18`: `local-check`
  PASS on `f804c2c` — `1 cases · 1 pass`, case row
  `sample_1 manual PASS`; 50×18 shows the degraded section-summary
  band with the same verdict data.
- `round3-unit-ce-80x24`: compile-error state on `f804c2c` —
  `build FAILED`, `CE — build failed · cases not run`, rustc error
  excerpt.
- `round3-unit-running-80x24`: live run on `f804c2c` — external
  `.cargo-lock` hold produces `auto-test running · waiting for cargo
  lock · 20s` in the Test section (#529 stage display preserved).

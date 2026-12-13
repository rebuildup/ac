# Issue #532 cell-level mocks — information placement options

Same data as the bca7043 baseline captures: `ac / abc487 / B`, unit `b`,
stale auto-test + failed analysis + spec ready, 80x24 / 60x20 grids
(body = terminal minus 1-row header/footer; algorithm surface loses one
more row to the context line).

## Option A — status quo (baseline, condensed)

```
 ac / abc487 / B                                  Practice · Connected
 abc487_b. b                                                      stale
 ▸ Target                                                           1
 unit       b
 problem    abc487_b · b
 dir        /Users/rebui/ac-work/cp/abc487
 source     /Users/rebui/ac-work/cp/abc487/src/b.rs
 url        https://atcoder.jp/contests/abc487/tasks/abc487_b
 == status ==
   Analysis                                                       2
 [0] Source [1] Spec [2] Max [3] IO
 spec        ready
 analysis  failed
   Test                                                           3
 problem      b (abc487_b)
 profile      ac-local/default (builtin, workspace build) · 2000m…
 auto-test result is stale — inputs changed since this run
   Submissions                                                    4
 submit gate  policy test_only · required comparable · arm off
```

Problems: Target burns 9 rows re-stating identity the header/context
line already carries; absolute paths and the action list are permanent;
Analysis can only ever show ONE of spec-constraints / analysis
conclusions / cost solver / io behind exclusive tabs; Test pushes the
vertict below build/profile chrome; `0 fail`-style concatenated header
strings truncate the measured values.

## Option B — compact context + digest (chosen)

Target collapses to a 2-line context (unit · relative source, then one
pipeline line); absolute dir/url drop below the fold (scroll) and stay
behind `e`/`b`/`c`. Analysis loses the tab strip: a scrollable digest
puts spec ready/failed state, constraints, input shape, symbol types,
fit/bound conclusions and limits in ONE view; the four tools remain
behind `[`/`]` with the active view named in the section bar. Test leads
with verdict counts + failing cases + limits/build meta, then the case
table (Enter still opens the case detail overlay). Submissions shows a
human one-line gate plus the table; the empty state stops repeating the
section heading.

```
 ac / abc487 / B                                  Practice · Connected
 abc487_b. b                                                      stale
 ▸ Target                                                           1
 b · src/b.rs
 analysis failed · spec✓ · test stale · submit auto off
 dir ~/ac-work/cp/abc487
   Analysis · digest                                               2
 spec ready · analysis failed
 == constraints (2) ==
  1. N <= 200000
  2. sum(A) <= 1000000000000
   Test                                                           3
 3 cases · 3 pass · 0 exec · 0 fail · 0 err · max 12ms · 1.1MiB
 stale — inputs changed since this run
 ac-local/default · lim 2000ms / 1.0GiB · build ok 812ms
 sample-1   PASS    3ms 1.0MiB
 sample-2   PASS    4ms 1.1MiB
   Submissions                                                    4
 submit auto off · req comparable
 Time        Problem   Lang  Verdict  State
 01-02 10:00 abc487_b  Rust  AC       matched
```

Row math at 80x24 (avail 21 after the context line), stable weights
(min 2 rows + weight-proportional surplus, NO focus bonus):
Target 4 · Analysis 6 · Test 6 · Submit 5 — identical on every focus
move, so section positions never jump.

```
   Analysis · digest          (scrolled)
 spec ready · analysis failed
 == constraints (2) ==
  1. N <= 200000
  2. sum(A) <= 1000000000000
 == input ==
  record
    scalar N (int)
    repeat count=M …
 == symbols (3) ==
  n (N) int · a (A) int · s (S) string(len=?)
 == limits ==
  time 2000 ms · memory 1.0 GiB
 == conclusion — main scope ==
  time     fit guaranteed · limit 2000 ms (official)
  memory   fit unknown
 Enter detail · [ ] views
```

## Option C — rejected: three sections (drop Target entirely)

Merging Target into the context line saves ~4 more rows but requires
re-keying `AlgSection::ALL`, the `1`–`4` chords, per-section surface
state and every `alg.sec.*` action/availability — a route-model change
with regression surface far beyond an information-design pass. Option B
keeps the four-section contract and still removes the permanent cost.

## Option D — rejected: keep tabs, add an "Overview" tab

A fifth exclusive tab still hides constraints behind a click and keeps
the strip row forever. The digest IS the overview; tools demote to
`[`/`]` detail views.

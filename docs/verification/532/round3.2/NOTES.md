# #532 round 3.2 — color-true PTY evidence

Follow-up to rounds 3/3.1 on the still-open #532. No rendering code
changed in this round; it closes a proof gap: the earlier committed
PNGs were rendered by `.tmp/ptyshot.py` with an ANSI-16 palette, but
the TUI emits truecolor RGB (`theme.rs` `rgb(...)` everywhere), so the
old images flattened every accent/muted/success/warning color to
white-on-gray.

`ptyshot.py` now reads pyte's per-cell `fg`/`bg` (hex RGB for
`38;2;…`/`48;2;…`), fills each cell's background, brightens bold,
swaps reverse video, and draws underscores — the PNGs now preserve
the real Dark-theme colors and emphasis.

All captures are real PTY frames against the live daemon of the real
project (`/Users/rebui/ac-work/cp`) on deployed `3ddfadc` (PR #549),
80x24 and 50x18, using the project-local `.tools/bin/ac` (plain `ac`
on PATH resolves to a stale `~/.local/bin/ac` — noted for future
runs).

## Captures

- `round32-unit-pass-80x24` / `round32-unit-pass-50x18`: `local-check`
  PASS — `local-check · src/main.rs` identity, `Analysis · digest`
  (spec missing / stale), verdict-first Test (`1 cases · 1 pass ·
  max 215ms · 1.8MiB`), `submit n/a — local work unit`. 50x18 keeps
  every section bar + summary + first rows, no holes.
- `round32-unit-wa-80x24`: `abc426-a/a` WA — `3 cases · 3 fail`,
  `fails samples/… WA(dL1)` line, flattened spec constraints,
  `submit auto off · req comparable` + `no submissions yet`.
- `round32-unit-ce-80x24`: temporary duplicate `fn main` in
  `local-check/src/main.rs` (reverted after capture) — `build
  FAILED`, `CE — build failed · cases not run`, rustc E0428 excerpt.
- `round32-unit-running-80x24`: external `flock` on
  `local-check/target/debug/.cargo-lock` while the watcher auto-test
  ran — `auto-test running · waiting for cargo lock · 29s` (#529
  stage display), source probe comment reverted after capture.

Correct workspace and source binding are visible in every frame:
`local-check · src/main.rs` with `dir ~/ac-work/cp/local-check`,
`abc426-a/a · src/a.rs` for the session-attached unit.

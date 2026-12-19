# AGENTS.md — ac v2 agent contract

This repository is the clean-tree v2 rebuild of `ac`. The frozen
v0.5.0 codebase and its verification artifacts are intentionally
absent.

## Canonical sources

- Design SSOT: `docs/v2-design.md` (Issue rebuildup/ac#590).
- Requirements / milestone gates: GitHub Issue #590.

## Invariants

- One crate (`ac`), one binary. No `[workspace]`, no additional
  packages without owner approval.
- Synchronous HTTP only (`ureq`). No async runtime, no resident
  daemon, no UDS/named-pipe IPC.
- One CLI system: `init`, `doctor`, `login`, `logout`, `join`, `get`,
  `test`, `submit`. No compatibility layers or deprecated aliases.
- One workspace layout: root `Cargo.toml` + `src/bin/<slug>.rs` +
  `cases/<slug>/` + `.ac/` (see design doc §5).
- Every `.rs` file under `src/` must stay at or below 500 lines;
  CI enforces this. Split modules instead of growing files.
- Code, identifiers, comments, commit messages: English.
- Commit message format: `<work-prefix>: <very short title>`.

## Gates

- Fast gate: `cargo fmt --all -- --check && cargo clippy
  --all-targets -- -D warnings && cargo test`.
- Milestone completion is the human 5-minute real-machine flow only;
  do not mass-produce automated verification artifacts.

# AGENTS.md — atc v2 agent contract

This repository is the clean-tree v2 rebuild of `atc`. The frozen
v0.5.0 codebase and its verification artifacts are intentionally
absent. `docs/v2-design.md` is the design/operations SSOT; GitHub
Issues carry requirements and decisions. On conflict, the later-dated
decision record wins — file concrete findings as Issues instead of
silently tolerating drift.

## Canonical sources

- Design SSOT: `docs/v2-design.md` (parent Issue rebuildup/atc#590;
  synced to the shipped CLI/TUI contract by #598).
- Requirements / milestone state: GitHub Issues (#590 parent;
  #592/#593/#594 TUI contract, #595 distribution, #596 release
  identity, #597 dogfooding fixes, #598 this sync).
- Released source state: `main` (v3.1.1, `atc`). Ticket work integrates on
  the active `release-x-y-z` candidate branch via number-only
  ticket branches; `main` only moves through the §11 promotion
  contract.

## Invariants

- One crate (crates.io package `atcoder-cli`), one binary (`atc`)
  for the tool itself. No `[workspace]` and no additional packages
  in *atc's* manifest without owner approval. Contest packages
  inside a user's atc workspace
  (`<contest>/Cargo.toml` + `src/<label>.rs` + `cases/<label>/`)
  are generated project content managed per design doc §5, not atc
  crates.
- Synchronous HTTP only (`ureq`). No async runtime, no resident
  daemon, no UDS/named-pipe IPC. The loopback bridge lives only for
  the duration of a command that needs it.
- One CLI system: `init`, `doctor`, `login`, `extension`, `logout`,
  `join`, `get`, `test`, `submit`, plus bare `atc` launching the TUI
  on a TTY. No compatibility layers or deprecated aliases.
- CLI and TUI are equal, bidirectional paths over the same
  `commands::*` cores and `.atc/` state — never fork behavior between
  them (design doc §8).
- One workspace layout: atc root holds `.atc/` runtime state plus
  per-contest packages `<contest>/{Cargo.toml,src/<label>.rs,
  cases/<label>/{problem.json,sample_*}}`; a contest directory may
  also serve as a standalone contest root (design doc §5). The
  replaced v2.0.0 `<label>/{main.rs,cases/,problem.json}` layout
  is detected and refused, never migrated or mixed.
- Every `.rs` file under `src/` must stay at or below 500 lines;
  CI enforces this. Split modules instead of growing files.
- Code, identifiers, comments, commit messages: English.
- Internal docs, Issues, PRs: Japanese. Commit message format:
  `<work-prefix>: <very short title>`.

## Gates

Gates are independent and risk-proportional (design doc §10); do not
apply the full matrix mechanically to every change.

- Worker gate: `mise run validate:fast` (fmt + clippy + tests +
  500-line cap + extension JS `node --check`).
- Ticket integration: the worker gate on a clean candidate, plus the
  minimum extra verification the changed surface requires
  (browser/bridge/extension, packaging, platform-specific paths).
  CI lanes are declared in `quality-profile.yaml` (single source)
  and routed by `scripts/ci-classify.sh`, which fails closed on
  unknown events, unroutable bases, and unparseable profiles:
  docs-only → docs, ordinary ticket PR →
  fast (ubuntu), workflow/manifest/platform-trigger diffs →
  integration (3 OS), `release-*` → `main` PRs and
  `workflow_dispatch` → release (3 OS + release build).
- Release/freeze: `mise run validate:release` on the frozen
  candidate; the CI release lane is the full matrix entry point.
- `main` is only updated through the promotion contract in design
  doc §11: the active `release-x-y-z` branch (cut from `main`)
  integrates ticket PRs, the frozen candidate ships via an
  explicitly authorized `release-x-y-z -> main` release PR landed
  with a merge commit. No force-push, no history rewrite, no
  direct pushes to `main`.

## Completion states

Implementation, ticket integration, published-binary verification,
human real-machine acceptance, and stable promotion are recorded as
independent states (design doc §10.3). Human acceptance gates only
the stable promotion — it never blocks other tracks or ticket
integration, and it is never marked passed without a real run.

# ac v2

AtCoder-dedicated, CLI-first competitive programming environment.
Zero-based rebuild of `ac` (Issue #rebuildup/ac#590); the v0.5.0
codebase is frozen on the `legacy-v0-5` line and is not part of this
tree.

## Design SSOT

`docs/v2-design.md` is the canonical design document. Read it before
changing architecture, commands, or the workspace layout.

Hard rules (enforced by CI where possible):

- Single crate, single `ac` binary. No workspace members, no async
  runtime, no resident daemon.
- Commands: `init` / `doctor` / `login` / `logout` / `join` / `get` /
  `test` / `submit` — one system only.
- 500 lines per `.rs` file maximum.
- The only completion gate is the human 5-minute real-machine flow:
  empty dir → `ac init` → `ac doctor` → `ac login` → `ac join` →
  `ac test` → `ac submit` with a real AtCoder account.

## Build

```sh
cargo build --release   # produces target/release/ac
```

## Repository agent contract

See `AGENTS.md`.

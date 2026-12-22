# ac

AtCoder-dedicated, CLI-first competitive programming environment.
One binary, one workspace layout, no daemon — everything `ac`
writes stays inside the project directory.

This is the v2 rebuild (Issue
[rebuildup/ac#590](https://github.com/rebuildup/ac/issues/590)); the
design SSOT is [`docs/v2-design.md`](docs/v2-design.md).

## Install

`ac` is a project-local tool: pin it in the project's `mise.toml`
and run `mise install` there.

The current release line is `v2.0.0`. Pin it explicitly:

```toml
[tools]
"github:rebuildup/ac" = "2.0.0"
```

A global pin works too:

```sh
mise use -g github:rebuildup/ac@2.0.0
```

Prebuilt binaries are published to
[GitHub Releases](https://github.com/rebuildup/ac/releases) for
macOS (arm64/x86_64), Linux (x86_64), and Windows (x86_64). From
source: `cargo build --release` → `target/release/ac`.

The same binary is distributed on crates.io as the `atcoder-cli`
package (continuity with the v0.5.x line). Once `v2.0.0` is
published:

```sh
cargo install atcoder-cli --locked   # installs the `ac` binary
```

### Legacy crates.io packages

The v0.5.x workspace published 18 `ac-*` library crates
(`ac-algorithm`, `ac-analysis`, `ac-binding`, `ac-daemon`, `ac-fit`,
`ac-frontend`, `ac-heuristic`, `ac-iogen`, `ac-ipc`, `ac-llbc`,
`ac-llbc-extract`, `ac-llbc-lowering`, `ac-max`, `ac-network`,
`ac-resource`, `ac-services`, `ac-session`, `ac-spec`). They are
**retired**: not maintained, not used by ac v2, and not a supported
dependency. A final notice release on crates.io marks each one;
do not add them to new projects. The v0.5.x source remains at
[`legacy-v0-5`](https://github.com/rebuildup/ac/tree/legacy-v0-5)
and tag `v0.5.0`. `ac-eval` was never published (`publish = false`).
The bare crate name `ac` on crates.io belongs to an unrelated
third-party project — it is not this tool.

`ac` never modifies global or shell-profile state; it only writes
inside the project directory — `ac init` creates `.ac/` runtime
state, `ac join` generates per-contest Cargo packages
(`<contest>/Cargo.toml` + `<contest>/<label>/{main.rs,cases/,
problem.json}`), and all runtime state lives under `.ac/`.

### Windows note

Both Windows PowerShell 5.1 and PowerShell 7 ship a built-in `ac`
alias for `Add-Content` that shadows `ac.exe`. `ac` never edits
your profile — pick one of these instead:

- invoke the binary explicitly: `ac.exe doctor`
- run through mise: `mise exec -- ac doctor`
- or remove the alias once per profile:
  `Remove-Item Alias:ac -Force`

`ac doctor` detects this and other PATH collisions and reports
which `ac` actually runs.

`ac test` shells out to `cargo`/`rustc` from `PATH`. Under
`mise exec` your mise environment applies — including any
`RUSTUP_HOME`/`CARGO_HOME` redirection in your mise config — so a
rustup proxy resolves against that home and needs a default
toolchain there. If `ac doctor` warns on `rustup-home`, run
`rustup default stable` inside the same environment (it installs
into the active `RUSTUP_HOME`; nothing global changes), or invoke
`ac.exe` directly outside `mise exec` so your normal toolchain
environment applies.

## 5-minute flow

```sh
mkdir abc350 && cd abc350
ac init            # create .ac/ workspace state
ac doctor          # verify toolchain, browser, PATH
ac login           # opens AtCoder; load the MV3 extension once
ac join abc350     # fetch the contest: abc350/<label>/ packages
cd abc350/a        # or stay at the root and use selectors
ac test            # build the contest package, run sample cases
ac submit          # submit and wait for the judge result
```

`ac login` prints the path to the bundled Chrome extension
(`.ac/browser-extension/`). On first run: `chrome://extensions` →
Developer mode → **Load unpacked** → select that directory, then
complete the AtCoder login in the opened tab. The session is
stored in `.ac/credentials/session.json` and reused until
`ac logout`.

## TUI

Running bare `ac` inside a project opens the live dashboard:

| Key | Action |
| --- | --- |
| `t` / `s` / `r` | test / submit / refresh selected problem |
| `c` | Contests overlay (workspace, remote, watch-join) |
| `u` | Profile overlay + rating calculator |
| `Ctrl+P` or `:` | command palette |
| `,` | settings |
| `o` / `O` | open problem page / standings in browser |
| `?` | help |
| `q` / `Ctrl+C` | quit |

## CLI reference

`ac init [dir]` · `ac doctor` · `ac login` · `ac logout` ·
`ac join <contest-or-task>` · `ac get [problem]` ·
`ac test [problem] [--case N] [--timeout SECS]` ·
`ac submit [problem] [--language LANG]`

Every command accepts `--json` for machine-readable output.

## Development gates

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Every `src/**/*.rs` file must stay ≤ 500 lines (CI-enforced).
See `AGENTS.md` for the repository contract.

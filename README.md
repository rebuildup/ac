# ac

AtCoder-dedicated, CLI-first competitive programming environment.
One binary, one workspace layout, no daemon — everything lives in
your project directory under `.ac/`.

This is the v2 rebuild (Issue
[rebuildup/ac#590](https://github.com/rebuildup/ac/issues/590)); the
design SSOT is [`docs/v2-design.md`](docs/v2-design.md).

## Install

With [mise](https://mise.jdx.dev):

```sh
mise use -g github:rebuildup/ac@latest
```

Or pin it per project in `mise.toml`:

```toml
[tools]
"github:rebuildup/ac" = "latest"
```

Prebuilt binaries are published to
[GitHub Releases](https://github.com/rebuildup/ac/releases) for
macOS (arm64/x86_64), Linux (x86_64), and Windows (x86_64). From
source: `cargo build --release` → `target/release/ac`.

### Windows note

PowerShell ships a built-in `ac` alias for `Add-Content` that
shadows `ac.exe`. Remove it once per profile:

```powershell
Remove-Item Alias:ac -Force
```

or invoke `ac.exe` explicitly. `ac doctor` detects this and other
PATH collisions.

## 5-minute flow

```sh
mkdir abc350 && cd abc350
ac init            # scaffold Cargo project + .ac/
ac doctor          # verify toolchain, browser, PATH
ac login           # opens AtCoder; load the MV3 extension once
ac join abc350     # fetch statement + sample cases
ac test a          # build src/bin/a.rs, run sample cases
ac submit a        # submit and wait for the judge result
```

`ac login` prints the path to the bundled Chrome extension
(`.ac/browser-extension/`). On first run: `chrome://extensions` →
Developer mode → **Load unpacked** → select that directory, then
complete the AtCoder login in the opened tab. The session is stored
in `.ac/credentials/` and reused until `ac logout`.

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

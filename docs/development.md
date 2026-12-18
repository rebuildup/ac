# Development

## Prerequisites

- `mise` — project toolchain bootstrap(`mise.toml` が正本)
- `rustup` または mise 経由の Rust — `rust-toolchain.toml` が version の正本
- `git`, `gh`(GitHub delivery に使用)

## Bootstrap

```sh
mise install
```

`rust-toolchain.toml` が Rust version を pin する。mise と rust-toolchain
の version は一致させ、競合する二重 pin を作らない。

## Daily commands

| Command | Purpose |
| --- | --- |
| `mise run check` | worker gate: `cargo fmt --check` + `clippy -D warnings` + `cargo test` |
| `mise run validate:integration` | ticket integration gate(CI と同じ semantics) |
| `cargo run -p atcoder-cli -- doctor` | 外部ツール(cargo-compete / wt / gh 等)の検出確認 |
| `mise run worktree:setup` / `worktree:teardown` | worktree frontend 共通の lifecycle 入口 |

## Worktrees

Worktrunk (`wt`) を標準 frontend とし、Orca / plain git からも同じ
`mise run worktree:*` 入口を呼ぶ。port など worktree 固有の値は
`scripts/worktree/setup.sh` が branch 名から `.worktree.env` に生成する。
Rust の `target/` は worktree 間で共有しない(`worktree-workflow` skill)。

## CI

`.github/workflows/ci.yml` が `pull_request` と `main` / `release-*` への
`push` で `mise run check` と同じ検査を実行する。branch protection に
固定の required status check は置かない(github-delivery の baseline)。

`check`(ubuntu-latest)に加えて `windows`(windows-latest)ジョブが
Windows 上での fmt / clippy / test を検証する。Phase 1 の対象外で
ある Windows の結果はリリースゲートに含めず、対応状況と既知制約は
`docs/platforms.md` にまとめる。

## E2E fixture 検証

`scripts/scenarios/run.sh` は実 `ac` バイナリを scripted fixture
(`AC_ATCODER_FIXTURE_DIR`)経由で E2E 実行し、atcoder.jp への
トラフィックなしに Algorithm フロー全体を検証する。
fixture の manifest 形式は `crates/ac/src/fixture.rs` の
モジュールコメントが正本。証跡と比較測定は
`docs/verification/p2-a-slice.md` を参照。

自動解析の契約は 2 本の harness で検証する。`analysis-auto.sh` は
watcher の世代管理・dedupe・daemon 停止からの再開を、Charon の有無に
関わらず lifecycle として証明する(Charon 非搭載環境では terminal
`failed` を完了として扱う)。`analysis-real.sh` は `AC_CHARON` または
PATH 上の pinned Charon がある環境でのみ実行され、実解析の
`finished`・report の snapshot digest/出自・最終保存の鮮度・
foreground `ac test` との性能非干渉を実測する。browser extension の
pairing 失効境界は `crates/ac/resources/extension/background.test.js`
を `bun test` で検証する。

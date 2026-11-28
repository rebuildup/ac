# Architecture

> 現時点では開発基盤のみが存在する。目標アーキテクチャは
> `docs/requirements/` の正本化を経て確定し、本書を更新する。

## Current state (bootstrap)

```text
crates/ac/    単一の Rust CLI バイナリ(clap)
             `ac --version` / `ac doctor` のみを実装
```

- 言語・toolchain: Rust (edition 2024, `rust-toolchain.toml` pin)
- 検証: `mise run check` = fmt + clippy + test。CI は同 semantics
- worktree: `scripts/worktree/` が frontend 中立の lifecycle 入口

## Planned boundaries (仮説 — 要求正本化で確定する)

入力資料に基づき、少なくとも次の責務分離が想定される。いずれも
未実装であり、crate 構成・命名は正本化の結果に従って決める。

- AtCoder との接続(問題取得・提出・結果取得 — 認証方式は技術スパイク)
- テストケース収集・生成(ac-test の機能移行候補)
- アルゴリズム系・ヒューリスティック系それぞれの競技 workflow
- cargo-compete 等の既存ツールチェーンとの連携/委譲

## Decision records

- `docs/adr/ADR-0001-repository-bootstrap.md` — bootstrap 構成

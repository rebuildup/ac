# Architecture

> 目標アーキテクチャの正本は `docs/requirements/architecture.md`。
> 本書は現在の実装状態と ADR 一覧を示す。

## Current state (bootstrap)

```text
crates/ac/    単一の Rust CLI バイナリ(clap)
             `ac --version` / `ac doctor` のみを実装
```

- 言語・toolchain: Rust (edition 2024, `rust-toolchain.toml` pin)
- 検証: `mise run check` = fmt + clippy + test。CI は同 semantics
- worktree: `scripts/worktree/` が frontend 中立の lifecycle 入口

## Planned boundaries

目標構成・責務・データ所有権・依存方向は
`docs/requirements/architecture.md` を正本とする。
crate 構成はモジュラーモノリス候補であり、分割は依存関係・
変更頻度・テスト境界の証拠に基づく(architecture.md §6)。

## Decision records

- `docs/adr/ADR-0001-repository-bootstrap.md` — bootstrap 構成
- `docs/adr/ADR-0002-product-scope-and-domains.md` — 製品境界・ドメイン・命名
- `docs/adr/ADR-0003-daemon-architecture.md` — 管理主体の実行形態(P0スパイクで確定)
- `docs/adr/ADR-0004-external-engine-delegation.md` — 録画・AHC評価・ジャッジ環境の委譲
- `docs/adr/ADR-0005-correctness-invariants.md` — 正確性の不変条件とデータ所有権

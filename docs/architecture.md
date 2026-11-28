# Architecture

> 目標アーキテクチャの正本は `docs/requirements/architecture.md`。
> 本書は現在の実装状態と ADR 一覧を示す。

## Current state

```text
crates/ac/            CLI クライアントバイナリ(clap)。`ac --version` /
                      `ac doctor` のみ。IPC 経由でデーモンへ接続する
                      クライアント基盤は #16、CLI 骨格は #22
crates/ac-daemon/     オンデマンドデーモン(ADR-0003)の実行時基盤。
                      現在は単一インスタンス用の固定エンドポイント解決
                      (endpoint)と lockfile 排他取得(instance)のみ。
                      IPC サーバ/スポーンは #16、セッション結線は #17
crates/ac-session/    競技セッション層。SessionId / CompetitionKind /
                      SessionStatus / ContestSession の骨格。
                      ライフサイクル・対象解決・ルールは #17
crates/ac-algorithm/  Algorithm ドメイン。Task/Solution/Case/
                      TestRun/Verdict/Submission/PracticeAttempt の型骨格
crates/ac-heuristic/  Heuristic ドメイン。EvaluationToolset/SeedSet/
                      Candidate/Experiment/Trial/Score/Baseline/
                      Comparison/Sweep/Visualization の型骨格
crates/ac-services/   共通サービス層。data(SQLite アクセス層:
                      WAL + BEGIN IMMEDIATE + busy リトライ +
                      user_version マイグレーション機構)を実装済み。
                      jobs/network/submit/capture は各担当 Issue の
                      シームのみ
```

依存方向は `docs/requirements/architecture.md` §7 に従い Cargo の
依存関係で強制する。現時点で実現済みの辺: 両ドメイン
(`ac-algorithm` / `ac-heuristic`) → `ac-services`(`JobId` 等の共通
プリミティブ)、`ac-session` → `ac-services`。`ac-session` → 両ドメインの
辺は #17 がエンジン結線を実装する際に追加する(現状は未使用の依存を
置かない)。両ドメインは互いに依存せず、`ac`(CLI)と `ac-daemon` も
ドメイン型を直接参照しない。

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

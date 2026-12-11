# Architecture

> 目標アーキテクチャの正本は `docs/requirements/architecture.md`。
> 本書は現在の実装状態と ADR 一覧を示す。

## Current state

```text
crates/ac/            CLI クライアントバイナリ(clap)。コマンド体系・
                      対象解決・JSON/人間出力分離・補完・doctor を実装
                      (#22、docs/cli.md)。`ac daemon` が IPC サーバを
                      ホストし、session.* メソッドを ac-session の
                      SessionRuntime 経由で捌く(セッションは
                      SQLite に永続化され、`sessions.detail` JSON が正本)
crates/ac-daemon/     オンデマンドデーモン(ADR-0003)の実行時基盤。
                      単一インスタンス用の固定エンドポイント解決
                      (endpoint)と lockfile 排他取得(instance)、
                      および SessionRuntime セッション結線シーム(#17)
crates/ac-session/    競技セッション層。SessionId / CompetitionKind /
                      SessionPhase / ContestSession とライフサイクル・
                      対象解決・ルールポリシー(#17)
crates/ac-algorithm/  Algorithm ドメイン。Task/Solution/Case/
                      TestRun/Verdict/Submission/PracticeAttempt の型骨格
crates/ac-heuristic/  Heuristic ドメイン。EvaluationToolset/SeedSet/
                      Candidate/Experiment/Trial/Score/Baseline/
                      Comparison/Sweep/Visualization の型骨格。
                      toolset モジュールで公式ツール群(AHC gen/
                      tester/vis)の取得・展開・ビルド・プローブ・
                      永続化を実装(#29)。evaluation モジュールで
                      seed set 定義(train/eval 分離)・gen による
                      入力実体化・JobManager 経由の並列試行実行
                      (batch/interactive、Score パース、timeout/
                      cancel/部分再開)を実装(#30)。experiment モジュールで
                      実験モデルを実装(#31): ExperimentManager が
                      run request → manifest(toolset/seed set/候補
                      ソーススナップショット・solver build ID・
                      環境・limits・policy の再現性ピン)→ 永続化を
                      束ね、recover() で再起動後の trial 整理
                      (dead job の requeue・終端 settle)を行う。
                      ScoreContract で contest ごとの採点契約
                      (max/min・absolute/relative・valid/invalid/
                      absent)を解決し、ローカルスコアを公式順位と
                      混同しない(OfficialRank は構築不能)。
                      CandidateAggregate が seed set 横断の集計と
                      契約順 ranking を #32 へ供給する。呼び出しは
                      ライブラリ API が入口で、デーモン/CLI 経由の
                      配線は #33 以降で行う
crates/ac-services/   共通サービス層。data(SQLite アクセス層:
                      WAL + BEGIN IMMEDIATE + busy リトライ +
                      user_version マイグレーション機構)を実装済み。
                      toolsets テーブル + ToolsetRepo で toolset の
                      来歴(URL/SHA-256/fetched_at)と状態
                      (ready/failed + 失敗段階)を永続化(#29)。
                      seed_sets テーブル + SeedSetRepo で seed 集合を
                      永続化し、trials.seed を TEXT 化して u64 全域の
                      seed を保持(#30、schema v4)。experiments/trials
                      に detail JSON カラムを追加し、manifest・
                      retention gap 等の版付き payload を scalar
                      projection と分離して保持(#31、schema v6)。
                      network/submit/capture は各担当 Issue の
                      シームのみ
```

依存方向は `docs/requirements/architecture.md` §7 に従い Cargo の
依存関係で強制する。現時点で実現済みの辺: 両ドメイン
(`ac-algorithm` / `ac-heuristic`) → `ac-services`(`JobId` 等の共通
プリミティブ)、`ac-session` → `ac-services`、`ac`(CLI/デーモン
ホスト)→ `ac-session` + `ac-services`(対象解決・データ領域診断)、
`ac-ipc` → `ac-daemon`(エンドポイント/単一インスタンス)。
`ac-session` → 両ドメインの辺は #17 がエンジン結線を実装する際に
追加する(現状は未使用の依存を置かない)。両ドメインは互いに依存
せず、`ac` と `ac-daemon` はドメイン型を直接参照しない。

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
- `docs/adr/ADR-0004-engine-delegation.md` — 録画・AHC評価・ジャッジ環境の委譲
- `docs/adr/ADR-0005-correctness-invariants.md` — 正確性の不変条件とデータ所有権

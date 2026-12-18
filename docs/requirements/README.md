# Requirements — 正本 index

このディレクトリは製品要求の正本である。会話履歴や個人メモに依存せず、
ここの文書だけから要求・設計・受入条件を再構成できることを目的とする。

## Source documents (原文保存)

| File | 役割 |
| --- | --- |
| `atcoder-integrated-environment-plan.md` | 製品構想・要求整理 v0.1(基本文書) |
| `atcoder-architecture-review-decisions.md` | 第三者レビュー後の設計決定(優先文書) |
| `static-resource-analysis-design-v0.2.1.md` | 静的資源解析ラインの設計・要求入力 v0.2.1(提案) |

**優先順位**: 基本文書と決定文書が矛盾する場合は
`atcoder-architecture-review-decisions.md`(以下「決定文書」)を優先する。
決定文書が変更していない機能要求・ユースケース・品質条件は基本文書から
維持する。静的資源解析設計書 v0.2.1 は提案入力であり、R1–R10/S0 の
採用状態は ADR-0008(ライン採用)と ADR-0009(P0 実証の採用判定・
RA1 以降の範囲)が管理する。RA1 の設計修正(保証属性の直交モデル化・
kit の位置づけ・編集系の独立性・統合 Work Unit)は ADR-0010 が管理
する。crates.io 公開・配布体制(命名・ライセンス・公開順序・
Trusted Publishing・リリース系統)は ADR-0011 が管理する。
PR #236 差し戻しレビューの反映(TUI 初回競技導線・RA2 有用性
判定・実操作 Proof の受入条件 AC-18/AC-19)は ADR-0012 が、
TUI 実用版と RA2 収束の分離(案 A 採用)は ADR-0013 が管理する。
設計書中の技術候補・閾値は ADR-0009 で採否が確定したものを
除き未実証として扱う。

## Canonical documents (派生正本)

| File | 内容 |
| --- | --- |
| `product.md` | 製品境界・確定要求・非目標・不変条件・機能台帳(静的資源解析の提案要求を含む) |
| `use-cases.md` | ユースケース UC-01〜14・操作モデル・静的資源解析ラインの提案 UC-15〜18 |
| `architecture.md` | 目標アーキテクチャ・責務・データ所有権・依存方向・静的資源解析の境界 |
| `quality-acceptance.md` | 品質・受入条件 AC-01〜24・性能目標候補・検証方針・静的資源解析ラインの受入条件 AC-13〜19 |

## ローカルファースト再設計(#496)

- [ローカルファースト再設計](local-first.md): 作業単位・情報台帳・保存時テストと条件付き提出の状態契約・ローカル問題とテンプレート仕様・常時観測TUIの設計。決定は ADR-0021 が管理する。

## TUI v2 (次期設計)

- [TUI v2 specification](tui-v2/spec.md): 製品要求・ユーザーストーリー TV2-01〜12。既存 AC-18/19 と性能契約を維持する。
- [Screen contract](tui-v2/screen-contract.md) / [Surface contract](tui-v2/surface-contract.md): レイアウト、テーマ、全画面、操作、状態遷移の規範。
- [Plan](tui-v2/plan.md) / [Tasks](tui-v2/tasks.md) / [Acceptance](tui-v2/acceptance.md): 責務、依存順、受入証拠。Issue #448。既存 RA3 の要求を変更しない。

- [初回利用・導入・Windows対応契約](tui-v2/onboarding.md): 起動、CLI/TUI help、初回競技導線、Windows command resolution・native/WSL、配布物による実利用受入 (#464/#465)。

- [競技UX v2 — 問題中心の操作契約](tui-v2/problem-first.md): 単独問題、主要CLI、対象解決、ケース自動準備、提出・追跡、共通TUI/CLI受入 (#466)。

## Rules

- 原文(source documents)は編集しない。変更は派生正本と ADR で行う。
- 派生正本を変更する場合は、根拠となる節(基本文書 §n / 決定文書 §n /
  静的資源解析設計書 §n / ADR)を各項目に対応付ける。
- 「初期リリースへの採用時期」と「要求の採否」を混同しない。
  未実装の機能要求は削除せず、導入段階で管理する。
- 未確定の技術判断は「仮説」として明示し、P0 技術スパイクの Issue に
  紐付ける。証拠なしに確定仕様として扱わない。

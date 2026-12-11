# TUI v2 — 実装 Work Units

> 改訂注記（#496、2026-12-12）：T04の完了条件（機能別tabの全route）とT07の受入母集団は [local-first.md](../local-first.md) §10/§13 の縦方向観測面と L01〜L12・AC-21〜24 へ読み替える。再設計の実装work unitは #498〜#505 とする（#504がT04相当、#505がT07相当の統合受入）。

[Spec](spec.md) / [画面契約](screen-contract.md) / [plan](plan.md) / [受入](acceptance.md)。この一覧は切り分けと依存の設計。実行管理の正本は #448 にリンクする GitHub Issue graph とし、実装開始時に T-ID と Issue/PR を対応づける。各 ticket の枝は Issue番号、target は release-0-5-0。受入の省略や実装側の裁量で画面構成を変更しない。

| ID | 依存 | 完了状態（成果物・局所 Proof） |
|---|---|---|
| T01 | #448、v0.4.0 還流 | 最新正式 skills を同期。OpenCode の実画面 Home/active workspace/palette/sidebar を寸法・テーマ・参照元付きで保存。現行 ac の対応画面と全 Screen 移行台帳を照合。120×36/80×24 の全 route/overlay のセルモック、テーマ差分、異常状態を確定し実寸で比較。未解決事項を正本へ反映。production 仮実装なし。 |
| T02 | T01 | Shell、semantic theme、全 primitives、responsive layout、Unicode width、Action registry、Focus/Overlay、generation-safe reducer。既存 adapter 接続。buffer snapshot、キー衝突、focus復元、resize、stale response、二重実行の負例。 |
| T03 | T02 | Home/Discover/recent session/URL/Join wizard の全状態。匿名新規・公式認証要求・既存workspace adopt・resume を fixture で確認、Home と join の実画面。 |
| T04 | T02,T03 | Algorithm 観測面（対象・解析→テスト→提出の縦方向単一route。機能別tab・Statement全文表示は廃止しブラウザ導線を保持。詳細は local-first.md §10）、編集・copy・samples・test・submit、Spec/Source/Max/IO は節内の詳細展開として保持。対象解決は #498 の作業単位bindingを前提とする。選択維持、ケース差分、Unknown、stale report、確認境界、長い日本語/数式の契約テストと実画面。 |
| T05 | T02,T03 | Heuristic workspace の Overview/Seeds/Evaluation/Compare/Submissions と全 forms。toolset、seed、eval/holdout、比較、promote、提出を fixture で完結、欠損/失敗時の状態と実画面。 |
| T06 | T04,T05 | Status/Help、公式ブラウザ認証（onboarding §7）、切断/復帰、全 action 検索、キー移行表、旧 Screen/描画経路の撤去。旧→新機能対応表に未移行なし。画面側の raw 色、raw JSON 表示、独自 action dispatch を除去。 |
| T07 | T06 | 統合候補を freeze し [acceptance](acceptance.md) を実施。AC-18/19・性能非退行、全画面 capture・独立視覚レビュー・実 TTY 操作、README/利用ガイド・release notes。main 統合承認前で停止。 |

T04 の内部作業は Statement/Tests と Analysis/Submissions に分けてよいが、共通 route と confirmation を T02 で確定し、依存する変更は同時編集しない。T05 は Algorithm の実装を AHC に複製せず共通 shell の primitive を共有する。テストは各 ticket の変更境界を中心に実施し、全体E2E/全OS実機は T07 に集約する。未達は未達として記録し、代替表示や対象外化による合格は禁止。

## 横断する利用開始の依存

#464 は T02/T03/T06 の action/help/起動契約と T07 の初回利用評価へ適用する。#465 は #52/#292 と連携する Windows 実用経路の独立 workstream。native の実装設計は ADR-0006 を具体化し、T07 は #464/#465 の受入も満たす。詳細は [onboarding.md](onboarding.md)。

## 問題中心の操作基盤

#466 の P1〜P6 は [problem-first.md](problem-first.md) を正本とする。T02/T03は共通対象解決・短いaction・単独問題導線を前提に設計、T04/T05は独自の取得/テスト/提出経路を実装せず共通use caseへ接続する。T07はP01〜P11の成立を必須とし、再設計分として local-first.md §13 の L01〜L12・AC-21〜24 も必須とする。

#466 P3 に自動spec/ケース生成・source保存時の静的解析・前景優先を含める。#464 にブラウザ認証の実サービス成立性、通常経路、期限切れ復旧を含める。認証と自動jobは共通serviceとしてT04/T06に接続する。

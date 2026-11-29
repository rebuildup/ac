# ADR-0010: RA1 設計修正 — 保証属性の直交モデル化・kit の位置づけ・編集系の独立性・RA1 統合スコープ

- Status: Accepted
- Date: 2026-11-29

## Context

Issue #156 は、RA1 着手に先立ち、ユーザー指摘の設計上の不整合を
正本・ADR・Issue へ反映する作業である。採用の骨格は ADR-0008
(ライン採用・境界)と ADR-0009(P0 実証の採用判定・RA1 以降の範囲)
で確定済みであり、本 ADR はその範囲内の設計修正を記録する。
修正の正本ソースはユーザー指示(2026-11-29)であり、設計書
`docs/requirements/static-resource-analysis-design-v0.2.1.md` は
原文保存のため変更しない。

反映する修正は 5 点である。

1. 証拠付き上下界の結果型で、保証種別・確率モデル・仮定・
   終了性・coverage を直交する属性としてモデル化する。
   RA1-3(#138)のスコープ記述がこれらを単一の区分
   (exact / conditional / expected / unknown)に潰して読める
   ため、明確化が必要である。
2. 経験的な浮動小数点マージン(f64+ε の外向き丸め)を健全な
   上界保証として扱わない。
3. atcoder-kit は参照・互換性検証資産であり、特定テンプレート
   への依存で S0(std-only 必須)を代替しない。
4. 編集系(W1/R7 系)の編集境界判定は解析 frontend の成功や
   Charon 依存を必須としない。
5. RA1 に統合 Work Unit(CLI/IPC/永続化/casegen 接続、TUI、
   E2E 実用候補ゲート)を追加する。

あわせて、ADR-0009 D-6 が引き継いだ P0 の限界・未検証領域を
RA1 の受入条件へ明示する。

## Decision

### D-1. 保証属性は直交する軸としてモデル化する

証拠付き上下界の結果契約は、保証種別(derivation)、確率モデ
ル(domain)、仮定(assumptions)、終了性(termination)、
coverage を**独立した属性**として保持する。これらを単一の
列挙値に潰して表現しない。

このモデル化は設計書 §2.2 が既に定義する直交軸
(cost_kind / derivation / domain / assumptions / validation /
optimization / termination / coverage)と整合する。#138 の成果物
記述「exact / conditional / expected / unknown の区別」は
その一部を単一 enum として読めるため、スコープ注記で
「保証種別・確率モデル・仮定・終了性・coverage は直交する
属性であり、一つの区分値に集約しない」ことを明示する。
conditional は検証可能な局所仮定つき、expected は確率モデルを
伴う、など各軸の値は独立に組み合わせられる。

### D-2. 経験的な浮動小数点マージンは健全な上界保証ではない

f64+ε の外向き丸め(例: 1e-9 マージン)は経験的・未証明の
マージンであり、√/log を含む項の形式的健全性は未証明である
(ADR-0009 D-6)。この種の結果は独自の保証種別(経験的/未証明)
として表示し、exact・conditional の健全な上界として報告
しない。数値上界の健全性は設計書 §12.3 の規則(誤上界 1 件で
規則停止・修正・反例回帰化)に従う。

### D-3. atcoder-kit は参照・互換性検証資産である

pinned kit prefix(atcoder-kit 固定コミット
`27c79d7f9dffd5fd382f019ae778d8a1097f37bd`)は互換性を検証済みの
資産であり、特定テンプレートへの依存が S0(std-only 必須)を
代替しない。

RA1-4 の std-only 骨格生成は kit に依存せず独立に成立させる。
生成 prefix と pinned テンプレートの byte 一致は互換性の回帰
チェックであり、プロダクト契約ではない。kit には標準ソフト
ウェアライセンスが未設定であり(設計書 §6.2.0)、生成物への
verbatim 同梱を製品契約にしない。3 標準スタイル(token /
scanner / line)+明示選択時のみ proconio の構成と、行構造契約は
ADR-0009 D-5 の採用を維持する。

### D-4. 編集系の判定は facts モデル前提で frontend 非依存

編集境界判定(W1/R7 系)は facts(ファイルハッシュ・現在スタイル・
論理消費順・I/O インターリーブ・行構造・シンボル定義スコープ/
使用回数/純粋性/出力引数か)を入力契約として受け取り、判定器の
成立は解析 frontend の成功や Charon への依存を必須としない。
facts の取得・自動抽出は別の関心事であり、frontend(現時点で
Charon が第一候補)・手動・他経路のいずれでも供給できる。
解析器が未導入または失敗していても編集境界判定は成立する。
これは設計書 §10 の `plan_rewrite` / `validate_rewrite` が
problem_opt・diagnostics_opt ともに None で成立する境界と
一致する。ADR-0009 D-7 の「W1 … facts 抽出は frontend 依存」
は facts *抽出* の配置を述べたものであり、判定器の依存では
ないことを本 ADR で明確化する。

### D-5. RA1 に統合 Work Unit を追加する

RA1 の範囲に以下を追加する(ユーザー指示、Issue #157–#159)。

- RA1-5: ac 統合 — 新規コアクレートと IPC メソッド、workspace
  配下への永続化レイアウト、fact/spec → ac-test GenSpec への
  射影接続、CLI コマンド面と `ac doctor` の依存検出(#157)。
- RA1-6: TUI 統合 — spec ビュー・上下界結果・I/O 生成
  プレビュー/適用を `ac tui` へ追加(#158)。
- RA1-E2E: 実問題→spec→I/O 生成→最大化の実用候補ゲート
  (#159)。

トラッキング Issue #142 の Work Unit 一覧をこれに合わせて更新
する。統合はアダプター層に限定し、解析コアの独立境界(R9)と
v0.1.0 収束候補への非混入(ADR-0008 D-2)を維持する。

### D-6. P0 引継ぎ事項を RA1 受入条件へ明示する

ADR-0009 D-6 の限界・未検証領域のうち RA1 が扱うもの
(provenance の原文スパン・版・抽出方法・検証状態、en
セクション未計測、E1/E3 のコーパス偏り、E 問題 4 件の見通し、
f64 丸め未証明、E5 未カバー領域)を `quality-acceptance.md`
の RA1 受入条件へ転記する。nightly/stable 乖離は RA2 の入口
ゲート(ADR-0009 D-2)のまま変更しない。

## Consequences

- 派生正本(product-requirements / use-cases / architecture /
  quality-acceptance)を更新し、#138 のスコープ注記・#141 の
  kit 位置づけ・#142 の Work Unit 一覧へ反映した。
- 設計書 v0.2.1 は原文保存のまま変更しない。設計書 §2.2 の
  直交軸と本 ADR のモデル化は整合する。
- ADR-0009 D-5 の kit prefix 合成という採用方式のうち、
  「prefix をそのまま製品の生成機構とする」部分は本 ADR D-3
  で位置づけを修正する。3 標準スタイル + 任意 proconio、
  行構造契約、編集境界判定器の採用自体は維持する。
- RA1 の完了判定には統合 Work Unit(#157–#159)と E2E ゲートを
  含める。コード解析を伴う RA2 以降の範囲は変更しない。

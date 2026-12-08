# RA2 有用性評価基準と飽和監査（Issue #241）

- 日付: 2026-12-12
- 関連: ADR-0012（D-2 が仕様）、AC-19（`docs/requirements/quality-acceptance.md`）、
  設計書 `docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.2–12.4、
  先行評価 `docs/spikes/analysis/217-ra2-5b-reevaluation.md`

## 1. 目的

PR #236 のレビューで指摘された 2 点を本ドキュメントで正規化する。

1. 「有用な上界」の評価基準が暗黙のまま — 何をもって有用と判定するかを
   正準化し、以後のコーパス評価が同じ物差しを使えるようにする。
2. 飽和（`i128`/`f64`/`u64` 境界）に関する健全性監査 — BoundResult が
   過小の「証明済み」上界を出しうる経路を洗い出し、修正する。

## 2. 「有用な上界」の正準評価基準

ADR-0012 D-2 および設計書 §12.3（参照上界との比較）に基づく。
評価対象はコーパス各問題の BoundResult で、以下をすべて満たすものを
「有用」と分類する。

### 2.1 証明可能性の前提

- `derivation` が `Exact` / `UpperBound` / `Interval` のいずれかであり、
  `Empirical`・`estimate` のみの結果は「有用な上界」に**数えない**
  （推定値は証明ではない）。`Unknown` も同様。
- `domain` / `termination` / `coverage` が結果の主張範囲を限定している
  場合、その限定を明示した上で判定する。限定なしに主張を広げない。
- `probability_model` が `expected` の場合、確率モデルの仮定は
  `assumptions` に記録されていること（AC-19）。

### 2.2 参照上界との比較（設計書 §12.3）

- 参照上界は「仕様から導ける自明な上界」（例: 入力サイズに対する
  二次の自明な上限）であり、解析器の出力を参照にしてはならない。
- 判定は**数値優先**：literal-OR（全条件を満たせば加点）ではなく、
  §12.3 の優先順位（数値的に有意な改善 > 構造的な有用性）で比較する。
  先行評価（#217）で literal-OR が 10/20、数値優先が 1/20 という
  逆転が観測されており、数値優先を正準とする。

### 2.3 入力・仮定の来歴

- `subject.problem` / `environment` 参照が存在し、解析がどの問題・
  どの環境スナップショットに対するものか追跡可能であること。
- `assumptions` の各要素は `tier` と述語を持ち、コーパス問題の
  仕様から導ける仮定のみを許容する。解析器内部の便宜的仮定
  （例: 「メモリ確保は成功する」等の暗黙仮定）は `assumptions` に
  明示されていなければならない。

### 2.4 対象量の妥当性

- time 系（実行時間・ステップ数）と space 系（ピークメモリ・
  アロケーション量）は**別の軸**として評価する。time の有用性を
  space の結果で代替しない。
- `bytes_peak`（ピークメモリ）は `lower_bound` のみが意味を持つ
  量であり、上界としての有用性判定の対象外とする（下界は
  「これだけは必要」という情報であり、過大評価の心配がない）。

### 2.5 数値的に不可能な理由の扱い

- 区間評価で `lo == hi == 0` となる「空虚な区間」（vacuous
  interval）は、有用な上界として**カウントしない**。先行評価で
  abc484_b / abc479_c がこのケースに該当した。
- `NumericValue` は `i128` テキストを正確に保持する
  （`ac-analysis/src/quantity.rs`）。u64 飽和などの精度落ちは
  BoundResult の数値経路には存在しない。

### 2.6 opaque / プログラム由来シンボルの扱い

- 式中の `sym{n}` / `it{n}` / `arg{i}` など解析器が生成した
  不透明シンボルは、`SymbolicBound.variables`（本 Issue で追加）
  で列挙される。これにより消費側は式を再パースせず、
  「プログラム由来の不透明項のみで構成される式」を
  spec-correlation-unverified として分類できる。
- opaque-only の結果は有用性カウントから除外するか、
  「仕様相関未検証」として別ラベルで報告する。

## 3. 飽和監査の結果（本 Issue で修正済み）

監査対象: `ac-resource` の `ScalarRange`/`SExpr`/`AbsState`/library
パスと `ac-max` の f64 経路。

### 3.1 監査で問題なしと確認した経路

- `ScalarRange`（`crates/ac-resource/src/range.rs`）は `i128` ベースで
  外側丸め（`None` = 無限）。`of_type` は `u64::MAX` を含めて
  i128 で正確に表現でき、端点での飽和はない。
- `NumericValue`（`crates/ac-analysis/src/quantity.rs`）は i128
  テキストを正確に運ぶ。BoundResult の数値経路に u64 飽和なし。
- `SExpr::eval` は `Option` を返し、呼び出し側は `None` を
  unknown として扱う。`eval_interval` は `ScalarRange` 上で
  外側丸めに一貫している。
- `ac-max` の f64 経路は `Bound::Real` → `Derivation::Empirical`
  / `estimate` のみに流れ、健全な上界主張には到達しない。

### 3.2 発見・修正した欠陥

| # | 箇所 | 欠陥 | 修正 |
|---|------|------|------|
| 1 | `crates/ac-resource/src/state.rs` `AbsState::join` | may-分岐で `sym{n}`/`it{n}` 名が衝突した際、`var_ranges` エントリが上書きされ、真の上界を下回る範囲になりうる | 衝突時に hull-join。`sym_counter`/`it_counter` も `max` でマージし名前再発行を防止 |
| 2 | `crates/ac-resource/src/sexpr.rs` `eval_sum_interval` | 具体的 `Sum` の `h - l` が i128 で wrap し、小さな範囲として反復経路に入りうる | `h.saturating_sub(l) <= 4096` ガードで外側音響の `count * body` 経路へ退避 |
| 3 | `crates/ac-resource/src/exec.rs` `UnaryOp::Neg` | `i128::MIN` 端点に対する `saturating_neg` が有限の `i128::MIN` を返し、真の下界を下回る範囲を生成 | `neg_range` ヘルパーで `checked_neg` を使い、表現不能な端点は無限（`None`）へ拡張 |
| 4 | `crates/ac-resource/src/library.rs` | 2 箇所の未チェック否定（`member_delta` の範囲否定、`shrink_member_fields` の `member_delta.lo`） | `checked_neg` に置換 |
| 5 | `crates/ac-resource/src/range.rs` `mul_ext` | `sign_of` が `PInf`/`Both` を符号なし（0）扱いし、`[0,+inf) * (-inf,+inf)` のような積が `point(0)` に潰れ、真の上界を大きく下回る有限区間を生成しえた（#217 で観測された vacuous interval=0 の有力な原因） | `PInf` に符号 +1 を与え、`Both` を早期に毒入れ。無限端点を含む積は正しく無限側へ拡張する |

### 3.3 回帰テスト

- `state.rs`: 衝突する `var_ranges` エントリが join で hull され、
  カウンタが `max` でマージされること。
- `exec.rs`: `neg_range` が `i128::MIN` 端点を含む範囲で
  無限側へ拡張すること。
- `sexpr.rs`: 巨大な具体的 `Sum` 境界で `h - l` が wrap せず
  `ScalarRange::full()` に退避すること。
- `range.rs`: 無限端点を含む `mul` が `point(0)` に潰れず
  正しく全域へ拡張すること。

## 4. `SymbolicBound.variables`（spec-correlation の来歴）

`SymbolicBound` に `variables: Vec<String>`（ソート済み、
serde 互換の追加フィールド）を導入した。

- `ac-resource`（`report.rs`）: `SExpr::vars()` から充填。
- `ac-max`（`result.rs`）: `Objective::variables()`（スカラー項の
  変数 + `sum(name, ...)` のアイテムキー）から充填。
- 空ベクタは「生成側が列挙しなかった」ことを意味し、
  `skip_serializing_if` で後方互換を維持する。

これにより BoundResult の消費側（評価器・UI）は式テキストを
再パースせずに、opaque/program-derived シンボルの有無を
判定できる。

## 5. スコープ外

- コーパス全体の再評価（閾値・S0–R5 ゲート）は Issue #243。
- `.tmp/ra2-eval/` ドライバ・閾値・ゲート定義の変更は行わない。

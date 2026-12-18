# RA2-6b: spec 相関検証の設計メモ

#289 RA2-6b の設計検討記録。AC-19 の `useful_ver` ゲート
(`SymbolicBound.variables` が spec symbol と相関検証済み)を実現するための
データフローと join key の候補を整理する。実装は未着手。

## 現状のデータフロー

`crates/ac/src/source_analysis.rs` の `analyze_problem` は同一
`ac_frontend::Program` に対して 2 つの独立した解釈を走らせる:

```
program ──▶ ac-binding::interpret_program ──▶ entry_trace
         └─▶ bind_trace(trace, spec) ──▶ BindingReport
              (event → spec symbol, ir_span 付き)

program ──▶ ac-resource::analyze_program ──▶ BoundResult[]
              (式中の変数は sym{n} / it{n} の fresh 名)
```

`sym{n}` は `AbsState::fresh_sym_var`(`state.rs:448`)が入力読み取りや
slice 長のモデル化時に採番し、`it{n}` は `fresh_iter_var`(`state.rs:439`)
がループ反復変数として採番する。両者とも spec とは無名のまま
`SymbolicBound.variables` に出る。

## summarize 側の現行ゲート

`.tmp/ra2-eval/analysis/summarize-*.py` の `useful_ver` は
`useful_incl AND variables.is_empty()` — 変数を 1 つでも含む式は
「spec 相関未検証」として保守的に落とす。driver-289/300 の実測では
qualifying bound の `variables` は全て非空(`sym0`, `sym1`, ...)
なので ver は構造的に 0/20。**変数を spec symbol に写像できれば
ver の分母が生まれる**のが RA2-6b の役割。

## 相関の 2 系統

1. **`sym{n}`(入力由来)→ spec scalar symbol**
   `read()`/`next()` が返す値の sym 変数。その読み取りイベントが
   binding でどの spec symbol(`N`, `X_i` 等)に bind されたかを辿る。
2. **`it{n}`(反復変数)→ spec repeat index symbol**
   `for`/`while` の反復変数。そのループの trip が spec `Repeat` の
   index(`I`, `J` 等)に対応するかを `TripCheck` で検証済みのものに限る。

## join key の候補と問題点

### 候補 A: `ir_span` + 動的 occurrence

`SymbolBinding` は `event: EventId` と `ir_span: SourceSpan` を持つ。
ac-resource が各 `fresh_sym_var`/`fresh_iter_var` に「採番時の命令の
span」と「同一 span での何回目の採番か」を記録すれば、binding の
`ir_span` と occurrence で join できる。

- 問題: `for _ in 0..n { read() }` のように**同一命令が動的に N 回**
  実行される場合、trace 側は N 個の別 `EventId`(異なる spec index
  `X_0..X_{n-1}` に bind)を持つが、ac-resource はループを 1 回の
  symbolic 実行で処理し sym を 1 個だけ採番する。occurrence join は
  ループ内読み取りで成立しない。
- → ループ内の sym は「spec 側では index 付き family(`X_i`)」として
  表す必要があり、scalar symbol への 1:1 写像では足りない。

### 候補 B: 式レベルの spec 変数直接参照

より本質的な設計: ac-resource の interpreter が入力読み取り命令を
実行する際、**binding 済みの spec identity を値に刻む**。
具体的には `analyze_program` に `Option<&BindingReport>` を渡し、
「この命令 span が bind した spec symbol/index family」を
`AbsValue::Scalar.expr` の `Var` 葉として使う。すると bound 式の
変数名が最初から `N`/`X_i` になり、`variables` が spec symbol 集合
そのものになる。

- 問題: binding は動的 event 駆動で、resource は命令駆動。
  同一命令が異なる spec index family に bind される経路
  (ネスト repeat、条件分岐での arm 選択)では 1 命令 → 複数 spec
  identity があり得る。`conditional: true` の binding は
  「仮定つき」として区別する必要がある。
- ループ命令は trip が `Exact` 検証された場合のみ index family を
  採用し、`Unverified`/`NotARepeat` は sym のまま残す(正直な
  未検証を維持)。

### 候補 C: 事後 join(現実的な第 1 歩)

ac-resource 側を変えず、report 段階で `BoundResult` の各変数について
「この sym がどの命令から来たか」の provenance を別途記録
(`fresh_sym_var` に origin span を持たせる小変更)し、binding の
`ir_span` 集合と照合して「一意に spec symbol family に写像できる
変数」だけを `spec_correlated` メタデータとして付与する。
`useful_ver` の定義を「variables 全てが spec_correlated」に
更新すれば、曖昧な変数を含む式は引き続き落ちる。

- メリット: ac-resource の解釈本体を変えない。provenance 記録は
  `sym{n}`/`it{n}` の mint 地点への span 引数追加で済む。
- デメリット: ループ内動的読み取り(候補 A の問題)は span が
  一致しても family index の対応が取れないため、`X_i` family として
  しか相関できない。family 相関を `useful_ver` で認めるかは
  AC-19 の解釈次第(index 付き symbol は「spec に存在する」ので
  認めるのが自然だが、index の範囲保証が別途要る)。

## 推奨フェーズ

1. **P1(計測)**: `fresh_sym_var`/`fresh_iter_var` に origin span を
   記録し、`SymbolicBound` の変数→span の対応を report に載せる。
   summarize で「span が binding の ir_span と一致する変数の割合」
   を計測し、相関可能な上限を把握する。
2. **P2(写像)**: binding の spec symbol/index family を使い、
   一意に定まる変数へ `spec_symbol` を付与。`conditional`/`Unverified`
   trip は相関しない。
3. **P3(ゲート)**: summarize の `useful_ver` を
   「variables 全て spec_correlated」へ更新し、driver コーパスで
   before/after を計測。

## 未決事項

- `X_i` の様な index family を `useful_ver` が認めるか(AC-19 本文の
  「spec correlation」の解釈確認が必要かもしれない)。
- conditional binding(`conditional: true`)由来の sym を相関対象に
  含めるか。保守的には含めない。
- ext/proconio(RA2-6d)が `failed` のままなら、std 28 task のみが
  RA2-6b の効果測定対象になる。

## 参照

- `crates/ac/src/source_analysis.rs` `analyze_problem`
- `crates/ac-binding/src/bind.rs` `SymbolBinding` / `BindingReport`
- `crates/ac-resource/src/state.rs` `fresh_sym_var` / `fresh_iter_var`
- `crates/ac-analysis/src/result.rs` `SymbolicBound`
- `.tmp/ra2-eval/analysis/summarize-289.py` `useful_ver` / `spec_corr`

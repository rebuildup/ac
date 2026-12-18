# ADR-0014: 対数コスト式の導入 — SExpr 拡張と ac-max 語彙の整合

- Status: Proposed(2026-12-02、実装は Issue #395 / AC-19 系統で継続)
- Date: 2026-12-02

## Context

AC-19 の厳密な有用上界ゲートに向け、コンテナ操作のコストモデ
ルを整備する。現状 `ac-resource` の `charge_length_call` は
全コンテナ操作を `per_element × len` の線形課金でモデル化し、
`library.rs` の `linear_collection_ops` が BinaryHeap を
8 steps/要素、`into_sorted_vec` を 64 steps/要素などの保守的
ピンで固定している。これは O(log n) の実コストを線形で上から
抑える健全な近似だが、`N log N` 型の参照上界と比較したときに
次数が合わず、有用判定を逃す原因になっている。

正本の設計書
(`docs/requirements/static-resource-analysis-design-v0.2.1.md`)
は既に対数を要求している。

- §334: コスト式は型付き AST とし、「対数、指数、階乗、条件
  付き式、漸化式は必要に応じて追加する」と明記。
- §364: `while i < n { i *= 2; }` の対数上界導出の前提条件を
  規定(本 ADR の範囲外だが、対数項の先行利用例)。
- §374–376: `slice::binary_search`・`BTreeMap::get` 等に対数的
  モデルを要求。
- §112/§440–450: 漸近表記と評価例が `N*log₂M`、`Σ N_i log₂ N_i`、
  `sqrt` を含む式を前提とする。

一方、下流の `ac-max` は既に対数語彙を持つ
(`crates/ac-max/src/cost.rs`)。factor 文法は
`NUMBER | IDENT('^'INT)? | 'sqrt' '(' IDENT ')' |
'log2' '(' IDENT ')' | 'sum' '(' IDENT ',' expr ')'` で、
因子の積を許すため `8*n*log2(n)` はそのまま parse できる。
制約は **log/sqrt の引数が裸の IDENT に限られる** こと。

`ac-resource` 側の `SExpr`
(`crates/ac-resource/src/sexpr.rs`)には現状 `Const / Var /
Add / Sub / Mul / DivFloor / Sum / NonNeg / Unknown` しかなく、
対数項を表現できない。`render()` が正準テキストを生成し
`ac_analysis::SymbolicBound.expression` へ渡すテキスト境界
なので、render 形式が ac-max 文法に適合することが要件になる。

## Decision

**`SExpr` に `Log2` 項を追加し、引数を `Var` または `Const`
に制限した上で、対数的計算量を持つコンテナ操作へ
`per_element × len × log2(len)` 形の課金を導入する。**

1. **式体系**: `SExpr::Log2(Box<SExpr>)` を追加する。構築時に
   引数が `Var`/`Const` であることを要求し、複合式を引数に
   取る `Log2` は作らない。これにより `render()` が常に
   `log2(<ident>)` または `log2(<const>)` を出力し、ac-max
   の既存文法で parse 可能な形に限定される。ac-max 側の文法
   拡張は行わない。
2. **区間評価**: `log2` は単調増加なので、`Log2` の値区間は
   `[log2(lo'), log2(hi)]`(外向き丸め)。`lo'` は
   `max(lo, 1)` とし、`hi == 0` の場合は積の因数として 0 を
   返す(`n * log2(n)` は n=0 で 0 とみなす)。`lo < 1` を含む
   領域では `log2` の真の下界が負になり得るため、負の対数値を
   上界へ持ち込まないよう lo 側は 1 に切り上げる。
3. **課金モデル**: `library.rs` に対数課金ヘルパ(仮称
   `charge_log_length_call`)を追加し、`steps`/`iters` へ
   `per_element × len_expr × Log2(len_expr)` を加算する。
   適用対象は標準ライブラリの計算量契約が O(log n) と明示さ
   れる操作に限定する: `BinaryHeap::push`/`pop`/`peek` 系、
   `BTreeMap`/`BTreeSet` の `get`/`insert`/`remove` 系など。
   `sort`/`binary_search` 等の既存ピン(64 steps/要素)は
   契約上の定数が不明なため本 ADR では据え置き、別途精緻化
   する。
4. **場当たり回避**: BinaryHeap 固有の特別扱いはしない。
   「1 操作あたり O(log n)」という計算量契約を持つ操作すべて
   が同じ `Log2` 課金を共有し、コストモデル側は操作名では
   なく契約クラスで分岐する。
5. **drain ループとの関係**: `while let Some(x) = h.pop()` 型の
   BinaryHeap drain は、総 pop 数 ≤ 総 push 数という償却会計が
   別途必要なため、本 ADR の範囲では `is_drain_next_path` の
   対象を拡張しない(現状どおり unbounded/unknown として正直
   に報告する)。償却会計は後続 Issue で扱う。

### 検討した代替案

- **線形課金の据え置き**: 健全だが次数が合わず、AC-19 の有用
  上界として `N log N` 型の参照解と比較不能。不採用。
- **ac-max 文法を `log2(expr)` に拡張**: 表現力は上がるが、
  parser・項構造・両クレートの整合コストが大きく、現時点で
  必要な `log2(IDENT)` 形は既存文法で足りる。将来複合引数が
  必要になった時点で別 ADR として再検討する。
- **BinaryHeap 専用の定数チューニング**: 制約に反する場当たり
  近似であり、他コンテナとの一貫性も失う。不採用。

## Consequences

- `SExpr` に `Log2` が加わり、`eval`/`simplify`/`subst`/
  `render`/`node_count` 等の全トラバーサルを更新する必要が
  ある。
- 数値評価は外向き丸めを維持し、`log2` の近似値を証明用の
  切捨て上界に使わない(設計書 §442 と同じ原則)。
- AC-19 固定コーパスでは BinaryHeap/BTree 系タスクの式が
  `n log n` 型へ精緻化され、有用判定の改善が期待される。
  ただし drain ループ・償却会計が未対応の領域は引き続き
  unknown/unbounded を返す。
- `SymbolicBound.expression` のテキスト契約は `log2(<ident>)`
  形に限定される。将来これを超える対数式が必要になった場合は
  ac-max 側の拡張とセットで再設計する。

# RA2: イテレータ消費の意味モデル(Issue #382 / driver-382)

#382 の実装と固定コーパス再測定の記録。collect 固有の型名特例
(`Map<Range, Closure>` 判定)を廃し、イテレータ鎖の評価・入力消費・
反復・副作用を合成的に扱う `IterSem` モデルへ置き換えた。

## 設計

- `crates/ac-binding/src/itersem.rs`: `IterSem` は1つのイテレータ値の
  消費要約。`drain_fx`(要素ごとの効果: `Consume`/`Closure`/`Opaque`)・
  `drain_count`(全 drain のソース要素数)・`yield_exact`・
  `pull_transparent`・`infinite`・`unmodeled_inner` を持つ。
- lazy adapter 構築子(`map`/`filter`/`take`/`skip_while`/…)は
  `IterSem::adapt` で構造的に合成。`filter` 等は yield 数が source 数と
  一致しないため `yield_exact=false`・`pull_transparent=false` に落とす。
- drain 終端(`sum`/`for_each`/`fold`/`reduce`/`collect`/`collect_vec`/
  `sorted`/`from_iter`/`Vec::extend`/`next` pull 等)は同一サマリを
  `iter_drain`/`iter_pull` が解釈。要素数既知・非早期終了なら
  `Repeat` を合成し、そうでなければ効果の有無に応じて純粋または
  `Opaque` に退化する。モデル外(`zip`/`chain`/`flat_map`/`flatten`/
  itertools combinatorial)は legacy contract 経路へ defer する。
- クロージャは `<parent>::{call,call_mut,call_once}` シムを解釈して
  要素ごとの効果を得る。**同名シムが複数あり効果が食い違う場合は
  真に曖昧なので `Unmodelable` とし、先頭マッチで推測しない**
  (charon は同一親関数内の全クロージャを `::<parent>::Closure` と
  名付けるため、`fn f() { a.filter(..).map(..) }` の2つは区別不能)。

## 契約テスト(証拠)

`crates/ac-binding/tests/binding.rs` に3件追加(フィクスチャは
pin 済み charon で生成、`.llbc` は既存 fixture と byte 一致を確認):

- `sum_over_map_reads_binds_per_element`: `(0..n).map(|_| read()).sum()`
  が要素ごとの read を `Repeat` で束縛。
- `for_each_terminal_closure_binds_reads`: `for_each` 終端の
  クロージャ read を束縛。
- `filter_chain_stays_opaque_without_phantom_repeat`: 途中に `filter`
  を含む非 yield-exact 鎖は repeat を捏造せず `may_read` Opaque に
  留まる(旧来の `Map<Range,_>` 特例では検出できなかった経路)。

純粋計算経路の退行なし: `pure_collect_map_gains_no_phantom_repeat`
等の既存テストは全て維持。`mise run check` 全緑。

## driver-382 再測定(driver-382-base 対比)

同一ハーネス・同一 40 タスクで `results/driver-382` を採取し、
`analysis/summarize-382.py`(`summarize-361.py` 派生、旧側を
driver-382-base に差し替え)で比較。

| 指標 | driver-382-base | driver-382 |
| --- | --- | --- |
| useful_incl(全40) | 16 | 16 |
| useful_ver(変数なし) | 0 | 0 |
| useful_corr(spec照合済) | 12 | 12 |
| C/D gate useful_incl | 10/20 | 10/20 |
| binding status=matched | 35 | 33 |
| binding status=partial | 5 | 7 |

有用上界は不変。差分は2件の `matched → partial` のみで、いずれも
**旧経路がクロージャ本体を検査せず Pure と断じていた箇所を、意味
モデルが正直に Opaque へ落としたもの**:

- `abc479_d`: `qs.iter().copied().map(|(s,t)| {…区間最近傍の計算…})
  .collect_vec()`。map クロージャ内の `RangeMinSegtree::get`/`range_min`
  等が未契約呼び出しを含み、要素ごとの効果を `Unmodelable` と判定。
- `abc483_e`: `vecs.iter().map(|(_,row)| row.len()).max()` 等。`hvec`
  内に多数のクロージャがあり同名シムが曖昧 → `Unmodelable`。

どちらも実際には純粋計算だが、モデルは「未検証の呼び出しが入力を
読み得る」ことを排除できないため `may_read` Opaque を出す。これは
#382 の要求(副作用を正しく扱う・推測しない)に沿った保守側の後退で
あり、`useful_*` 指標を悪化させていない。

## AC-19 ギャップ分類(本測定時点)

- **意味結合は成立**: 標準 iterator 消費(`map`/`filter`/`sum`/
  `for_each`/`collect` 系)は型名推測なしに問題制約へ結合可能。
  `(0..n)` 起点で要素数既知の鎖は `Repeat` を合成する。
- **残ギャップ**:
  1. 同一親関数内の複数クロージャは def-path で区別不能(#371 の
     closure-dispatch と同根)。区別には値の生成サイト provenance が
     必要。
  2. クロージャ内の未契約外部呼び出しは一律 `may_read` Opaque になり、
     純粋でも partial に落ちる。callee summary(#371 系)の拡充が次の
     レバー。
  3. `zip`/`chain`/`flat_map`/`flatten`・itertools combinatorial は
     モデル外のまま legacy 経路へ defer。
- useful_ver > 0 は中間実証であり AC-19 達成条件ではない(本測定では
  baseline と同じ 0/40)。

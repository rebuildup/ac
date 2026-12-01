# RA2-6 収束記録: spec 相関・binding・ext 群の最終計測と §12.4 評価

#289 RA2-6a〜6d の収束記録。同一コーパス(E1 標本 40 問)・同一ドライバ系で
driver-257 → driver-327 まで再測定し、AC-19 の「入力由来の明示」を
span 相関として実装・計測した結果と、残存差分の構造的分類、
§12.4 に基づく断片評価を正本化する。

## 最終計測(driver-327)

| 指標 | driver-257 | driver-327 |
| --- | --- | --- |
| binding mismatch | 32 件 | **0 件 / 40 task** |
| trip `exact` | — | 35+ task で検証、unverified はデータ依存のみ |
| `useful_incl` | 16/40 | 16/40 |
| `useful_corr`(spec_corr=verified) | 0(基盤なし) | **9/40** |
| C/D gate `useful_incl` | — | 10/20(閾値 50% ちょうど) |
| C/D gate `useful_corr` | — | 4/20(閾値未達) |
| 変数 span 一致率 | 0%(記録機構なし) | 154/266(58%) |

`useful_corr` = `useful_incl` かつ bound 内の全 `sym*`/`it*` 変数の
記録 origin span が consume event の `entry_call_span` に一致。
AC-19 の「入力由来の明示」を、変数が spec の入力項へ span レベルで
join できることとして実装した(`summarize-289.py`)。

## 実装した provenance 機構(PR 番号順)

- **#310** `entry_call_span`: consume event が「解釈対象関数内の最外側
  inline 呼出」の span を保持し、`SymbolBinding` へ伝播。
- **#311/#319** `value_origins`/`mem_origins`: store/load/呼出を通じた
  content origin 伝播。`ensure_scalar_var` が使用点ではなく導入命令に
  変数を anchor。
- **#315** affine trip: `*_with_overflow` intrinsic の `CheckedArith`
  契約で `n-1` 系の affine 形を復元し、spec count と厳密比較。
- **#316** ac-spec `mk_add`/`mk_mul` の literal dedup 欠陥を修正
  (`A_{N-1}` 系 count が `N` に化けていた)。
- **#317** unrolled scalar run + loop `trip_expr`: `S_1..S_k` の
  定数 trip を検証して feed。
- **#318** Choice discriminant の静的 arm 対応検証(#307)。
- **#321** `deref_value`: `Deref`/`DerefMut` shim 経由の place 伝播で
  phantom 変数を消去(260→246 変数)。
- **#322/#323** content-origin anchor + deref projection stripping:
  `Ref`/`Read`/projection で origin を referent へ継承。
- **#324** root-body consume の `entry_call_span` fallback:
  proconio `input!` 等の非 inline contract 読み取りが自身の span で
  anchor(ext task の corr が可能に)。
- **#325** iterator adapter の `IterRange` origin 伝播
  (`itertools::powerset` 等)。
- **#326** scalar 演算(`Unary`/`Binary`/`Cast`/`Project`)と
  `*_with_overflow` tuple の operand origin 継承。

## 残存差分の構造的分類(driver-327)

`useful_incl` 不成立の 24 task は全て `derivation: unknown` —
bound 自体が Unknown に退化する。内訳は一様:

- `cost_component`: 「opaque/解析不能な呼出またはループのコスト」
- `termination`: 「終了しない経路があり得る」
- `coverage`: 「trip bound が証明できないループを 1 回 symbolic 実行し
  効果を widen」

すなわち**データ依存ループの trip が証明できない**ことが唯一の
ブロッカーで、provenance(変数の由来)はもう効いていない。
具体例(abc486_c): `while let Some(&i) = idx.first()` は
`|idx|` = 「`'o'` の出現数」に依存し、`idx.insert` は条件付きで
実行されるため `|idx| ≤ |s|` の上界すら len_expr としては
構成されない(厳密式でなく上界が必要)。内側 `while j < n`
(`j += k`)は affine だが初期値 `i` が集合要素由来で未知。

これは AC-19/設計 §12.4 が想定する「根拠不足の上界は Unknown または
明示的な非有限上界へ退化」に合致する**正直な結果**であり、
bound を作るために健全性を犠牲にしない。

## AC-19 解釈の記録

- 「入力由来の明示」= 変数が spec 入力項へ join 可能であること、
  と解釈し `spec_corr=verified` で計測。`useful_ver`
  (`variables.is_empty()`)は入力由来 bound が本質的に変数を含む
  ため構造的に 0 であり、判定基準としては `useful_corr` が
  実質の後継指標。
- `useful_corr` 9/40 は「spec 相関検証済みの有用自動上界が
  実在する」ことの証拠。機械条件ゲート(C/D incl 10/20 = 50%)は
  ちょうど維持、corr 4/20 は未達。

## §12.4 評価と提案

RA2-6 の自動化要求(R1/R2)は**達成された範囲で維持**する:
std + 契約済み ext(proconio contract 行)の断片では、binding mismatch
0、spec 相関 verified の有用 bound 9 task を自動導出できた。

残存 24 task の `derivation: unknown` は以下の構造的クラスに
限定される:

1. **データ依存コレクション基数**(BTreeSet/HashMap サイズ、
   `'o'` 出現数等)— 厳密 len_expr はデータ依存で構成不能。
   上界としては「insert 呼出回数 ≤ 反復 trip」までは既存の
   `record_len_delta` 機構で到達可能だが、条件付き insert の
   場合は上界 len_expr(`≤ trip`)の新しい表現が必要。**将来の
   拡張候補**であり、今回の断片では未対応と明記する。
2. **非 affine / 副作用ガードの while ループ** — `first()`+`remove()`
   パターン、集合要素を初期値に取る内側ループ等。trip の上界が
   spec 項で書けないものは Unknown が正解。
3. **proconio 内部 opaque read** — `partial` status で正直に報告済み。
   W2(#146)の reader 置換を前倒しする必要はなく、必要になれば
   contract 行を逐次追加する方が §12.4 の「対応断片の縮小」に
   沿う。

**提案(§12.4 P2′ 断片縮小)**: AC-19 の評価断片を
「spec が名付ける入力量で上界が書ける計算量」に限定し、
データ依存コレクション基数・非 affine ガードを持つ task は
safe partial result(Unknown + 根拠)として明示分類する。
これは自動化の放棄ではなく、上界が原理的に入力項で書けない
部分を正直に切り分ける縮小である。R7 未達の明記義務は
W1/W2 系統に継続して残る。

## 残課題(将来の拡張候補)

- 条件付き insert の上界 len_expr(`≤ enclosing trip`)—
  `DeltaAccum`/`record_len_delta` の上界モード。
- `while let Some = first()` パターンの集合反復 trip
  (= 反復開始時の len_expr 上界)。
- array 長式(`[T; n-1]`)の len mint 経路の origin 追跡
  (driver-327 で未達を確認)。
- proconio `input!` 内部の contract 行追加(opaque_reads 削減)。

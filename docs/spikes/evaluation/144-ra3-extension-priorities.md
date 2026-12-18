# RA3 拡張優先順位: E1/RA2 失敗分類からの写像と対応可否判定

#144(RA3: 償却・探索・再帰・メモリ・ライブラリ拡張と評価コーパス)の
最初の成果物。E1 棚卸し(#122)のリスクタグと RA2 実測(driver-352 /
PR #365 時点)の残存失敗を、RA3 の拡張領域へ写像し、各構造への
対応可否・優先順位・独立 release train の要否を記録する。

## 1. 入力証拠

### 1.1 E1 リスクタグ分布(40 問、#122 §4)

| タグ | 問数 | 概ねの内訳 |
| --- | --- | --- |
| opaque | 16 | proconio/外部 I/O、ac-library、mylib、itertools、std 残余コスト契約 |
| term | 12 | loop+break 構造、checked_mul 停止性、データ依存脱出 |
| cstr | 7 | 入力制約依存の上界(spec 側が主戦場) |
| ovf | 約 10 | 整数幅選択・境界近い総和・センチネル |
| hash | 6 | 期待コスト区分(§2.2 estimate 相当) |
| worst | 5 | 参照解自体の最悪計算量が非実用的 |
| order | 4 | 反復順・ソート安定性への依存 |
| amort | 4 | 償却計算量・stale エントリ(ヒープ遅延削除等) |
| proto | 3 | 出力プロトコル特殊形 |
| recur | 2 | 再帰深度・スタック |
| mem | 1 | dp 表の MLE 境界(abc486_d: 約 288MB) |

### 1.2 RA2 実測(driver-352)

- binding mismatches 0/40、matched 25/40、partial 15。
- `useful_incl` 16/40、`useful_corr` 12/40、C/D corr gate (7,20)。
- 残存未検証変数は 3 系統に分類済み(#143 記録):
  (a) iterator payload 経由の内部可変性(Deref store の wild 判定)、
  (b) データ依存量(partition_point・再帰・pi・while-let・`.len()` 値)、
  (c) set/map cardinality は #360/#364 で大部分を解消済み。

## 2. 拡張領域ごとの対応可否判定

#144 の 5 領域 + コーパス要件について、E1 の ×/△ 構造を個別に判定する。

### 2.1 ライブラリモデル(opaque 16 問が主対象)

内訳を 4 系統に分解する。

| 系統 | 該当問題 | 判定 | 根拠 |
| --- | --- | --- | --- |
| proconio/外部 I/O 経路 | 479b, 484d ほか ext partial 群 | **対応可・最大レバー** | binding+model 失敗 7 問の主因。`input!` 消費契約を std 経路と同じ entry_call_span 意味論で結べば matched/useful を直接押し上げる。ac-binding 側の仕事が中心 |
| ac-library 契約 | 478e(acl_scc), 479d(RangeMinSegtree) | 対応可・中規模 | §13 の「版固定・根拠追跡・契約テスト」要件に従い API 表を pin。SCC は縮約順序仮定(order)も必要で複雑 |
| mylib 契約 | 482e(tree_diameter), 484e(FenwickTreeSparseMultiset), 486e 関連 | 対応可・中規模 | ユーザークレート関数のコスト契約。mylib は参照ソース内で版固定可能 |
| itertools/残余 std | 479c(powerset), 483e, 483c/486c の BTreeSet/BinaryHeap | 一部対応可 | powerset は worst 経路(§2.4)、ヒープ stale は §2.2 償却へ |

### 2.2 償却(償却計算量・stale エントリ)

| 問題 | 見通し | 構造 | 判定 |
| --- | --- | --- | --- |
| abc483_c | △ | 候補別遅延 BinaryHeap、stale エントリを pop で読み飛ばし | **対応可・中規模**。「総 pop 回数 ≤ 総 push 回数」の償却論法をコスト契約パターンとして実装すれば trip/費用ともに入力導出式になる |
| abc477_d | △ | amort+hash+worst 併存 | 償却だけでは worst/hash が残る。複合のため優先度は中位 |
| abc477_e | △ | opaque+term+amort | ライブラリモデル(term)が先。償却は副次 |
| abc486_c | ○ | 貪欲除去の償却 | 既に ○。モデル化すれば corr 改善の余地 |

### 2.3 メモリ(空間計算量・MLE 境界)

| 問題 | 見通し | 判定 |
| --- | --- | --- |
| abc486_d | ○ | **対応可・小中規模**。`AllocInfo.peak_bytes` 基盤は既存。dp 表 `(N+1)×N×usize` の割当サイズを式化し、MLE 境界(実際に確保されるか)を条件付き経路で扱う。E1 では ○ だが RA2 resource 段のメモリ挙動は未検証のため実測確認が先 |

### 2.4 探索・再帰

| 問題 | 見通し | 構造 | 判定 |
| --- | --- | --- | --- |
| abc479_e | × | 木の重心+辺 HashMap+根付き木 DP、`rec` 再帰深さ N=2e5 | **条件付き対応**。再帰まとめ(summarization)の深化で深さ上界をモデル化する余地はあるが、大規模。スタック深さは MLE 的性質で「実行時に積まれるか」は条件付き経路の守備範囲 |
| abc485_e | × | `sub` が全単純パスを再帰列挙、訪問集合で停止 | **見送り(正直な分類)**。指数的列挙を有界化しない。worst/unbounded として estimate・条件付き経路に落とすのが設計 §「厳密経路と条件付き経路の両方を維持」に整合。無理に exact を狙わない |
| abc480_e | × | `checked_mul` による数学的停止性の三重ループ | **見送り寄り**。単調性+オーバーフロー停止は非線形で、term 拡張でも厳密には届かない見込み。estimate 経路の材料として記録 |

### 2.5 総和制約コーパス(D-6 / AC-17)

「T 個の要素・ΣN_i≤S」型の総和制約を持つ**実問題**が E1 標本に欠落。
これは解析器ではなくコーパス選定の作業:

- 対象: paruma/mutekichi/mapapt 各参照ソース内で、入力制約が総和型の
  B/C/D 問を棚卸しし、解答が存在するものを corpus-map に追加する。
- 併せて spec 側(§8.3/§8.4)の総和制約抽出が実問題文で機能するかを
  ac-spec の計測対象に加える。
- 人間判断は不要(コーパス追加は gitignore 領域の評価資産だが、
  選定根拠は本書と #144 に記録する)。

## 3. 優先順位(提案)

効果(解放される問題数)× 実現性で並べる。

1. **proconio/外部 I/O 経路の binding モデル** — ext 系 binding+model
   失敗 7 問を直接解放。RA2 の `matched`/`useful_*` ゲートを最も効率よく
   動かす。ac-binding の仕事であり RA3 の「ライブラリモデル」に含める。
2. **ac-library/mylib コスト契約基盤** — §13 要件(版固定・根拠追跡・
   契約テスト)を満たす契約レジストリを先に作り、acl_scc /
   RangeMinSegtree / FenwickTree / tree_diameter を順次 pin。
   opaque 16 問の大半を削る本命。
3. **償却ヒープ(stale エントリ)モデル** — 483c を核に 4 問。償却論法を
   コスト契約パターン化する設計が必要。
4. **空間計算量モデル** — 486d。`peak_bytes` 基盤の上に構築、小中規模。
5. **総和制約コーパス選定+計測** — D-6 解消。解析器非依存で並行可能。
6. **再帰深度モデル(範囲限定)** — 479e のみを対象に深さ上界を検討。
   485e/480e は見送り判定を維持。

## 4. 独立 release train の要否

#144 制約「プログラムコードは本ライン独立の release train でのみ
実装する」に従い、RA3 のプロダクトコードは `release-0-4-0` には
載せない。RA3 は RA2(driver-352)の結果を入力とするため、train は
`release-0-4-0` HEAD からの積み上げが自然。初回の RA3 実装
チケット着手時に `release-0-5-0` 系のブランチを切る(命名は
既存 `release-<major>-<minor>-<patch>` 規約に従う)。それまでは
本書のような計画・評価文書のみを release-0-4-0 に記録する。

## 5. 次アクション候補

- #144 に優先順位(§3)をコメントとして転記し、最初の実装チケットを
  切る(proconio I/O 経路 or ライブラリ契約レジストリ)。
- 総和制約コーパス選定は参照ソースの棚卸しから開始可能。
- RA2 側の残件(AC-19 semantics 判定・#292 tag・release→main)は
  人間判断案件として継続して #143 に記録済み。

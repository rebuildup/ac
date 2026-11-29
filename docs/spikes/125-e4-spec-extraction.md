# E4: 問題文 → Problem Spec 抽出の比較評価

Issue #125 / 親 Issue #117 / 設計書 `docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.1 E4・§12.3・§12.4 の成果物。E1(#122)で固定した標本(ABC477〜486 B/C/D/E、40 問)を使い、問題文から Problem Spec のスキーマと主制約をどこまで自動抽出できるかを、決定的な層 1/2 と補助層 3 を分離した形で評価した。

## 1. 目的とゲート

- 暫定ゲート(§12.1 E4): **40 問中 70% 以上(≥28 問)で、スキーマ + 主制約の完全自動抽出**、かつ **誤確定事実(原文と矛盾する fact)ゼロ**。
- 層 3(AI 補助)は決定的成功に計上しない。本 spike では層 3 を実装せず、層 1/2 の到達範囲と層 3 へ送るべき残件を分類することを目的とした。

## 2. 方法

### 2.1 標本とパイプライン

- 標本: E1 と同一の 40 問(`abc477_b`〜`abc486_e`)。学習用 20 問(abc477〜481)と評価用 20 問(abc482〜486)の区別は E1 の固定を踏襲。
- 層 1(構造抽出): 問題ページ HTML → セクション(問題文/制約/入力/出力/サンプル)・言語(ja 優先)・`<pre>` ブロック・時限/メモリを持つ canonical dump(`.txt`)。実装はスクラッチ crate `.tmp/e4/extract`(git 管理外)。
- 層 2(決定的制約抽出): dump → fact JSON。TeX/記号の ASCII 正規化、注釈括弧 `(1<=i<=N)` の scope 分離、比較鎖・日本語境界表現・構造述語・文字列宣言・総出量を規則で処理。**解釈できない行は推測せず `unparsed_*` に残す**(保守側フォールバック)。
- 層 3: 未実装。`unparsed_*` と問題文化の意味記述(例: 「良い数列」の定義、グラフの形状記述)が対象。

### 2.2 参照 DSL(独立スキーマ)

ac-test のパーサは参照に使わず、本評価用に fact モデルを独立に定義した。各 fact は `k`(種類)を持ち、provenance は現状 `raw`/`scope` のみ(原文スパンの厳密な位置は未実装、§6 参照)。

| fact | 内容 |
|---|---|
| `limit` | time/memory 制限値 |
| `repeat` | `T 個のテストケース` 等の繰返し変数 |
| `repeat_body` / `body` | `query_i`/`case_i` の繰返し本体。body 内を再帰的に fact 化 |
| `scalar` / `arr` | スキーマ要素。`arr` は `len`(末尾 index 式)、`lo_index`(既定 1)、`elem`(int/string)、`group`(タプル列の対応)を持つ。要素数は `len - lo_index + 1` |
| `bound` / `strlen` | `lo/hi` + strict フラグ + `scope`(index 範囲注釈)。`|S|` は `strlen` |
| `compare` / `neq` / `eq` | var-var・式-var の関係(鎖の中間関係も忠実に保持) |
| `aggregate` | `総和`/`sum`/`prod` + target + op + rhs + scope(cases) |
| `struct` | tree / connected / distinct / pairwise_distinct / min_distinct_values / monotonic_chain / even / odd / perm / sorted / coprime / no_three_collinear / unique_solution / choice_input 等 |
| `domain` | `t_i in {0,1}` 等の値域 |
| `type` / `string_decl` | 文字列型・長さ・alphabet 宣言 |
| `output` | 出力形式の証拠行 |

## 3. 既存 ac-test / ac-algorithm 制約解析との差分

`crates/ac-algorithm/src/generate/spec.rs`(GenSpec)と `crates/ac/src/casegen.rs` は、テストケース**生成**のために問題文の入力形式・制約行を読む。E4 の参照 DSL との差分:

- 既存側は Level-1 部分集合のみ: 整数スカラーと 1 次元整数配列。**文字列・タプル/レコード・クエリ本体・choice 入力・総和・構造述語(tree/distinct 等)・index scope は対象外**で、1 行でも解釈不能なら spec 全体を `Unsupported` で棄却する(generation skip)。
- E4 側は fact 単位で寛容に拾い、解釈不能行は `unparsed` に局所化する(全体棄却しない)。目的が「生成」ではなく「仕様の機械可読化と後続解析への供給」のため、失敗粒度が異なる。
- 共通の課題: `\frac{N(N+1)}{2}`、`min(H*W, 3*10^5)`、`X_i,X_{i+1}` 添字、空白を含む `u _ i` 表記、choice 判別行はどちらの実装にも難所。E4 では `frac{...}`/`min(...)` を式文字列として保持し、`u _ i` は `u_i` に正規化して解決した。

## 4. 結果

### 4.1 完全抽出率(暫定ゲート)

**36/40 問(90%)** でスキーマ + 主制約を完全自動抽出。暫定ゲート ≥70%(28 問)を達成。

不完全だった 4 問:

| 問題 | 不足 | 分類(§12.4/§12.3) |
|---|---|---|
| abc477_d | choice クエリ本体 `1 X` / `2 C` が body fact 化できず | FORMAT-PARTIAL(判別子つき選択肢) |
| abc482_c | 同上 `1 u d` / `2 l r` | FORMAT-PARTIAL |
| abc479_e | `N は …を満たす奇数` の範囲部は取れたが `odd` 事実が未出力(複合行で parity が吸収された) | CONSTRAINT-COMPOUND(範囲+性質の複合文) |
| abc486_b | 「i 回目の選手交代の時点で…出場中/出場していない」という状態条件 1 行が未解釈 | CONSTRAINT-SEMANTIC(動的状態の自然言語条件) |

### 4.2 誤確定事実(ハードゲート)

**最終出力で 0 件**。監査方法: 全 40 問の全 fact(465 件)を問題文の制約節と 1 行ずつ照合する手動レビューを実施。レビューで見つかった誤りは全て修正済みで、修正前に観測された欠陥クラス:

- 添字注釈 `(1<=i<=N)` が制約行で除去されず、`lhs:"N (1"` のような壊れた compare/bound を生成 → `strip_annotations` を鎖分割の前段に追加。
- `A_1 A_2 ... A_N` の配列長が先頭 index 誤り(`X_N` 等)→ 末尾 token の index 式を `len`、先頭を `lo_index` とする規約に修正。
- 空白入り下付き `u _ i`・`t _ i` が var と認識されず、鎖の向きを誤読した bound を生成 → `X _ Y` → `X_Y` 正規化を追加。
- `\frac{N(N+1)}{2}` の `{}` が式文字集合外で末尾 `2` だけが残り `R <= 2` という誤 bound を生成 → 式文字集合に `{}` を追加。
- 文字列でない変数への `type:string` 誤爆(散文中の言及)→ 文字列宣言は制約節の `…は…文字列` パターンのみに限定。
- `値は 2 種類以上`/`A_i は相異なる` の target が単一文字 base を落として `?` になっていた → フィルタ修正。

これらは全て「解釈不能なら fact を出さない」保守側に倒す修正であり、修正後は未解釈行が `unparsed` に残ることを確認した(制約行の未解釈は 40 問中 1 行のみ: abc486_b の状態条件)。

### 4.3 fact 種別ごとの精度・再現率(手動監査ベース)

| 種別 | 出力数 | 精度 | 再現率の観察 |
|---|---|---|---|
| limit | 80 | 1.00 | 40/40 全問 |
| scalar / arr(スキーマ) | 145 | 1.00 | 40/40(選択肢本体を除く)。len/lo_index/elem/group を検証済み |
| bound / strlen | 163 | 1.00 | 比較・日本語境界の全行を捕捉。鎖から派生する逆向き bound(var=N lo=X_i 等)は真のが冗長事実として残る |
| compare / neq / eq / domain | 9 | 1.00 | var-var 関係・`!=`・`{0,1}` を捕捉 |
| aggregate | 3 | 1.00 | `N の総和`(scope=cases)を 481_e/486_e で捕捉 |
| struct | 14 | 1.00 | GT 16 件中 14 件。未捕捉は odd(479_e)と、choice 本体に付随する型情報 |
| type / string_decl | 27 | 1.00 | 文字列変数・長さ・alphabet を検証済み |
| output / repeat / repeat_body / body | 24 | 1.00 | 出力形式は証拠行レベル |

再現率の実質的な欠落は struct の odd 1 件と choice 本体のスキーマ詳細のみ。問題文(### 問題文)中の意味記述 — 良い数列の定義(480_e)、グラフ形状の記述(477_e の車輪グラフ等)、動的状態条件(486_b)— は層 2 の対象外であり、層 3(AI 補助)または人手確認へ送る境界とした。

### 4.4 失敗分類(§12.4 準拠)

| 分類 | 件数 | 内容 |
|---|---|---|
| FORMAT-PARTIAL | 2 問 | choice 判別子行(`1 u d` 等)を body fact 化できない |
| CONSTRAINT-COMPOUND | 1 問 | 範囲+性質の複合文で parity が脱落 |
| CONSTRAINT-SEMANTIC | 1 問 | 動的状態を述べる自然言語条件 |
| PROSE-SEMANTICS(層外) | 複数問 | 問題文化の定義・グラフ形状記述。層 2 の責務外として層 3 候補 |

手動修正が必要な問題は 4/40(10%)。完全自動で spec を得られるのは 90%。

## 5. ac-test との差分まとめ(再掲・評価への示唆)

- ac-test の GenSpec は「生成できる Level-1 部分集合」しか読めず、40 問の多くは `Unsupported` で棄却される設計。E4 の fact モデルはその上位集合の情報を保持でき、GenSpec へは「fact → 生成可能部分集合への射影」として接続するのが自然(本 spike では未接続)。
- E4 で得た `arr.len`/`lo_index`/`group`、query body の入れ子構造は、GenSpec が現状持たない概念であり、casegen 側の拡張候補になる。

## 6. 既知の限界

- **provenance 不完全**: §4 の設計書 §「DSL は…provenance に原文位置・版・抽出方法・検証状態を付ける」に対し、現状 fact は `raw`/`scope` のみで厳密な原文スパンを持たない。検証状態(verified/assumed)の区別も未実装。層 3 接続前に要対応。
- **len の意味論**: `arr.len` は「末尾 index 式」であり要素数そのものではない(`len - lo_index + 1` が個数)。参照 DSL としては一貫しているが、消費側での誤読に注意。
- **式の正規化が未完全**: `frac{N(N+1)}2`、`min(H * W, 3 * 10^5)`、`2* 10^5` の空白揺れは意味を保持するが canonical 形ではない。数値式の等価判定には別の正規化層が必要。
- **EN 文の未検証**: 評価は ja 優先で実施。en セクションへの適用は同じ規則が効く設計だが、本 spike では未計測。
- **層 3 未実装**: `unparsed` 残件と問題文化の意味記述の AI 補助抽出は次段階。層 3 の出力は決定的成功に計上しない前提を維持する。

## 7. 判定

- 暫定ゲート「≥70% の完全自動抽出」: **達成(90%)**。
- 「誤確定事実ゼロ」: **達成(0 件)**。§12.4 の「誤確定事実が 1 件でもあれば該当規則を停止・修正」に従い、監査で見つかった規則欠陥は全て修正済み。
- 結論: E4 の暫定ゲートは **PASS**。ただし provenance・式正規化・層 3 境界は後続 Issue での対応が前提。

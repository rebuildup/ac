# RA1-1: Problem Spec DSL の正規化・検証(ac-spec クレート)

- Issue: rebuildup/ac#139(RA1-1、tracking #121)
- 設計書: `docs/requirements/static-resource-analysis-design-v0.2.1.md` §4(Problem Spec schema)・§12、ADR-0008/0009/0010
- 前提スパイク: `docs/spikes/evaluation/125-e4-spec-extraction.md`(E4 ファクトモデルと 90% 抽出率の根拠)
- 実装: `crates/ac-spec/`(ピュアライブラリ。OJ/CLI/TUI/DB/AI 依存なし、R9 境界)
- 評価コーパス: `.tmp/corpus/` の 40 問題(ABC477–486 の B–E、ja/en 両言語セクション)。HTML は atcoder.jp 公開問題文を descriptive UA で取得したもの(git 管理外)
- 評価ハーネス: `cargo run -p ac-spec --example extract_corpus -- [.tmp/corpus]`

## 0. 結論(先に)

- **`crates/ac-spec` を新設し、E4 のファクトモデルを製品 canonical 形へ昇格させた**。スキーマ・制約・出典 provenance(ソーススパン・バージョン・抽出方式・検証状態)を持つ `ac-spec/1` DSL、式の canonical 正規化層、決定的 layer 1/2 抽出器、`unparsed` 保守的フォールバックを実装した。
- **コーパス計測(40 問題 × ja/en)**: ja **39/40 complete(97.5%)**、en **38/40 complete(95.0%)**。E4 の ja 90% を上回り、en も正直に 95% と記録した(EN はやや低い。§5)。`validate_spec` のエラーは ja/en 合計 **0 件**。
- **誤確定ゼロを監査で確認**: prose 由来の `Assumed` ファクトを全件洗い出し、bare キーワード一致による誤爆(`Even("Thus")`、`Distinct("price")`、連結=concat の `Connected`、厳密単調の `Sorted` 昇順扱い等)を規則強化とサンプル節除外で排除した。修正後の `Assumed` エントリは合計 15 件で、全て原文と照合済み。
- **E4 の既知ギャップだった provenance スパンを実装した**。全ファクトが `SourceSpan`(canonical テキスト上の行・オフセット)と `FactProvenance`(ソース `VersionedRef`・抽出ルール ID・`ExtractionMethod::DeterministicRule`・`VerificationState`)を持つ。prose 由来ファクトは `Assumed` + `Assumption`(tier `InputDomain`)として区別される。
- **GenSpec 投影は設計のみ**(§7)。実装は後続 Work Unit。

## 1. スコープと非スコープ

対象(Issue #139 / ADR-0010):

- design §4 の canonical Problem Spec DSL(schema / constraints / facts + provenance)
- 式 canonical 正規化層(`frac{...}`・`min(...)`・空白・`\le`/`<=`・暗黙積の等価判定可能形)
- 決定的 layer 1(HTML→文書)/ layer 2(文書→Spec)の製品実装と保守的フォールバック
- EN セクションへの適用計測(ja 90% に対し en を正直に記録)
- ac-test GenSpec への投影の**設計**(実装は不要)
- E4 と同じ評価方式:ライブラリクレート + 40 問題コーパス

非スコープ:

- Layer-3(AI 補助)抽出。`ExtractionMethod::AssistedUnverified` は型として存在するが、本クレートは決定的経路のみを成功として扱う
- OJ からのフェッチ・CLI・TUI 統合
- f64 マージンの音響的 bound 化(ac-analysis の `Derivation::Empirical` 境界に従う)

## 2. クレート構成

| モジュール | 責務 |
|---|---|
| `expr` | canonical 式 AST `Expr`。`mk_add`/`mk_mul`/`mk_div`/`mk_pow`/`mk_minmax`/`mk_neg` コンストラクタが結合・定数畳み込み・`a/b*c` の再結合を正規化し、`Expr::key()` が等価判定用の決定的シリアライズを返す。`IntegerText` は ac-analysis の canonical text を再利用 |
| `spec` | DSL 本体。`ProblemSpec{schema_version="ac-spec/1", symbols, input: Schema, constraints, output, limits, unparsed, notes}`。`Constraint` = `Compare`/`And`/`Or`/`Implies`/`ForAll`/`Domain`/`GlobalPredicate`/`Unknown`。`PredicateKind` は `Tree`/`Connected`/`Distinct`/`Permutation`/`Sorted{order}`(strictness を `asc_strict` 等で保持)/`Coprime`/`SimpleGraph`/`NoMultiEdges`/`NoSelfLoops`/`Undirected`/`Directed`/`Odd`/`Even`/`PairwiseNe`/`MinDistinctValues`/`UniqueSolution`/`ChoiceInput`/`Custom{name}` |
| `document` | layer-1 文書モデル。セクション・`<pre>` ブロック・prose 行を `ContentLine` として保持し、全行に `SourceSpan` を付与 |
| `atcoder` | `parse_task_html`: AtCoder 問題ページ HTML → `StatementDocument` + `ResourceLimits`。E4 スパイク §2.1 のスクラッチ抽出を製品境界へ移植。`<annotation>` TeX の復元、ja/en 言語ブロック分離、時限制限パースを含む。ネットワークアクセスなし |
| `extract` | layer-2 決定的抽出 `extract_spec(doc, lang, limits)`。`norm_tex`(TeX コマンド・Unicode 演算子・EN 句→記号・空白 subscript `X _ i`→`X_i`・brace 畳み込み)→ 制約行ディスパッチ(注釈括弧剥がし→クエリスコープ→`ならば`/`if..then`→構造述語→パリティ→sumprod→domain→文字列宣言→pairwise `!=`→整数宣言→名前付き述語→テキスト境界→interval→strict chain→比較分解)→ prose スキャン(制約/入力/出力/**サンプル**節以外)→ `Abs`→`Len` 書き換え・文字列型解決・重複除去 |
| `validate` | `validate_spec`: スキーマ参照整合・式中変数と宣言シンボルの対応などの静的診断(`Severity::Error`/`Warning`) |

provenance は ac-analysis の契約型をそのまま参照する: `FactProvenance{source: VersionedRef, span: SourceSpan, extractor: VersionedRef, method: ExtractionMethod, verification: VerificationState}`。`VerificationState::Assumed` は `Assumption`(tier・state・depends_on・residuals)を内包し、ac-analysis の `AssumptionLedger` と接続可能。

## 3. 決定的フォールバック契約

- 解釈できない行は `spec.unparsed`(`UnparsedItem{section, text, span, stage, reason}`)へ原文保存され、**推測でファクト化しない**。
- `Constraint::Unknown` も同じく evidence 付きで保持される(「未解釈領域」を消さない)。
- `complete` 判定は `unparsed.is_empty()`。E4 の「schema + 主制約」 completeness と同じ定義を踏襲しつつ、今回は行単位の `unparsed` 計数で機械計測できる。
- prose スキャンが拾う構造ファクト(連結性・木・distinct・パリティ・ソート・文字列)は `Assumed` provenance に降格され、「ルールは決定的だが制約集合への束縛は解釈的」であることを型で表す。Layer-3 成果はこの経路を決して通らない。

## 4. 式 canonical 正規化

`Expr::parse` → `norm_tex` 前処理 → lexer/parser → `mk_*` 正規化の順で、以下を一意形へ畳む:

- `frac{a}{b}` / `\frac{a}{b}` / `a/b` → `Expr::Div`
- `min(...)`/`max(...)` → `Expr::Min`/`Expr::Max`(同種ネストは平坦化、引数は key 順ソート+重複除去)
- `a-b` → `Add(a, Neg(b))`、`-(-x)` 相殺、`-(a*b)` の `-1` 因数畳み込み
- `a*b/c` → `Div(Mul(a,b),c)` への再結合、`N(N+1)/2` と `frac{N(N+1)}{2}` の同一 canonical 形
- `X_i`/`X_{i,j}`/`X _ i` → `Expr::Var{base, indices}`(index は式として再帰パース)
- `|S_i|` は文字列宣言済み変数では `Expr::Len{unit:UnicodeScalar}` へ後処理で書き換え(宣言より前に現れる長さ境界も正しく `len` になる)
- 整数定数は `i128` で畳み、オーバーフロー時は展開形を保持(丸め・近似しない)

等価判定は `Expr::key()` の決定的文字列比較で行う(設計 §4.2 の「equivalence-decidable form」要件)。

## 5. コーパス計測結果

40 問題(ABC477–486 × B–E)× ja/en = 80 spec を `extract_corpus` で評価:

| 指標 | ja | en |
|---|---|---|
| complete 問題数 | 39/40 (97.5%) | 38/40 (95.0%) |
| unparsed 行 合計 | 3(両言語合算) | 同左 |
| `validate_spec` エラー | 0 | 0 |
| `Assumed` provenance エントリ | — | 合計 15(ja/en 通算) |

E4 スパイクの ja 90%(「schema + 主制約」ベースの手計測)を、行単位 `unparsed` の機械計測で上回った。EN は ja より 2.5pt 低い — 原因は英語の同値表現のバリエーション(`is an odd number`、`No two ... are collinear` の大文字始まり否定、`S_j if i: S_i!=..!=j` の略記など)で、いずれも誤確定ではなく保守的 `unparsed` に落ちている。

### 残る unparsed(3 行、全て意図的フォールバック)

| 問題 | 言語 | 行 | 理由 |
|---|---|---|---|
| abc480_b | en | `S_j if i: S_i!=..!=j` | `S_i != S_j (i≠j)` の別表記/省略形。主張は既に `S_i != S_j if i != j` 行で捕捉済み |
| abc486_b | ja/en | `i 回目の選手交代の時点で、背番号 X_i の選手は出場中であり、背番号 Y_i の選手は出場していない` / 英語同等文 | 「交代時点での出場状態」という手続き的状態制約。現行 DSL の静的 `Constraint` では忠実に表せず、推測を避けて `unparsed` へ |

### manual-correction rate

コーパス 80 spec の到達に**手修正ゼロ**。追跡指標は `unparsed` 件数・`Assumed` エントリ数・`validate_spec` 診断数として `extract_corpus` が毎回出力する(本稿時点: unparsed 3、Assumed 15、errors 0)。

## 6. 誤確定(misconfirmation)監査

ハードゲート「コーパス上で誤確定ファクトゼロ」に対し、`Assumed` を含む全 `GlobalPredicate` を原文照合した。監査で検出・修正した誤爆:

- **`Even("Thus")`/`Even("Here")`/`Even("Person")`**: prose 中の "even if"/"even in that case" を bare `\beven\b` が拾っていた → パリティ規則を `X is even`/`X_i は偶数` のコピュラ必須+主語が変数様(`plausible_var`)の場合に限定
- **`Distinct("price")`/`Distinct("there")`**: "three distinct kinds of toppings" を bare `distinct` が拾っていた → `all/pairwise/mutually distinct`・`are distinct`・`互いに異なる` 等の相互限定表現に限定。bare `異なる` も除外(「異なるようなもの」のような計数 prose を排除)
- **`Connected("N")`(abc480_d)**: 「`(A_1,...,A_i)` を連結する」は**文字列連結**でグラフ連結ではない → ja `連結`/en `connected` に同一行のグラフ語彙(グラフ/頂点/辺/graph/vertex/edge)を要求し、`連結成分`/`connected component` を除外
- **`Tree("There")`/`Tree("N")`**: ターゲット抽出が行内の無関係な識別子を拾っていた → `extract_graph_target` で述語キーワード隣接の主語のみ採用(「The given graph is a tree」の主語は無名なので `target: None` が正しい)
- **`Sorted{asc}`(abc486_e)**: 「狭義単調増加」(strictly increasing)を非厳密昇順として記録していた → `asc_strict`/`desc_strict` を追加し strictness を保存
- **サンプル節の混入**: prose スキャンが入出力例・サンプル解説の行(「連結成分」「the tree is split into...」)を読んでいた → `is_sample_section` で除外
- **重複ファクト**: 同一ファクトが問題文と制約節・複数ルールから重複 emit されていた → `dedupe_constraints` で `Verified` 優先の 1 件へ正規化

修正後の `Assumed` 15 エントリは全件原文照合済み(例: `Odd(N)`=「N is odd」、`Even(X_i)`=「X_i is even」、`Distinct(S)`=「names are distinct」、`Sorted{asc_strict}`=「edge weights are strictly increasing な歩道」、`string_type`/`string_alphabet_*`=文字列宣言)。

## 7. GenSpec 投影の設計(実装なし)

`ac-test` の GenSpec(生成可能な入力仕样)への投影は、`ProblemSpec` を「生成器が消費できる部分集合」へ写像する。設計上の対応:

| Spec 要素 | GenSpec 投影 | 条件 |
|---|---|---|
| `Schema::Scalar/Record/Repeat/Choice/Sequence/Line` | 入力レイアウト宣言(フィールド順・リピート回数・選択肢) | `verification` 不問。span は evidence として併記 |
| `Constraint::Compare`/`ForAll`/`And`/`Or` | 変数別の値域・相関制約。`ForAll` は index binder ごとの生成ループ条件へ | `lhs/rhs` の `Expr` を GenSpec 式へ再帰写像。`Expr::key()` で同値制約を dedupe |
| `Constraint::Domain` | 列挙値ドメイン | そのまま |
| `PredicateKind::Distinct/MinDistinctValues/PairwiseNe` | 重複禁止・種類数下限の生成フィルタ/構成的生成 | target が単一変数族のときのみ。`Custom`/未対応 kind は投影拒否 |
| `PredicateKind::Tree/Connected/Sorted/Coprime/…` | **投影しない**(GenSpec の生成部分集合外)。`notes` に「unsupported predicate」として記録 | 常に |
| `Constraint::GlobalPredicate{Custom}` | 投影しない。名前は evidence として保持 | 常に |
| `Constraint::Unknown`/`spec.unparsed` 非空 | **投影全体を拒否**または「その行を含む生成のみ手動レビュー必須」とする | conservative: 未解釈行がある spec は GenSpec を出さない方を既定とする |
| `VerificationState::Assumed` | 投影は可能だが、GenSpec 出力に `assumptions` として全 `Assumption` を転記し、消費側が `AssumptionLedger` で discharge 判定する | Tier 1/2/3 の eligibility は ac-analysis に委譲 |
| `ResourceLimits` | 生成器の試行上限・評価予算ヒント(生成そのものではない) | `time_raw`/`memory_raw` の原文も保持 |

投影器の正しさ条件:

1. **完全性ゲート**: `spec.is_complete()` かつ `constraints` に `Unknown` が無いこと。満たさない spec は `unparsed` を添えて拒否する(「読めなかった部分を黙って生成器に渡さない」)。
2. **provenance 継承**: 生成される各 GenSpec 制約は、由来する `Constraint` の `FactProvenance`(span・extraction rule)を evidence として保持する。人手修正が入った場合は `VerificationState` を `Assumed` へ降格し `Assumption` を起票する(E4 で欠けていた監査証跡)。
3. **等価判定**: 投影前に `Expr::key()` で制約を正規化 dedupe し、生成器側の重複制約を防ぐ。
4. **非決定性の排除**: 投影は純関数 `ProblemSpec → Result<GenSpec, ProjectionError>`。同一 spec からは常に同一 GenSpec(バイト一致)を出す。Layer-3 由来のファクトは `ExtractionMethod::AssistedUnverified` として型レベルで区別され、投影器は既定で拒否する。

## 8. 既知の限界(正直な記録)

- コーパスは ABC477–486 の 40 問題のみ。語彙の一般化(他コンテスト・他ジャンル)は未検証で、regex 規則は言い換えに脆い。
- `Assumed` prose ファクトは「原文にそう書いてある」ことの保証であり、制約集合への束縛が正しいかは人間/ledger の判断に委ねられる。
- `PredicateKind::Custom`・`Constraint::Unknown` は情報を失わないが、下流の機械処理からは opaque。
- `ResourceLimits` の f64 経由パースは raw 文字列を併記しており、表示・監査は raw を正とする。f64 マージンを音響的 bound として使うことは ac-analysis 側の `Derivation` 規則で禁止済み。
- `Expr::key()` は同値式の決定的比較であり、数学的等価の完全な決定手続きではない(結合・分配の限られた正規化のみ)。

## 9. 再現手順

```sh
# corpus HTML を .tmp/corpus/ に配置(ファイル名 <problem>.html、
# atcoder.jp の公開問題文を descriptive UA で取得)
cargo run -p ac-spec --example extract_corpus -- .tmp/corpus
```

`mise run check`(fmt + clippy `-D warnings` + workspace tests)はグリーン。

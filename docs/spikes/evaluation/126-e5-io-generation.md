# E5 スパイク: std-only I/O 生成と編集境界

- Issue: rebuildup/ac#126(親 #117、tracking #121)
- 設計書: `docs/requirements/static-resource-analysis-design-v0.2.1.md` §9(入出力コード生成・意味保存変換)、§12.1 E5、§12.3、§12.4、S0(§0・§6.2.0)
- 検証日: 2026-11-29
- プロトタイプ: `.tmp/e5/`(git 管理外。`gen.rs` / `edits.rs` は `rustc -O` 単一ファイル・外部クレートなし、`verify.sh` が検証ハーネス)。成果物コードは製品コードではない。

## 0. 結論(先に)

- **S0 を満たす生成経路を確認**: atcoder-kit 固定コミット `27c79d7f9dffd5fd382f019ae778d8a1097f37bd` の 3 標準テンプレート(contest.rs / abc.rs / line_input.rs)を reader 基盤として verbatim に継承し、`fn main` 以降だけをスキーマから生成する方式で、**外部依存ゼロ・`rustc --edition 2021` 単体コンパイル可能**な骨格を生成できた(16 ファイル全て成功、警告のみ)。
- **kit 互換は構造的に保証**: 生成ファイルは pinned テンプレートの `fn main` より前の部分と byte 一致する(diff 検査 3/3 PASS)。「生成物が kit の 3 標準経路で動く」ではなく「生成物の reader 部分が kit そのもの」なので、経路互換の齟齬は設計上発生しない。
- **R5 小フィクスチャで消費順・出力構造を確認**: 同一スキーマに対し token/scanner/line/proconio の全スタイルの probe が、同一入力で**同一 stdout(回答)・同一 stderr(束縛ダンプ=消費値と順序)**を出力した。手書き variant 11 件(改名・匿名式・直接出力・array 実体化/stream・bulk split)も全て同一 stdout。
- **編集境界は安全側に倒せる**: 編集計画の前提条件チェックを 15 ケースで検証し、stale hash・多重使用・副作用式・RefCell hazard・ループ内定義・I/O インターリーブ・行構造なし・空白含有トークン・消費順序逆転・非出力使用の **10 件の負例を全て理由付きで拒否**した。設計書 §9.3 の RefCell 例は `BorrowHazard` として再現・拒否できた。
- **正直な限界**: line スタイルは行構造を持つスキーマにのみ適用可能で、フラットなトークン列スキーマ(s1_vec)では生成自体を拒否した(仕様としては正しいが、行構造の自動推定は未実装)。stream 消費 variant は束縛を実体化しないため stderr ダンプでの消費順直接比較から外れた。proconio の `Usize1` 等マーカー変換・複数テストケース・非 ASCII 文字列トークンは未対応。facts(シンボル使用回数・スコープ・純粋性)の抽出は手作りで、フロントエンド依存部は本スパイクの範囲外。

## 1. 範囲と方法

### 1.1 対象

Issue #126 の要求: 標準ライブラリのみで単体ビルド可能な入出力骨格(token/buffered/line の 3 バリアント)と任意 proconio 版の生成、改名・匿名式・直接出力・配列/stream の小フィクスチャでの成立性検証、atcoder-kit 固定版の 3 標準経路との互換性確認、編集負例での安全な失敗。P0 のため少数の垂直サンプルに限定し、全規則の完成は要求しない(§12.1 E5 行)。

### 1.2 生成器の構成

`.tmp/e5/gen.rs` は以下を行う。

1. `.reference/atcoder-kit/rust/templates/{contest,abc,line_input,proconio}.rs`(pin `27c79d7`)を読み、最後の `fn main` 以降を切り捨てて prefix を得る。
2. スキーマ(§2)とスタイルから `fn main` 本体を生成し、prefix と連結して `.tmp/e5/gen_out/`(std 系)または `.tmp/e5/proconio-probe/src/bin/`(proconio 系)に書き出す。
3. 各 (スキーマ, スタイル) について 2 種類を出力する:
   - `*_skel.rs`: 束縛部 + `unimplemented!("solve is not implemented")`(設計書 §9.1「未実装の solve 部は明示」に対応)
   - `*_probe.rs`: 束縛部 + 各束縛の `eprintln!("{name}={:?}")` ダンプ + `println!("{}", <answer>)`

line スタイルは「物理行」の契約を持つため、フラットなトークンスキーマには適用せず `REFUSE` を返す(§3.1)。

### 1.3 スタイル対応

| スタイル | kit テンプレート | reader 契約 |
|---|---|---|
| `token` | `contest.rs` | `read<T>()`: `stdin().lock().bytes()` の空白区切りトークン逐次読取 |
| `scanner` | `abc.rs` | `Scanner::next<T>()`: `read_to_string` 一括保持 + index カーソル走査 |
| `line` | `line_input.rs` | `read_vi()`/`read_s()`: `read_line` で 1 行ずつ取得 |
| `proconio` | `proconio.rs` | `proconio::input!` マクロ(proconio `=0.6.0`、Cargo.lock 固定) |

### 1.4 検証ハーネス

`.tmp/e5/verify.sh` が以下を一括実行し、73 項目の PASS/FAIL を出力する(全 PASS、FAIL=0)。

- 生成ファイルの再生成 → 全 std ファイルの `rustc --edition 2021 -O` 単体コンパイル
- 生成 prefix と pinned テンプレートの `fn main` 以前の diff 一致(3 件)
- 全 probe の実行: stdout を `fixtures/expected/<schema>.stdout`、stderr 束縛ダンプを `expected/<schema>.stderr` と diff
- 手書き variant 11 件のコンパイル・実行・同上 diff
- `edits.rs` 編集境界チェッカー 15 ケース

## 2. スキーマ(垂直サンプル)

E1 の層別(std/ext)を意識しつつ、I/O 構造が異なる 3 件を人工的に定義した。answer 式はプローブ用の代表値であり、解法の正しさではなく I/O 境界の同値性を見るためのもの。

| id | 入力構造 | 束縛 | 行構造 | answer(プローブ) |
|---|---|---|---|---|
| `s1_vec` | `n` + `n` 個の `i64`(フラットトークン列) | `n: usize`, `a: Vec<i64>` | なし(行またぎ可) | `a.iter().sum::<i64>()` |
| `s2_grid` | `h w` ヘッダ行 + `h` 行 × `w` 個の `i64` | `h,w: usize`, `a: Vec<Vec<i64>>` | あり | `a.iter().flatten().sum::<i64>()` |
| `s3_pairs` | `m` ヘッダ行 + `m` 行 × `(i64, i64)` | `m: usize`, `pairs: Vec<(i64,i64)>` | あり | `pairs.iter().map(\|p\| p.0*p.1).sum::<i64>()` |

フィクスチャ入力(固定値、要素順が結果に効くよう非ソート):

- `s1_vec.in`: `5` / `50 10 30 20 40` → stdout `150`、stderr `n=5` `a=[50, 10, 30, 20, 40]`
- `s2_grid.in`: `2 3` / `1 2 3` / `4 5 6` → stdout `21`、stderr `h=2` `w=3` `a=[[1, 2, 3], [4, 5, 6]]`
- `s3_pairs.in`: `3` / `1 2` / `3 4` / `5 6` → stdout `44`、stderr `m=3` `pairs=[(1, 2), (3, 4), (5, 6)]`

## 3. 結果

### 3.1 生成と単体ビルド(S0)

- 生成ファイル 22 件(11 組 × skel/probe)。うち line スタイルは `s1_vec` に対し **2 件とも `REFUSE s1_vec / line: schema has no declared line structure`**(skel/probe 各 1)。
- std 16 ファイルは全て `rustc --edition 2021 -O` で単体コンパイル成功。cargo・外部クレート不要(S0 の「std-only が単体で立つ」を満たす)。警告は未使用変数・未使用関数のみで、skel の `unimplemented!()` による未使用束縛が主因。
- proconio 6 ファイルは `.tmp/e5/proconio-probe`(proconio `=0.6.0`、Cargo.lock 固定)で `cargo build --release` 成功。S0 の「proconio は選択可能な互換経路であり基準経路の代替ではない」に対応し、生成器はスキーマ・スタイル指定時のみ proconio 版を出す。
- kit prefix 一致: `s1_vec_token_skel` vs `contest.rs`、`s2_grid_scanner_probe` vs `abc.rs`、`s3_pairs_line_probe` vs `line_input.rs` の `fn main` 以前を diff し **3/3 byte 一致**。

### 3.2 消費順・出力構造(R5)

生成 probe 11 件(スキーマ 3 × 利用可能スタイル: s1_vec は token/scanner/proconio の 3、s2_grid・s3_pairs は 4 スタイル)を実行し、**全件で stdout・stderr とも expected と一致**。つまり:

- 論理消費順(トークン列としての順序)が全スタイルで同一
- 束縛値が全スタイルで同一(`a=[50, 10, 30, 20, 40]` のように要素順も保持)
- 出力構造(回答 1 行の `println!`)が全スタイルで同一

手書き variant(全て std-only、`rustc` 単体コンパイル):

| ファイル | スキーマ | 特徴 | stdout | stderr 束縛 |
|---|---|---|---|---|
| `s1_a_named` | s1_vec | 名前付き変数 + ans 変数(§9.2 A) | ✓ | ✓ |
| `s1_b_anon` | s1_vec | ans 変数なし直接出力(§9.2 B) | ✓ | ✓ |
| `s1_c_stream` | s1_vec | Vec を実体化しない stream 消費(§9.2 C) | ✓ | 対象外※ |
| `s1_d_renamed` | s1_vec | 全識別子改名 + `read_to_string`/`split_whitespace`(mapapt `StdIo` 相当) | ✓ | ✓ |
| `s1_e_scanner` | s1_vec | `Scanner::next` + 改名 | ✓ | ✓ |
| `s2_a_named` | s2_grid | 2 次元 Vec 実体化 + ans 変数 | ✓ | ✓ |
| `s2_b_stream` | s2_grid | `0..h*w` のフラット stream 消費 | ✓ | 対象外※ |
| `s2_c_line` | s2_grid | `read_line` で行単位消費 + 改名 | ✓ | ✓ |
| `s3_a_token` | s3_pairs | トークン逐次でペア消費 | ✓ | ✓ |
| `s3_b_line` | s3_pairs | 1 行 = 1 ペアで `read_line` | ✓ | ✓ |
| `s3_c_bulk` | s3_pairs | 一括 `split_whitespace` + 改名 | ✓ | ✓ |

※ stream 系 2 件は入力配列を実体化しないため `a=`/`pairs=` の束縛ダンプを出せず、stderr 比較対象から外した。消費順は「単一パスでスキーマ順に読む」という構造的性質に依存する(§5 限界)。

### 3.3 編集境界(`.tmp/e5/edits.rs`、15 ケース全て期待通り)

facts モデル: ファイルハッシュ・現在スタイル・論理消費順・I/O インターリーブ有無・行構造有無・行意味トークン有無・シンボル(定義スコープ/使用回数/純粋性/出力引数か)。

| ケース | ルール | 期待 | 結果 |
|---|---|---|---|
| `inline_output_var ok` | 単一使用・トップレベル・純粋・出力引数 | Ok | Ok |
| `swap token->scanner` | 消費順一致・任意スタイル | Ok | Ok |
| `swap token->proconio` | 非インターリーブ | Ok | Ok |
| `swap line->token` | 行意味トークンなし | Ok | Ok |
| `hash match` | ハッシュ一致 | Ok | Ok |
| `stale hash` | ハッシュ不一致 | Err | Err(stale plan) |
| `inline multi-use` | uses=2 | Err | Err(評価重複) |
| `inline impure expr` | 式に副作用 | Err | Err(side effects) |
| `inline RefCell hazard` | borrow をまたぐ mutation(§9.3 例) | Err | Err(BorrowHazard) |
| `inline loop-scoped def` | ループ内定義 | Err | Err(scope) |
| `swap->proconio interleaved` | read/print 交互 | Err | Err(input! はブロック) |
| `swap->line flat schema` | 行構造なしスキーマ | Err | Err(line 構造必須) |
| `swap line->token ws-tokens` | 空白を含むトークン | Err | Err(区切り意味の差) |
| `reordered consumption` | 消費順 `[a,n]` vs schema `[n,a]` | Err | Err(順序不一致) |
| `inline non-output use` | println 引数でない使用 | Err | Err |

## 4. 考察

- **生成方式の妥当性**: 「kit テンプレート prefix + 生成 main」の合成により、reader 実装の互換性問題を「生成しない」ことで回避できた。設計書 §9.1 の「生成器の出力を後続解析の必須形式としない」「proconio は明示選択時のみ」とも整合する。生成される骨格は後続の Program IR 解析の入力にならなくてよい。
- **行構造は物理契約**: §6.2.0 の「物理バイト・行の取得と論理トークン消費の分離」がそのまま実装境界になった。token/scanner/proconio は論理トークン列として同一スキーマを受理し、line は行構造を追加要件とする。s1_vec で line を拒否したのはこの区別の実装例。
- **編集境界の最小要件**: §9.3 が要求する前提条件(ハッシュ・評価順序・型・スコープ・副作用・借用)のうち、本スパイクで扱った局所インライン・reader 置換・消費順序については、facts を明示すれば小さな判定器で安全側の拒否が実装できることを確認した。ただし facts の抽出(使用回数・BorrowHazard の検出等)はフロントエンド依存であり、E2 で第一候補となった Charon 系の仕事になる。
- **proconio の実測**: `input!` は `[[i64; w]; h]`(2 次元)と `[(i64, i64); m]`(タプル配列)を 0.6.0 で受理し、生成した束縛は std 系と同じ `{:?}` ダンプを出した。kit の `proconio.rs` テンプレートが import する `marker::Usize1` は今回のスキーマでは未使用(警告のみ)。添字変換が必要な問題への対応は今後の課題。

## 5. 限界(正直な申告)

- **スキーマの人工性**: 3 件は I/O 構造の代表例としてこちらで定義したもので、実問題の多様性(複数テストケース・特殊出力形式・非 ASCII 文字列・巨大入力でのストリーミング必須性・特殊プロトコル)は未カバー。E1 の 40 問からの実スキーマ抽出は P1 以降。
- **出力構造の検証範囲**: probe の出力は「回答 1 行」のみ。複数行出力・条件分岐・フォーマット指定・`Yes/No` 等の列挙出力は未検証。
- **stream variant の消費順**: `s1_c_stream`/`s2_b_stream` は束縛を実体化しないため、stderr ダンプによる消費値の直接比較ができない。「単一パスでスキーマ順に消費する」ことはコード構造から自明だが、機械的な同値性証明はしていない。reader 要約層(E2 のフロントエンド出力)で補完すべき論点。
- **line スタイルの行構造推定なし**: 行構造はスキーマに手で宣言した。問題文・コードからの自動推定は未実装で、誤った行構造宣言を検出する仕組みもない。
- **編集 facts は手作り**: `edits.rs` の Facts はケースごとに人手で設定した。「このソースのシンボルは何回使われるか」「この式は借用をまたぐか」を実際のソースから抽出する部分は本スパイクに含まれない。判定器の成立のみを示した。
- **proconio の未検証領域**: `Usize1` 等マーカー、`input!` の複数回呼出・条件分岐内使用、`String`/非 ASCII トークン、`fastout` 出力は未検証。proconio 版の skel はコンパイル確認のみで実行していない。
- **計測なし**: 生成・コンパイル時間、メモリ、生成コードサイズの計測は行っていない(P0 の関心外)。

## 6. 再現手順

```bash
# 前提: rustc/cargo 1.100.0(リポジトリ rust-toolchain.toml と同一)
# atcoder-kit 固定(pin 済み前提)
mkdir -p .reference && git clone https://github.com/rebuildup/atcoder-kit .reference/atcoder-kit
(cd .reference/atcoder-kit && git checkout 27c79d7f9dffd5fd382f019ae778d8a1097f37bd)

cd .tmp/e5
./verify.sh   # gen.rs/edits.rs の再コンパイル→生成→全検証を一括実行
```

`verify.sh` は gen.rs を `rustc -O` で再コンパイルし、生成 → std ファイルの単体コンパイル → kit prefix diff → probe/手書き variant の実行と出力 diff → edits.rs の 15 ケース、を順に実行して `PASS=n FAIL=m` を出力する。proconio-probe は事前に `cargo build --release` が必要(verify.sh はバイナリの存在を前提に実行する)。

## 7. 生データ

`.tmp/e5/`(git 管理外)に以下を保存:

- `gen.rs` / `edits.rs` / `verify.sh` / `gen` / `edits`(ビルド済みバイナリ)
- `gen_out/`(生成 std ファイル 16 件)、`gen_run.log`(EMIT/REFUSE マニフェスト)
- `hand/`(手書き variant 11 件)、`handbin/`(ビルド済み)
- `fixtures/`(入力 3 件 + expected stdout/stderr 6 件)
- `proconio-probe/`(cargo プロジェクト、proconio `=0.6.0`、生成 bin 6 件 + t_nested/t_pairs プローブ)
- `out/`(各実行の stdout/stderr キャプチャ)、`err/`(コンパイルログ)、`bin/`(std バイナリ)

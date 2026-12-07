# E2 フロントエンド比較: Charon / MIR / rust-analyzer

Issue #123 / 親 Issue #117 / 設計書 `docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.1 E2・§5.2・§12.3・§12.4 の成果物。E1(`docs/spikes/evaluation/122-e1-corpus-inventory.md`, branch `122`)に続く P0 実証で、Rust 解析フロントエンド 3 候補を**同一の固定コード**に適用して比較した。プロダクトコードへの変更はなく、実験はすべて `.tmp/e2/`(git 管理外)のスクラッチ crate と `.reference/atcoder-kit`(git 管理外)で行った。

## 1. 固定した入力コード

### 1.1 参照実装

[rebuildup/atcoder-kit @ `27c79d7f9dffd5fd382f019ae778d8a1097f37bd`](https://github.com/rebuildup/atcoder-kit/tree/27c79d7f9dffd5fd382f019ae778d8a1097f37bd) を `.reference/atcoder-kit` に clone し、設計書 §6.2.0 が指定する固定コミットで実験した。テンプレートは無改変で fixture 化した(「verbatim」)。パターン fixture はキット内ドキュメントのコードを関数化したもの(「キット由来」)と、本 Issue の要求列挙に合わせてこちらで書いた最小例(「自作」)を区別する。

### 1.2 fixture 一覧

スクラッチ crate `.tmp/e2/fixtures/`(`e2-fixtures`, edition 2021, 依存なし, `[workspace]` でリポジトリ workspace から隔離)の `src/bin/` に配置。外部依存経路は別 crate `.tmp/e2/fixtures-proconio/`(`e2-fixtures-proconio`, `proconio = "=0.6.0"` に `Cargo.lock` で固定)に分離した。

| fixture | 出典 | 内容 |
|---|---|---|
| `t01_contest_template.rs` | verbatim `rust/templates/contest.rs` | `stdin().lock().bytes().map/skip_while/take_while/collect::<String>().parse()` reader + 空 `main` |
| `t02_abc_scanner.rs` | verbatim `rust/templates/abc.rs` | `read_to_string` → `Vec<u8>` + index 走査 `Scanner::next<T: FromStr>` |
| `t03_line_input.rs` | verbatim `rust/templates/line_input.rs` | `read_line` ×2(`Vec<i64>` と `String`) |
| `t04_contest_used.rs` | キット由来 | t01 の reader verbatim + `(0..n).map(\|_\| read()).collect()` iterator 入力と `println!` を使う典型 solve |
| `t05_direct_split_parse.rs` | 自作 | `read_to_string` + `split_whitespace` + `parse` の直接経路(mapapt `StdIo` 相当) |
| `t06_inline_output.rs` | 自作 | `println!/println!("{:?}")`、`stdout().lock()` + `writeln!`、`BufWriter` + `flush` |
| `t07_bfs.rs` | キット由来 | `rust/アルゴリズム/グラフ/BFS.md` の BFS コードを `fn bfs` 化 + driver |
| `t08_dfs.rs` | キット由来 | `rust/アルゴリズム/グラフ/DFS.md` の再帰 `dfs` + 連結成分 driver |
| `p01_proconio`(`fixtures-proconio/src/bin/main.rs`) | verbatim `rust/templates/proconio.rs` | `proconio::input!` + `Usize1`(任意経路) |

Issue #123 の要求列挙(3 標準 I/O 経路・直接 split/parse・inline 出力・iterator・BFS/DFS・任意 proconio)をすべてカバーする。S0 表の `lines()`/`read_to_end` 経路は本 fixture には含めていない(§6 の限界参照)。

### 1.3 ツール版の固定

| 対象 | 版 | 備考 |
|---|---|---|
| 実験機 | macOS aarch64 (Darwin 27.2.0) | 単一マシン、他ビルドと CPU 競合あり。時間値は目安 |
| Charon | `0.1.331`(commit `a28cab022f6d94868e52c8a8e1f37528857292f4`)、prebuilt `charon-macos-aarch64.tar.gz` @ release `nightly-2026.11.28` | バイナリに同梱の `rust-toolchain` は `nightly-2026-11-25` + `rustc-dev`/`llvm-tools`/`rust-src`/`miri` を要求し、**対象 crate をこの nightly でコンパイルする** |
| rustc nightly | `nightly-2026-11-25` = `rustc 1.102.0-nightly (739adecd4 2026-11-24)` | Charon と同一ピンを MIR 実験にも使用 |
| rustc stable(= 想定ジャッジ系) | `1.100.0 (0ef1bc386 2026-11-09)` | リポジトリ `rust-toolchain.toml` のピンと同一 |
| rust-analyzer | `1.100.0 (0ef1bc386 2026-11-09)` | `rustup component add rust-analyzer --toolchain 1.100.0` で導入。stable と同一コミット |
| proconio | `=0.6.0`(推移的依存なし) | `fixtures-proconio/Cargo.lock` で固定 |

## 2. 実験方法

### 2.1 コマンド(再現用)

```bash
# MIR: 各 fixture を単体 rustc で MIR テキスト出力(std のみ crate)
rustc +nightly-2026-11-25 --edition 2021 -Zunpretty=mir <file.rs> > out.mir
# CFG: graphviz DOT
rustc +nightly-2026-11-25 --edition 2021 -Zunpretty=mir-cfg <file.rs> > out.dot
# StableMIR(参考)
rustc +nightly-2026-11-25 --edition 2021 -Zunpretty=stable-mir <file.rs>
# proconio crate は cargo 経由(後述の --extern 失敗を参照)
cd fixtures-proconio && cargo +nightly-2026-11-25 rustc --bin main -- -Zunpretty=mir

# Charon: 単一ファイル
charon rustc -- --edition 2021 <file.rs>        # → <name>.llbc(LLBC,構造化)
charon rustc --ullbc -- --edition 2021 <file.rs> # → <name>.ullbc(ULLBC,非構造化)
# Charon: crate 単位
cd fixtures && charon cargo                     # → 各 target の .llbc
cd fixtures-proconio && charon cargo

# rust-analyzer: crate 単位(プロジェクト解析)
rust-analyzer diagnostics <crate-dir>
rust-analyzer analysis-stats <crate-dir>
```

### 2.2 計測定義

- **cold / warm**: MIR は 1 ショットの rustc プロセスで永続キャッシュを持たないため全実行が実質 cold。3 回実行して中央値を記録。`cargo rustc` 経由は依存ビルド済みの warm 状態。Charon は `~/.cache/charon/miri-sysroot` を空にした状態での初回実行を cold(実測 1 回)、以後を warm とした。rust-analyzer は `cargo clean` 直後の初回を cold、連続実行の中央値を warm とした(CLI は毎回新規プロセスだが、proc-macro サーバ等の OS キャッシュが残る)。
- **メモリ**: macOS `/usr/bin/time -l` 相当の `ru_maxrss`(子プロセス累積最大値、単位は実測値のまま bytes で記録)。
- **IR サイズ**: MIR = `-Zunpretty=mir` 標準出力バイト数。Charon = `.llbc` JSON バイト数(`charon cargo` は target ごとの合計)。rust-analyzer = CLI から IR をエクスポートする経路がなくサイズ計測対象外(§3.3)。
- **情報保持の判定**: 「型・CFG/制御フロー・呼出・Drop・スパン・reader 要約に必要な情報」(Issue #123)について、抽出経路が**安定してサポートされた形で**その情報を出せるかを実測で確認した。「reader 要約」はフロントエンドの直接出力ではなく上位の解析層の産物なので、ここでは「要約構築に必要な解決済み参照(型・呼出先・スパン)が保持されているか」を判定した。

## 3. 結果

### 3.1 MIR(`rustc -Zunpretty=mir` / `mir-cfg` / `stable-mir`)

| fixture | 時間 median(s) | maxrss | MIR サイズ |
|---|---|---|---|
| t01〜t08(8 本) | 0.057〜0.093(中央値 ≈0.066) | ≈100 MB | 4.9〜18.5 KB |
| p01 proconio(`cargo rustc`) | 0.085〜0.188 | 同上 | 6.2 KB |

- warm/cold の区別なし(毎回フルコンパイル相当)。warm 暫定基準 10 秒を大幅にクリア。
- `mir-cfg` は graphviz DOT で bb と辺(ラベル `return`/`unwind`)を出力。`stable-mir` も出力可能(6977 B @ t04)だが「rustc_public 開発者向けの高度に実験的な出力」と rustc 自身が警告する。
- `-Zunpretty=mir` の出力ヘッダにも「human consumers only / subject to change without notice」とあり、**機械可読フォーマットとしての安定性はない**。版固定が必須。
- stable `1.100.0` では `error: the option 'Z' is only accepted on the nightly compiler` で失敗(期待通り)。**ジャッジの stable 系ツールチェーンでは直接使えない**。
- 失敗率: std 8/8・proconio 1/1 成功。失敗 0。なお proconio を手動 `rustc --extern proconio=<rlib>` で解決しようとすると `only metadata stub found for rlib dependency` で失敗した(cargo が OUT_DIR に置くスタブ rlib を掴んだため)。`cargo rustc` 経由なら成功。再現時は cargo 経由一択。

情報保持(実測):

| 項目 | 判定 | 根拠 |
|---|---|---|
| 型 | ○ | ローカル・引数・戻り値が完全な型で出る。`read<T>` はジェネリックのまま(`T`, `<T as FromStr>::Err`)。t04 では `TakeWhile<SkipWhile<Map<Bytes<StdinLock>, closure…>>>` のような入れ子型まで残る |
| CFG/制御フロー | ○ | `bb0..bbN` + `[return: bbX, unwind: bbY]` 終端子。`mir-cfg` で DOT 化可能。t08 の再帰 `dfs` 呼出し・ループ・分岐を確認 |
| 呼出グラフ | ○(制約あり) | `Call` 終端子が `<StdinLock as Read>::bytes`、`core::str::<impl str>::parse::<T>` 等の解決済みパスを持つ。t08 で `dfs(...) -> [return: bb5]` の自己再帰を確認。プロシージャ間の静的呼出しは追えるが、**モノモルフォゼーション前のジェネリック MIR であり、動的ディスパッチ(`dyn`)の解決先は静的には確定しない** |
| Drop | ○ | `drop(_5) -> [return: bb12, unwind continue]` と cleanup ブロック(`bb13 (cleanup)` + `resume`)が明示される |
| スパン | △ | **テキスト出力には文単位のスパンが出ない**。MIR 内部には `source_info` があるが `-Zunpretty`/`-Zdump-mir` のテキストにはレンダリングされない(実測: built MIR 内のファイルパス出現は const 評価テーブルのみ)。取得には rustc_private/rustc_public ドライバが必要(§5.2 の「rustc MIR / rustc_public」経路。本実験では未実施) |
| reader 要約の材料 | ○ | `stdin()→lock()→bytes()→map→skip_while→take_while→collect::<String>→deref→parse→ok→unwrap` が型付き呼出し列として保存され、S0 の「物理バイト取得と論理トークン消費の分離」を構築する材料は揃う。マクロ展開後の `std::io::_print`/`stdout()` も確認(t06) |

### 3.2 Charon `0.1.331`

| 実行 | 時間 | maxrss | 出力サイズ |
|---|---|---|---|
| `charon rustc` × fixture 8 本 median | 0.094〜0.185 s(初回 0.696 s 含む) | ≈122〜140 MB | 0.42〜1.44 MB/ファイル |
| `charon cargo`(fixtures crate、9 target)median | 0.402 s | ≈140 MB | 計 7.47 MB(9 `.llbc`) |
| `charon cargo`(proconio crate)median | 0.191 s | ≈140 MB | 0.80 MB |
| **cold(sysroot 空)→ warm** | **13.0 s → ≈0.1〜0.2 s** | — | — |

- cold の 13.0 s は `~/.cache/charon/miri-sysroot` を空にした状態で `charon rustc` を 1 回実行した実測値。full-MIR sysroot(std/core/alloc 等 88 MB、27 rlib)の構築を含む。以後はキャッシュされ warm ≈0.1 s 台。**初回コストは一過性だが、配布・CI では sysroot 事前構築またはキャッシュ配布の運用が必要**。
- warm 暫定基準 10 秒をクリア。
- `.llbc` は `translated.fun_decls` 等に型宣言・関数宣言・trait/impl・`files` テーブルを持つ JSON。**std/core/alloc の到達可能な本体も含む**(t01 で 41/180 decl が body 持ち、うち 33 が非ローカル)。proconio crate でも `main.llbc` 211 decl。
- `--ullbc` で非構造化(フラット)版、`--precise-drops` で drop 精緻化、`--monomorphize` で可能な範囲の単相化、`--mir built|promoted|elaborated|optimized` で MIR 段階選択が可能(ヘルプ確認。今回は既定=構造化 LLBC のみ実測)。
- stable `1.100.0` では実行不可: Charon バイナリは pinned nightly-2026-11-25 の rustc ドライバであり、**対象コードをジャッジ stable とは別バージョンの nightly でコンパイルする**。設計書 §13「nightlyとstableジャッジの乖離」リスクに直結。安定版リリース(1.0)未満の beta ソフトウェアで、async 未対応等の既知の制限あり。
- 失敗率: `charon rustc` 8/8、`charon cargo` proconio 1/1 成功、`has_errors=false` を全 18 ファイルで確認。失敗 0。

情報保持(実測):

| 項目 | 判定 | 根拠 |
|---|---|---|
| 型 | ○ | decl・local・シグネチャに型参照(`Deduplicated` テーブル経由)とジェネリクス情報 |
| CFG/制御フロー | ○ | 構造化 body が `Loop`/`Switch`/`Break`/`Continue`/`Call`/`Assign` 等の kind を持つ(t08 dfs で実測)。`--ullbc` は非構造化版 |
| 呼出グラフ | ○ | `Call` kind + `Fun` 参照 + 解決済み item パス。ローカル・外部クレート双方 |
| Drop | ○ | `Drop` kind(`Conditional`、`fn_ptr`、`on_unwind` 付き)を確認。`--precise-drops` でさらに精緻化可能 |
| スパン | ◎ | **文単位ステートメントごとに span(file_id+行列)を保持**し、`files` テーブルと `source_text` でソースへ逆引き可能。3 候補で唯一、抽出出力に直接スパンが載る |
| reader 要約の材料 | ◎ | 型・解決済み呼出先・スパンの三点が揃う。`read` 関数の body は iterator チェーン構築→`collect::<String>`→`parse`→`ok`→`unwrap` の呼出し列として保存され、かつ各文がソース位置を持つ |

### 3.3 rust-analyzer `1.100.0`

| 対象 | cold(s) | warm median(s) | maxrss |
|---|---|---|---|
| `diagnostics` fixtures crate | 3.198 | 2.126 | ≈560 MB |
| `analysis-stats` fixtures crate | 3.174 | 2.844 | ≈880 MB |
| `diagnostics` proconio crate | 2.212 | 2.081 | ≈880 MB |
| `analysis-stats` proconio crate | 3.729 | 3.532 | ≈880 MB |

- warm 暫定基準 10 秒をクリア(std 依存 148 万行を item tree としてロードするため秒オーダー)。プロジェクト単位の解析であり fixture 単位の計測はできない(`-o` フィルタは試したが期待通りに絞れず、crate 全体の値を記録)。
- `analysis-stats` 出力: workspace 206 行・18 bodies に対し **unknown 型 0%・MIR lowering 失敗 0**。依存(proconio 含む)も item tree 収集済み。`diagnostics` は rc=0 で完了。
- 情報保持: rust-analyzer はソースレベルの IDE であり、型・スパン・マクロ展開後構造・解決済み参照は内部モデル(HIR)に存在するが、**CLI が出すのは診断と統計のみ**。CFG・call graph・Drop を含む解析用 IR のエクスポート経路は CLI にない。利用には `ra_ap_*` クレート(例: `ra_ap_hir 0.0.363`、`ra_ap_ide 0.0.358` が crates.io に存在)か LSP 経由の内部 API が必要で、**いずれもバージョン間で破壊的変更され得る非安定 API**(設計書 §5.2 のリスク通り)。`analysis-stats` が内部で MIR lowering を行い失敗 0 だった事実は、内部に CFG 相当の情報があることの傍証。
- stable `1.100.0` で動作し、ジャッジ stable 系とのバージョン整合は取りやすい。ただし rust-analyzer 独自の意味モデルであり rustc と厳密に同じではない。
- 失敗率: 2/2 crate 成功(std のみ・proconio 依存の両方)。失敗 0。

| 項目 | 判定 | 根拠 |
|---|---|---|
| 型 | ○(内部) | `??ty 0%`。抽出には内部 API が必要 |
| CFG/制御フロー | △ | CLI 出力になし。内部 MIR lowering は動作確認のみ |
| 呼出グラフ | △ | 同上。`ra_ap_*` 経由なら構築可能だが未検証 |
| Drop | △ | 同上 |
| スパン | ○ | ソースレベル解析なので自明に保持 |
| reader 要約の材料 | △ | HIR はソース構造を最も忠実に保持するが、CFG/Drop 抽出は未整備 |

### 3.4 横断まとめ

| 観点 | MIR(unpretty) | Charon 0.1.331 | rust-analyzer 1.100.0 |
|---|---|---|---|
| warm 時間(暫定 <10 s) | ≈0.07 s/ファイル | ≈0.1〜0.4 s | ≈2.1〜3.5 s/crate |
| cold 時間 | 同左(キャッシュなし) | 13.0 s(sysroot 構築込み、1 回限り) | ≈2.2〜3.7 s |
| IR サイズ | 5〜19 KB/ファイル | 0.4〜1.4 MB/ファイル(std 本体込み) | 計測対象外 |
| メモリ | ≈100 MB | ≈130 MB | ≈0.6〜0.9 GB |
| 型 | ○ | ○ | ○(内部) |
| CFG | ○ | ○ | △ |
| 呼出 | ○ | ○ | △ |
| Drop | ○ | ○ | △ |
| スパン | △(テキスト出力になし) | ◎ | ○ |
| nightly/stable ジャッジ整合 | nightly 必須・stable 不可 | pinned nightly で対象をコンパイル | stable で動作 |
| 外部依存時失敗率(実測) | 0/1(proconio) | 0/1 | 0/1 |
| 総失敗(実測 23 対象) | 0 | 0 | 0 |
| 出力形式の安定性 | 「human consumers only」明記 | beta・版固定必須 | 内部 API 非安定 |

## 4. 暫定基準との照合

- **warm 10 秒以内**: 3 候補すべてクリア。
- **必須標準経路で必要情報を保持する候補が 1 つ以上**: 型・CFG・呼出・Drop・スパンの 5 項目を**サポートされた抽出経路で**すべて保持するのは **Charon のみ**(MIR テキストはスパンを出さず、rust-analyzer CLI は CFG/呼出/Drop を出さない)。MIR はスパンを諦めるか rustc_private ドライバ(=rustc_public 経路、未実施)を組むかの二択になる。
- したがって E2 のゲート上は **Charon が第一比較候補として要件を満たす**が、§5.2 の留保通り「採用確定ではない」。特に pinned nightly での対象コンパイルはジャッジ stable との意味差リスクとして P2 以降で検証が必要。

## 5. 考察・限界(正直な申告)

- **サンプルは小さい**: fixture はテンプレート 3 本 + パターン 5 本 + proconio 1 本の計 9 ファイル。実問題コード(E1 の 40 問参照実装)での失敗率は本実験では測っていない。charon は beta で async 未対応等の既知制限があり、実コーパスでの失敗率は別途測る必要がある。
- **reader 要約はフロントエンドの直接産物ではない**: 3 候補とも「要約を構築する材料」があるかの評価であり、実際の reader summary 構築は上位層の仕事。特に iterator チェーン(`map/skip_while/take_while/collect`)の意味復元は MIR/LLBC ともに呼出し列のパターンマッチが必要で、本実験では構築していない。
- **MIR のスパン**: MIR は文単位 `source_info` を内部に持つ(設計書・rustc-dev-guide 通り)が、テキスト出力に出ないことを実測確認した。`rustc_public`/`rustc_private` ドライバ経由の抽出は本 Issue の範囲では未実施。ここが実現すれば MIR も 6 項目を満たし得る。
- **rust-analyzer の評価は CLI 面のみ**: `ra_ap_*` クレート経由の意味抽出(型・呼出・CFG 相当)は存在するが API が非安定であり、本実験では動作確認まで。実際に解析器として使う場合の保守コストは別途評価が必要。
- **Charon の cold 13.0 s は 1 回の実測**: sysroot 構築は並列度・キャッシュ状態で変動する。warm 時間も単一マシン・負荷ありの値。
- **計測の再現性**: 時間・メモリは macOS aarch64 単一環境。絶対値の比較には使えるが、他環境への外挿はしない。
- **proconio の `--extern` 失敗は記録済み**: 手動 rlib 解決は cargo の成果物配置に依存し脆い。`cargo rustc`/`charon cargo` 経由を前提とすべき。

## 6. 後続への示唆

- P2 のフロントエンド選定では **Charon を第一候補**として進め、(a) nightly-2026-11-25 とジャッジ stable 間の意味差検証、(b) 実コーパス(E1 標本)での失敗率計測、(c) LLBC→Program IR 変換の保守コスト、を次のゲートとするのが妥当。MIR は「スパン不要・nightly 許容」なら最軽量の代替。rust-analyzer は編集系(W1)側の候補として位置づけるのが自然(設計書 §5.2 の棲み分け通り)。
- S0 の `lines()`/`read_to_end` 経路は本 fixture 未カバー。P2 の回帰 fixture 拡充時に追加すべき。

## 7. 再現手順

```bash
# 前提: rustup toolchains nightly-2026-11-25(components: rustc-dev llvm-tools rust-src miri),
#       1.100.0(rust-analyzer component), charon 0.1.331 バイナリ
# atcoder-kit 固定
mkdir -p .reference && git clone https://github.com/rebuildup/atcoder-kit .reference/atcoder-kit
(cd .reference/atcoder-kit && git checkout 27c79d7f9dffd5fd382f019ae778d8a1097f37bd)
# fixture は .tmp/e2/fixtures, .tmp/e2/fixtures-proconio(本ファイル §1.2 の表参照)
cd .tmp/e2/fixtures && cargo +1.100.0 check --bins   # stable での健全性確認
cd ../fixtures-proconio && cargo +1.100.0 check      # proconio =0.6.0
# 各候補のコマンドは §2.1。生結果( MIR/LLBC/計測 JSON)は .tmp/e2/results/(git 管理外)
```

生データ: `.tmp/e2/results/mir/*.mir`、`.tmp/e2/results/charon/*.llbc`、`.tmp/e2/results/{mir_times,charon_times,ra_times}.json`(いずれも git 管理外の作業成果物)。

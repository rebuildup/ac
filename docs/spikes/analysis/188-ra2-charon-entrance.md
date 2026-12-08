# RA2 入口検証: Charon の採用ゲート実測

Issue #188 / 親 #143(RA2)/ #117 / ADR-0009 D-2 の入口条件
(a)–(c) に対する実測記録。E1 棚卸し(#122)・E2 比較(#123)に続く
P2 着手ゲートの証拠であり、プロダクトコードへの変更はない。
実験は `docs/verification` ではなく `.tmp/ra2-entrance/`(git 管理外)
のスクラッチ領域で行った。

## 1. 固定した版

| 対象 | 版 |
|---|---|
| Charon | `0.1.331`(commit `a28cab022f6d94868e52c8a8e1f37528857292f4`)、prebuilt `charon-macos-aarch64.tar.gz` @ release `nightly-2026.11.28`(E2 と同一資産) |
| 解析ツールチェーン | `nightly-2026-11-25` = `rustc 1.102.0-nightly (739adecd4 2026-11-24)`(Charon 同梱 `rust-toolchain` 指定、rustup 導入済み) |
| ジャッジ想定 stable | `1.100.0 (0ef1bc386 2026-11-09)`(リポジトリ `rust-toolchain.toml` ピンと同一) |
| 実験機 | macOS aarch64。時間値は目安 |

## 2. コーパスの再構成(E1 標本 40 問)

`.tmp` 配下の E1 成果物は消えていたため、#122 のピン留めから再取得した。

- 問題→参照コード対応は `docs/spikes/evaluation/122-e1-corpus-inventory.md` §4 の表を正本として使用。
- 参照リポジトリを pinned SHA で clone(git 管理外 `.tmp/ra2-entrance/refs/`):
  - `mapapt/atcoder` @ `43351cb92aa837cdd736f217081f3d893f6619ba` — LICENSE なし。参照・計測のみで再配布しない(E1 と同じ扱い)
  - `paruma/atcoder_rust` @ `7f9ffd12c53689fab46e0149f0b252f867a04631` — CC0-1.0
  - `mutekichi/atcoder_rust` @ `c67e86dd29540b9d0bf3e883f480789276d9a979` — LICENSE なし。同上
- 問題文 HTML は本検証の対象外(変換失敗率・意味差・IR コストはコードのみで判定)のため再取得していない。

コンパイル単位の構成(外部依存の忠実な再現のため 3 crate に分離):

| crate | 内容 | 依存(ピン) |
|---|---|---|
| `corpus-mapapt` 相当 | mapapt 28 ファイルを `charon rustc` で単体変換(std のみ・依存なし) | なし |
| `corpus-paruma` | paruma 11 ファイルを `src/bin/` に配置 | `ac-library-rs =0.2.0`, `itertools =0.14.0`, `num =0.4.3`, `num-integer =0.1.46`, `num-traits =0.2.19`, `proconio =0.5.0+derive`, `rand =0.9.2`, `rustc-hash =2.1.1`(いずれも paruma workspace のピン値) |
| `corpus-mutekichi` | mutekichi `abc486_e.rs` 1 ファイル | `itertools =0.15.0`, `memoise =0.3.2`, `num-integer =0.1.44`, `proconio =0.5.0`, `rand =0.10.1`(mutekichi workspace のピン値) |

paruma/mutekichi の各ファイルは `print_util`・`acl_scc`・`mod_queue`・
`lg`・`fenwick_tree_sparse_mutiset` 等を**ファイル内 `pub mod` として
内包**しており、mylib/テンプレートへのパス依存は不要だった
(実測で確認)。mutekichi `abc486_e.rs` の `atcoder_rust::template` 参照は
doc コメント内のみで、実依存は crates.io のみ。

## 3. 条件 (b): LLBC 変換失敗率 — **0/40(失敗なし)**

`charon rustc`(mapapt 28 本、warm median 0.23 s/max 0.36 s)と
`charon cargo`(paruma 11 bin = 3.90 s、mutekichi 1 bin = 0.48 s、
依存ビルド済み warm)で全 40 ファイルの `.llbc` を生成。

- 40/40 で `.llbc` 生成成功、`has_errors=false`。
- LLBC サイズは 1.2〜12.2 MB/ファイル(std/core/alloc の到達可能本体を含む、
  E2 §3.2 と同傾向)。ext 側(proconio・itertools・ac-library・rand 等の
  依存クレート)も変換対象に含まれる。
- 既知制限(async 未対応等)に該当する構文は本標本に出現しなかった。
  標本は B〜E のバッチ典型解であり、async・SIMD・unsafe 多用・
  proc-macro 重度利用は範囲外。失敗率 0 はこの標本への条件付き結果。

## 4. 条件 (a): nightly-2026-11-25 vs stable 1.100.0 の意味差 — **コンパイル互換 40/40**

- mapapt 28 本: `rustc +1.100.0 --edition 2024 --emit metadata` で 28/28 成功。
- paruma/mutekichi: `cargo +1.100.0 check --bins` で 12/12 成功
  (警告のみ、エラーなし)。
- nightly 側も同一ピンでコンパイル成功(Charon の前提条件)。
- 解釈: 本標本のコードは stable 1.100.0 で受理される構文・意味の範囲に
  あり、nightly での LLBC 抽出が stable 非対応構文へ依存しないことを
  示す。残存リスク: std/core の実装差(1.100 stable vs 1.102-nightly)は
  コンパイル成功では検出できず、コストモデルが std 内部実装へ依存する
  場合の意味差は RA2-3 以降の規則実装時に個別確認が必要。
  async/新機能を使うユーザーコードは本標本外であり、frontend が
  それらを Opaque 扱いできることが別途必要(§5.1 の Opaque 契約)。

## 5. 条件 (c): LLBC → Program IR 変換層の保守コスト見積もり

Program IR の要求(設計書 §5.1): 型付き CFG/SSA 相当の定義・使用関係、
メモリ・副作用の抽象、ソース範囲・マクロ由来・関数解決先・
ライブラリ版、未対応命令の `Opaque` 保持。

LLBC が既に保持するもの(実測): `translated.fun_decls`(構造化 body:
`Loop`/`Switch`/`Break`/`Call`/`Assign` 等)、`type_decls`・
`Deduplicated` 型テーブル、`files` テーブルと文単位スパン、
`item_meta.source_text`、generics/trait 節、`has_errors`。

変換層で新規に必要なものと暫定見積もり(WU、anchor 未キャリブレーション
のため相対値。`agent-delivery-estimation` の provisional 扱い):

| 作業 | 内容 | 暫定 WU |
|---|---|---|
| LLBC デシリアライズ | serde 型定義 + スキーマ差分の隔離層(beta JSON の版固定を局所化) | 1–2 |
| 構造化 body → IR lowering | Loop/Switch/Break/Call を Program IR 命令へ写像、スパン・def_id 寿命管理 | 2–3 |
| SSA/def-use 構築 | local index → SSA 値、aggregate/reference の区別 | 1–2 |
| 呼出解決・モノモルフォゼーション方針 | `--monomorphize` 有無の選択、動的呼出の Opaque 化 | 1–2 |
| Opaque/診断基盤 | 未対応命令の効果保持、span 付き診断、has_errors 連携 | 1 |
| コーパス回帰 | 40 LLBC に対する変換成功率・情報保持の回帰計測 | 1 |

合計暫定 **7–11 WU**(provisional)。不確実性の主因は LLBC スキーマの
安定性(beta・nightly 追従)と、reader summary 結合(RA2-2)が要求する
「解決済み呼出 ID」の粒度が LLBC の def_id で十分かどうか。
後者は RA2-1 着手時に代表 LLBC で検証すれば早期に確定できる。

## 6. 判定と推奨

- (b) 変換失敗率: 標本内 0/40。既知制限に該当する構文なし。
- (a) nightly/stable 意味差: コンパイル受理面で差異なし。std 内部差は
  残存リスクとして記録。
- (c) 変換層コスト: 暫定 7–11 WU。スキーマ隔離層を先に作れば
  Charon 更新への追従コストを局所化できる。

**推奨**: ADR-0009 D-2 の 3 条件はいずれも阻害事項なし。
Charon を第一候補のまま RA2-1(Program IR 統合)へ進めてよい。
ただし (i) LLBC スキーマを serde 境界で隔離すること、
(ii) async/unsafe/proc-macro 重度系は Opaque 前提で S0 必須経路の
成立を proconio 代替なしに確認すること、を RA2-1 の受入条件へ
引き継ぐ。MIR フォールバックの再評価トリガーは「LLBC が S0 必須
経路の reader summary 構築に必要な解決済み参照を保持しない」
場合に限定する。

## 7. 追認計測(RA2 収束後、release-0-4-0 HEAD)

#289 収束(#293–#327)で解析経路が変わったため、統合パイプライン
経由で 3 条件を再確認した。一次データは
`.tmp/ra2-eval/results/driver-327/*.json`(40/40 完走)。

- **(b) LLBC 変換失敗率**: driver 経由でも **0/40**。
  `functions_lowered` 11–94、`opaque_instructions` 61–534、
  error なし。async/tokio/`#![feature]` は標本ソースに 0 件
  (rg 確認)で、§3 と同じカバー外条件。
- **(a) nightly/stable 意味差**: E1 実体の ws workspace 10 件
  (全 70 パッケージ)を `cargo +1.100.0 build --release` と
  `cargo +nightly-2026-11-25 build --release` でビルドし、
  **両 toolchain で 10/10 全緑**。§4 のコンパイル受理面の結論を
  実 workspace 単位でも追認。動作差分の全数検証は依然未実施
  (testcases 空のため)。
- **(c) 変換層コスト(実装後の実測)**: 変換層は
  `ac-llbc`(~1.4k 行)+ `ac-llbc-lowering`(~3.3k 行)+
  `ac-llbc-extract`(~1.2k 行)≒ **5.9k 行**として実装済み。
  §5 の暫定 7–11 WU 見積もりに対し、RA2-6 の 15 PR 超で
  LLBC schema 追従・lowering 構造変更は**ゼロ**だった
  (全変更が binding/resource/ac-spec/ac-analysis 側)。
  未知 stmt/body kind は `emit_opaque_stmt`/`UnsupportedBody`
  へ退化する設計が実測でも機能(opaque_instructions 多数)。
  Charon 更新時の追従は `ac-llbc` の serde 定義に局所化される。

結論は §6 のまま: D-2 の 3 条件に阻害事項なし、Charon 第一候補維持。

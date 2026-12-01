# RA2 リリース候補検証記録

Issue #230(親 #143 RA2 / #202 / #217)。RA2-5b 再評価(driver-ext2)で
C/D 有用上界ゲート 10/20 = 50%(§12.2 閾値ちょうど)が成立したことを受け、
`release-0-3-0` のリリース候補に対して実 CLI 経路での同一結果検証・
包括ゲート・RA1 回帰スモーク・性能実測を行った記録。プロダクトコードの
変更はない。

検証対象: `release-0-3-0` 先頭(`367e46b`、PR #229 マージ後)を
`230` ブランチのワークツリーでビルドした `ac`。
評価コーパスは `.tmp/ra2-eval/ws/<contest>/`(cargo-compete 形式、
`analysis/spec.json` 永続化済み)、正解データは
`.tmp/ra2-eval/results/driver-ext2/*.json`(PR #227 の spike 記録と
同一ドライバ出力)。実行環境: macOS arm64、`AC_CHARON=.tmp/charon/charon`。

## 1. CLI/JSON 同一結果検証

`ac analyze source` は CLI が `source.analyze` をデーモンへ投げ、
`source.analyze.status` をポーリングして `SourceAnalyzeReport` を得る
経路(#201/#218)。各問題で `--json` 出力の `bounds` を driver-ext2 の
`bounds` と `(scope, cost_kind, domain, derivation, value)` の
多重集合として比較した(バイト一致ではなく意味比較)。

| 問題 | 区分 | CLI bounds | driver bounds | 一致 | binding (CLI/driver) |
|---|---|---|---|---|---|
| abc478_c | std C | 54 | 54 | **全件一致** | partial / partial |
| abc479_c | ext C(proconio) | 51 | 51 | **全件一致** | failed / failed |
| abc482_d | std D | 42 | 42 | **全件一致** | partial / partial |
| abc484_c | std C | 45 | 45 | **全件一致** | partial / partial |

- 主判定スコープ(`function <crate>::main`)の代表値も一致。
  例: abc478_c は `abstract_steps`/`upper_bound`、
  `iteration_count`/`upper_bound` で
  `max(0, sym3 - 1) + max(0, sym12) + max(0, sym22) + (0 + 0)` を両者が返す。
- `io_summaries`/`io_assumptions` の件数も一致(abc478_c: 18/1)。
- ジョブは全件 job timeout(既定 300 s)内に `finished` で完了
  (最長でも約 22 s、後述 §3)。
- `--status`/`--no-wait`/`--cancel` の run ライフサイクル面も確認
  (`--no-wait` で submit → `--status` で finished report 取得)。

### TUI 同一結果について

TUI の SourceAnalysis 画面(問題一覧/問題画面で `s` → 画面内 `s` で
submit、`x` で cancel)は CLI と**同一の `source.analyze.status`
ペイロードの `report` を `source_report_lines` で描画**する
(`crates/ac/src/tui/view.rs`)。CLI の `render_source_analyze` も同じ
`SourceAnalyzeReport` を出力するため、データ経路は完全に同一であり、
上表の JSON 検証結果がそのまま TUI 表示内容に対応する。TUI は
ratatui/crossterm のインタラクティブ専用でヘッドレス dump モードが
ないため、実機での目視確認手順を残す:

1. `ac tui` を起動し、対象セッション(例: abc478 のワークスペース)を開く。
2. 問題一覧で問題を選択し `s` → SourceAnalysis 画面で `s`。
3. running → finished 後、extraction/binding/I/O/bounds セクションが
   CLI `--json` の `report` と同じ値を表示することを確認。
   (bounds が 50 件超のため画面はスクロール前提)

## 2. 検出した不具合(要フォローアップ)

### debug プロファイルでデーモンがスタックオーバーフローにより abort する

**再現**: `cargo build -p atcoder-cli`(dev プロファイル)の `ac` で
`ac analyze source c` を実行すると、submit 自体は成功するが解析
ワーカースレッド(`analyze_run::spawn` の `std::thread::spawn`、既定
スタック約 2 MiB)が深い再帰でスタックを使い果たし、プロセス全体が
`stack overflow, aborting`(SIGABRT)で落ちる。`catch_unwind` では
捕捉できない致命的エラーのため run は `timed_out` にもならず消失し、
後続の `--status` は `unknown analysis run` を返す。実コーパス問題で
3/3 再現。

**影響範囲**: dev ビルドを使う開発者・`ac tui` 経由を含むデーモン内
実行全般。リリース(最適化)ビルドでは同じ問題が完走することを確認
(§3)。`mise run check` のワークスペーステストは全て green
(パイプライン本体はテストスレッドの大きいスタックで実行されるため
顕在化しない)。

**本検証での回避**: デーモン起動環境に `RUST_MIN_STACK=67108864`
(64 MiB)を与えると spawn される全スレッドのスタックが拡大し、
debug ビルドでも完走する(採用して全計測を実施)。

**判定への影響**: ユーザーが触れるのは最適化ビルド(crates.io
`--release` / `cargo install`)であり、そこでは再現しない。ただし
debug ビルドでの `ac analyze source` は現状確実にデーモンを落とすため、
ワーカースレッドのスタックサイズ明示拡大などの修正 Issue を起票し、
リリースノート既知制限または v0.3.0 ブロッカー判断は別途行うことを
推奨する(本 Issue の範囲ではコードを変更しない)。

## 3. 性能実測

計測は `ac analyze source` の submit→finished を `--json`/`--status`
で観測した値。`.llbc` キャッシュは `~/.local/state/ac/cache/llbc`
(スナップショットダイジェストキー)。

| 条件 | 問題 | 結果までの時間 |
|---|---|---|
| release・キャッシュ温 | abc478_c / abc479_c | 約 0.5 s(CLI 全体 real 0.51–0.53 s) |
| release・キャッシュ冷 | abc482_d | 約 1.0 s(抽出 547 ms を含む全体) |
| debug(RUST_MIN_STACK 付き)・キャッシュ冷 | abc478_c | 約 1.0 s(抽出 587 ms) |
| debug・キャッシュ冷 | abc482_d | 約 22.5 s |
| debug・初回(ツールチェーン暖機込み) | abc478_c | 約 15–18 s |

- Charon 抽出自体は小規模問題で 0.5–0.6 s 程度。支配的なのは
  debug ビルドの lowering/binding/resource 各段(非最適化)であり、
  release では同一問題が約 20 倍高速。リリース物の体感は問題なし。
- **デーモン応答性**: 解析 run 実行中に別プロセスから `ac session list`
  / `ac daemon status` を発行し、即時応答(real 0.00 s)を確認。
  解析は run 専用スレッド + watchdog 構成(#218)で IPC ハンドラを
  占有しない。
- **メモリ**: 解析中のデーモン RSS を `ps` で 1–2 s 間隔サンプリング。
  観測ピーク約 240–247 MB(サンプリングのため真のピークはやや高い
  可能性)。常駐ベース約 15 MB + 解析ワークで +約 230 MB 程度。

## 4. 包括ゲート・回帰スモーク

- `mise run check`(= `validate:integration`): **全 green**
  (cargo fmt --check / clippy -D warnings / `cargo test --workspace`)。
  ac crate 190 テスト、全ワークスペース合格。
- RA1 系コマンドの実コマンド・スモーク(実 AtCoder/キャッシュデータ):

| コマンド | 結果 |
|---|---|
| `ac doctor` | 正常(外部ツール検出・デーモン running・data dir 書込可。credential store は keychain 承認待ちタイムアウトを報告 — 環境要因、既知) |
| `ac contest list`(実ネットワーク) | 正常(atcoder.jp のコンテスト一覧取得) |
| `ac problem get abc486_a` | 正常(問題メタ+文面、キャッシュ hit) |
| `ac algorithm test`(abc486_a ワークスペース) | 正常(build ok、samples 2/2 PASS) |
| `ac analyze spec build abc478_c` | 正常(spec 再構築、complete=true) |
| `ac analyze spec get` / `analyze max solve` / `analyze io generate` | 正常(spec 表示、max は変数無界で partial 結果=仕様通り、io skeleton 生成) |

回帰による既存機能の破壊は検出されなかった。

## 5. 既知の制限(リリース時に明記すべきもの)

- **proconio(ext)の I/O binding**: `input!` 等の外部クレート依存は
  binding `failed` となることがある(abc479_c で実測)。bounds 自体は
  driver と同一に得られるが、spec 結合証拠は弱い。
- **D 問の未証明ループ**: `while` 系・非アフィンガードのループは
  trip count が `unresolved`/`unknown` に落ち、部分結果に留まる
  (driver/ac-binding テスト `while_loop_trip_stays_unverified` 等で
  仕様化済み)。
- **i128 オーバーフロー**: 式・上界の整数表現に i128 を用いる経路が
  あり、極端な制約では飽和/unknown 化し得る(解析器の既知前提)。
- **TUI の網羅性**: SourceAnalysis 画面は bounds 全件をスクロール
  表示するのみで、フィルタ/ソート/差分表示はない。対話確認は手動。
- **debug ビルドのデーモン・スタックオーバーフロー**(§2):
  `ac analyze source` が dev プロファイルでデーモンを abort させる。
  リリースビルドでは未再現だが、開発・デバッグ用途では要注意。
- **`source.analyze.status` の `elapsed_ms`** は終端後も単調増加する
  (経過時間であり実行時間ではない。表示上の注意のみ)。

## 6. Go/No-Go 判定

**条件付き GO(v0.3.0 リリース候補として妥当)。**

- 実 CLI 経路で std 3 問・ext 1 問が完走し、JSON BoundResult が
  driver-ext2 と全件一致 — 受入条件の中核を満たす。
- 全ゲート green、RA1 回帰スモークに破壊なし。
- 性能はリリースビルドで実用上問題なし(温 0.5 s / 冷 ~1 s)。
- 唯一の実不具合(debug ビルドでのデーモン abort)はリリース物に
  影響しないが、**修正 Issue の起票とリリースノートへの既知制限
  記載を条件**とする。修正自体はワーカースレッドのスタックサイズ
  明示(例: `thread::Builder::stack_size`)で小さく済む見込み。
- PR #227(spike 記録)未マージのため、本記録は driver-ext2 の
  `.json` を一次証拠として参照している。#227 マージ後は参照先を
  spike 記録へ読み替えてよい。

# 既存環境からの移行

cargo-compete・ac-test・手動フローで AtCoder 競技プログラミングを
行ってきた環境を `ac` へ移行するための手順。コマンドの完全な
リファレンスは `docs/cli.md`、Algorithm フロー全体は
`docs/algorithm-flow.md` を参照。

## 前提

- `ac` を導入済みであること(README の「導入」節)。
- AtCoder の認証は `ac login` で行う。初回のブラウザ拡張設定は
  [`docs/install.md`](install.md#ブラウザ拡張の初回設定)を参照する。
  ブラウザで拡張機能を読み込み、有効化して AtCoder にログインする
  操作は利用者が行う。

## cargo-compete からの移行

### ワークスペースの adopt

cargo-compete の既存ワークスペース(`compete.toml` または問題
パッケージ群を持つディレクトリ)は `contest join` の
`--workspace` でそのまま取り込める。

```sh
ac contest join abc351 --workspace ~/contest/abc351
```

- 公式登録 → セッション作成 → ルール取得 → ワークスペース検出が
  1 コマンドで行われる。
- 既存のソース・`compete.toml` は一切上書きされない。
  `.ac/workspace.json` が追加され、ac のメタデータとして機能する。
- `--workspace` は所有プロジェクトルート(`<root>/.ac/project.json`)
  の内側だけを指せる。プロジェクト外の既存ディレクトリを使う場合は、
  先にそのディレクトリを `ac project init` でプロジェクトルートにするか、
  プロジェクト内へ移してから adopt する(#480)。
- `--workspace` を省略すると Algorithm は `<project>/<slug>/`、
  Heuristic は `<project>/.ac/workspaces/<slug>` に新規ワークスペースが
  生成される(#525)。既存 session や旧配置の
  `.ac/workspaces/<slug>` があればそちらを再利用する。ac が生成するツリーも
  「ルート Cargo ワークスペース + 問題別パッケージ」構造なので、
  `cargo build` / `cargo test` は cargo-compete と双方向で
  そのまま使える。
- `compete.toml` の `[template.new] dependencies`(proconio や
  itertools など各問題へ注入する定番クレート群)は adopt 時に
  `.ac/dependencies.toml` へ取り込まれ、以後 ac が生成する新規
  問題の `Cargo.toml` に `[dependencies]` として注入される。
  既存の問題 `Cargo.toml` は上書きされず、cargo-compete 側の
  `compete.toml` も変更されない。`.ac/dependencies.toml` が既に
  あれば取り込みは行わない。新規ワークスペースでも同じファイルを
  手で編集すれば依存を宣言できる(#119)。

### コマンド対応表

| cargo-compete | ac |
| --- | --- |
| `cargo compete new <contest>` | `ac contest join <slug>`(参加登録 + セッション + ワークスペース生成) |
| `cargo compete test` | `ac algorithm test`(`testcases/` のケースを一括実行。テスト内蔵実行の代替はこれを先に回す運用) |
| `cargo compete submit` | `ac submit preview` → `ac submit send --watch` |
| `cargo compete login` | `ac login`(公式ブラウザログイン。検証後にプロジェクトローカルの owner-only ファイルへ保存。ADR-0019) |
| testcase YAML の手動管理 | `testcases/` に `.in`/`.out` を置く、`ac algorithm cases --import <yaml>` で単一 YAML を取込、`ac algorithm cases --import-dir testcases --all` でワークスペース全問題の YAML を一括取込(#101) |

### ac が追加で提供するもの

- **セッション管理**: コンテスト単位のセッションが永続化され、
  公式時間窓・残時間・状態遷移を `ac session status` で追える。
- **対象解決**: `--session`/`--file`/カレントディレクトリの
  ヒントから操作対象を解決する。問題ディレクトリ内なら
  `submit` 系はソース引数なしで動く。
- **提出の安全性**: 送信バイト列を SHA-256 で固定し、intent を
  先に永続化して POST は 1 回だけ。応答不明時は自動再送せず、
  `submit status` が公式履歴との照合で結果を確定する。
  `submit list` で前回提出との差分も見える。
- **問題文の取得**: `ac problem get`/`copy`/`edit` で問題文・
  サンプル・クリップボードコピー・エディタ起動ができる。

### testcase YAML の一括移行(#101)

cargo-compete / ac-test が出力する `testcases/<alias>.yml` は、
adopt したワークスペースでは `ac algorithm cases --import-dir
testcases --all` 一発で全問題分を `.in`/`.out` に展開できる。

- 走査対象は 2 系統: ワークスペース直下の
  `testcases/<問題dir名>.{yml,yaml}`(cargo-compete の
  パッケージルート配置)と、各問題ディレクトリ内の
  `testcases/*.{yml,yaml}`。single-package ワークスペース
  (#522)では後者が単位の case root `testcases/<unit>/` 直下の
  YAML になる。
- 各ケースは単位の case root 配下の `<name>.in`/`.out` として
  書き込まれ(per_problem では `<問題>/testcases/`、
  single_package では `testcases/<unit>/`)、
  `ac algorithm test` がそのまま発見・実行する。`out` を持たない
  ケースは実行チェックのみ(出力照合なし)。
- 上書きポリシー: 同名ケースの `.in`/`.out` は再取込で上書き
  される(冪等)。YAML にないケースや YAML ファイル自体は変更
  されないため、cargo-compete 側の `cargo compete test` も
  従来どおり YAML を読み続けられる。
- 1 ファイルのパース失敗はその問題の `errors` に記録され、
  他の問題・他のファイルの取込は継続する。問題 dir 名に一致
  しないワークスペース直下の YAML は `unmatched` として報告
  される。

### cargo-compete との共存境界

- ac のワークスペースは「ルート Cargo ワークスペース + 問題別
  パッケージ」構成。cargo-compete が生成する「`compete.toml` +
  `src/bin/<alias>.rs` の単一パッケージ」構成とは別レイアウトで
  あり、ac は `compete.toml` を生成しない。
- 双方向の `cargo build` / `cargo test` 互換は維持される。
  ただし `cargo compete` サブコマンド(`cargo compete test` /
  `submit` / `new` など)との互換は対象外 — それらの役割は
  `ac algorithm test` / `ac submit` が担う。
- adopt は問題ディレクトリ(`Cargo.toml` + `src/` を持つ子
  ディレクトリ)を検出する。`src/bin/` 単一パッケージ型の
  cargo-compete ワークスペースは問題ディレクトリを持たないため、
  そのままの adopt はできない。testcase YAML の一括取込は
  ac レイアウトのワークスペースに対して行う。
- 依存注入の互換境界(#119): ac が `compete.toml` から読むのは
  adopt 時の `[template.new] dependencies` という**文字列 1 つ**
  のみである。TOML としてパースした上で `[dependencies]` テーブル
  本体として検証し、データとして `.ac/dependencies.toml` に保存
  する。`compete.toml` の他のキー(`[template]` の src、edition、
  profile、`open` コマンドなど)は解釈も実行もしない。逆に ac は
  `compete.toml` を生成・更新しないため、cargo-compete 側で依存を
  変更しても ac 側には自動反映されない — 反映するには
  `.ac/dependencies.toml` を編集する。

### 共存の指針

- adopt 後も `cargo` 系コマンドと `compete.toml` はそのまま使える。
  ac は `compete.toml` を生成しないが、存在は adopt 判定に使う。
- cargo-compete 側の testcase YAML は `algorithm cases --import`
  (単一)または `--import-dir --all`(一括)で `<name>.in`/`.out` に
  展開できる。移行は段階的に進めてよい。

## ac-test からの移行

ac-test(Tampermonkey userscript + Rust 製生成器)が担っていた
「問題ページからサンプル・ストレスケースを抽出して testcase YAML
に保存する」機能は、ac 側で次のように置き換わる。

- **ケース生成**: `ac algorithm cases` が問題文の入力形式・制約を
  解析し、決定論的なテストケースを `testcases/generated/` に
  生成する(Level-1 制約部分集合: 整数スカラー + 1 次元整数配列)。
  cargo-compete 形式の testcase YAML は `--import`(単一)または
  `--import-dir --all`(一括)で取り込めるため、ac-test が出力して
  いた YAML 資産はそのまま使える。
- **問題文取得**: DOM 抽出の userscript は不要になる。
  `ac problem get` が公式ページを取得して本文・サンプルを返し、
  `problem copy` がクリップボードへコピーする。数式・画像は
  テキストに縮退するため、正確なレイアウトは末尾の URL から
  ブラウザへ委譲する。
- **テスト実行**: `ac-test` の YAML は `testcases/` の
  `.in`/`.out` ペアとして `ac algorithm test` がそのまま実行する。

## 手動フローからの移行

ブラウザで問題を開き、エディタで書き、手動でテスト・提出して
いた運用は次のように対応する。

| 手動フロー | ac |
| --- | --- |
| 問題ページを開く | `ac problem get <id>`(本文・サンプル)または `problem edit` でエディタ起動 |
| 自分で入力を作って実行 | `ac algorithm run` / `testcases/` に `.in`/`.out` を置いて `ac algorithm test` |
| atcoder.jp の提出フォームに貼り付け | `ac submit preview` で送信内容を確認 → `ac submit send --watch` |
| 結果ページをリロードして確認 | `ac submit status --watch` / `ac submit list` |

## Heuristic コンテストについて

cargo-compete・ac-test は主に Algorithm コンテスト向けのツールで、
AHC 系のツール取得・シード管理・実験評価・候補比較・選択の
ワークフローは持たない。`ac` の `heuristic` コマンド群がこの
領域を担う。手順は README のクイックスタートと `docs/cli.md`
の heuristic 節を参照。

## ac ワークスペースの layout 移行(#522)

#522 以降に生成される Algorithm ワークスペースは single_package
layout(ルートが1つの Cargo package、`src/<unit>.rs` +
`testcases/<unit>/` + `.ac/units/<unit>/`)である。それ以前の
per_problem layout(問題ごとの Cargo package)や、cargo-compete
adopt で取り込んだ `src/bin/<task>.rs` 型のワークスペースは、
引き続きそのまま読み書きできる。単一 package へ揃えたい場合だけ、
利用者が明示的に移行を実行する。

```sh
cd <workspace またはその配下>
ac project migrate-layout            # 計画の preview(書き込みなし)
ac project migrate-layout --apply    # 実行
```

- 移行は非破壊: ソース・ケース・解析結果・binding は「移動」であり、
  コピーや削除は行わない。移行しきれなかった問題ディレクトリは
  backup dir(`<workspace>/.ac/migration/<timestamp>`、`--backup-dir`
  で変更可)の `units/` へまるごと残る。
- 宛先(`src/<unit>.rs`、`testcases/<unit>/` など)が異なる内容で
  既に存在する場合は conflict として報告し、`--apply` は書き込み前に
  拒否する。`src/<unit>.rs` が既に存在し、かつ内容が問題 dir の
  `main.*` と同一なら、そのファイルは移動済みとしてスキップされる。
- `unit_id`・official 付加・template pin は新しい binding
  (`.ac/units/<unit>/unit.json`)へ引き継がれる。`.ac/automation.json`
  の test history・generation 記録は workspace 直下に残るため
  失われない。ソースの SHA-256 も移動で変わらない。
- 実行後は source digest の入力パスが変わるため、各単位の自動準備が
  一度だけ再計算される(履歴の喪失ではない)。
- ルート `Cargo.toml` の意味は維持される(#526)。rewrite 時は各問題
  manifest の `[dependencies]`/`[dev-dependencies]`/`[build-dependencies]`
  ・プロジェクト template・旧ルート manifest の依存宣言をマージする
  (feature は union、同一要件は畳み込む)。過去の問題が個別に追加した
  依存が template の宣言で置き換わることはない。`edition` と
  `rust-version` は全問題で一致している必要があり、`[profile.*]`・
  `[patch.*]`・`[replace]` はそのまま引き継がれる。ビルドスクリプト・
  lib target・問題ごとの `[features]`・`src/bin`/`tests`/`examples`/
  `benches` の追加ターゲット・`[[bin]]` のパス不一致・
  `workspace = true` 継承依存など、単一 package で保持できない宣言は
  conflict として報告し、`--apply` は書き込み前に拒否する。
  ユーザー管理の `[package]` ルート manifest では、既に満たされている
  依存はそのまま残し、不足分だけを追記する。問題 dir を指している
  `[[bin]]` の `path` は新しいソース位置へ書き換えられる。
- preview の JSON 出力には `manifest` フィールドが含まれ、依存の
  マージ結果・edition/rust-version・保持されるテーブルを確認できる。
- rollback は git commit 済みなら `git restore`/`git clean` が簡単。
  非 git 環境では backup dir の `journal.json`・
  `Cargo.toml.before`・`workspace.json.before`・`units/` を使って
  手動で戻す。詳細は `docs/workspace-layout.md` の
  「レイアウト移行」を参照。

Heuristic(AHC)ワークスペースは per_problem layout が正本のため
移行対象外。

## プロジェクト所有境界と既存状態(#480)

ac が所有する状態・daemon 資源は、所有プロジェクトルート配下の
`.ac/` に閉じる。既存の cargo-compete/ac-test 資産そのものは移行
対象ではなく、ワークスペースとして adopt するか、プロジェクト内へ
置いて `--workspace` で指す。

旧バージョンがユーザー共通領域(`~/.local/state/ac` や `$XDG_*`)に
作った状態は自動では移行・削除・共有されない。新しい境界では
`ac project init` で作ったプロジェクトの `.ac/` が空の正本になる。
旧領域に残った session/submission 履歴や cache を引き継ぎたい場合も、
手動コピーではなく、必要な workspace/session を新しいプロジェクトで
再作成する運用とする(非破壊・明示的)。

## 注意点

- `ac` の認証情報はプロジェクトローカルの owner-only ファイルで保護する(ADR-0019)。
  OS credential store にはアクセスしない。ヘッドレス環境でも認証なしの公開経路は使える。
- 提出はバイト固定のため、`submit preview` 後にソースを編集すると
  `send` は拒否される。編集後は `preview` からやり直す。
- `ac-test` のストレスケース生成のうち、ac がまだ対応していない
  入力形式(実数・文字列・多次元配列など)は `algorithm cases` で
  `unsupported` として報告される。手動ケースとして `testcases/`
  に置けば `algorithm test` で実行できる。

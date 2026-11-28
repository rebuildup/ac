# 既存環境からの移行

cargo-compete・ac-test・手動フローで AtCoder 競技プログラミングを
行ってきた環境を `ac` へ移行するための手順。コマンドの完全な
リファレンスは `docs/cli.md`、Algorithm フロー全体は
`docs/algorithm-flow.md` を参照。

## 前提

- `ac` を導入済みであること(README の「導入」節)。
- AtCoder の認証は `ac auth import` で `REVEL_SESSION` cookie を
  取り込む。cargo-compete がブラウザ経由で保存していた cookie を
  そのまま使い回せる。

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
- `--workspace` を省略すると `<データ領域>/workspaces/<slug>` に
  新規ワークスペースが生成される。ac が生成するツリーも
  「ルート Cargo ワークスペース + 問題別パッケージ」構造なので、
  `cargo build` / `cargo test` は cargo-compete と双方向で
  そのまま使える。

### コマンド対応表

| cargo-compete | ac |
| --- | --- |
| `cargo compete new <contest>` | `ac contest join <slug>`(参加登録 + セッション + ワークスペース生成) |
| `cargo compete test` | `ac algorithm test`(`testcases/` のケースを一括実行。テスト内蔵実行の代替はこれを先に回す運用) |
| `cargo compete submit` | `ac submit preview` → `ac submit send --watch` |
| `cargo compete login` | `ac auth import`(`REVEL_SESSION` cookie の取り込み。OS キーリングに保存) |
| testcase YAML の手動管理 | `testcases/` に `.in`/`.out` を置く、または `ac algorithm cases --import <yaml>` で cargo-compete 形式 YAML を一括取込 |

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

### 共存の指針

- adopt 後も `cargo` 系コマンドと `compete.toml` はそのまま使える。
  ac は `compete.toml` を生成しないが、存在は adopt 判定に使う。
- cargo-compete 側の testcase YAML は `algorithm cases --import`
  で `<name>.in`/`.out` に展開できる。移行は段階的に進めてよい。

## ac-test からの移行

ac-test(Tampermonkey userscript + Rust 製生成器)が担っていた
「問題ページからサンプル・ストレスケースを抽出して testcase YAML
に保存する」機能は、ac 側で次のように置き換わる。

- **ケース生成**: `ac algorithm cases` が問題文の入力形式・制約を
  解析し、決定論的なテストケースを `testcases/generated/` に
  生成する(Level-1 制約部分集合: 整数スカラー + 1 次元整数配列)。
  cargo-compete 形式の testcase YAML は `--import` で取り込める
  ため、ac-test が出力していた YAML 資産はそのまま使える。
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

## 注意点

- `ac` の認証は OS キーリング経由で、平文ファイルへの退避は
  提供しない。ヘッドレス環境では `ac auth` が使えない。
- 提出はバイト固定のため、`submit preview` 後にソースを編集すると
  `send` は拒否される。編集後は `preview` からやり直す。
- `ac-test` のストレスケース生成のうち、ac がまだ対応していない
  入力形式(実数・文字列・多次元配列など)は `algorithm cases` で
  `unsupported` として報告される。手動ケースとして `testcases/`
  に置けば `algorithm test` で実行できる。

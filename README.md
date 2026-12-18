# ac

AtCoder 専用・CLI ファーストの統合競技プログラミング環境。
CLI 名は `ac` に確定。製品名・リポジトリ公開名は未確定。

Algorithm / Heuristic 両方の競技を同格の独立した基盤として扱う。
製品要求の正本は `docs/requirements/` を参照。

> v0.5.0 は crates.io と GitHub Release バイナリで公開する
> ローカルファースト再設計版。導入は後述。

## できること

- `ac get` / `ac join` / `ac test` / `ac submit` の問題中心コマンドで、
  問題の準備・ローカルテスト・安全な提出までを短い手順で行う
  (ログインなしの練習も可能)
- `ac login` で AtCoder 公式ログインページ経由の認証を行い、
  project-local credential store に保存する
- 上級者向けに `ac contest join` / `ac problem get` / `ac algorithm test` /
  `ac heuristic …` の階層コマンドも利用できる
- `ac submit preview` / `send --watch` / `status` / `list` で、
  送信バイトを SHA-256 で固定した安全な提出と結果追跡を行う
- `ac heuristic toolset|seeds|experiment|eval|compare|promote|submit`
  で AHC 系コンテストのツール取得・実験・評価・選択・提出を行う
- `ac tui` の全画面クライアントで、コンテスト参加から問題閲覧・
  テスト・提出追跡までをキーボード操作で完結できる
- `ac analyze spec build` / `ac analyze source` で問題仕様の
  構造化とソースの静的資源解析(実験的、後述)を行う
- セッションと提出履歴は所有プロジェクトの `.ac/` に永続化され、
  デーモンがオンデマンドで起動してプロジェクト単位の状態を管理する

コマンドの完全なリファレンスは `docs/cli.md` を参照。

## 対応環境

| OS | 状態 |
| --- | --- |
| macOS (arm64 / x86_64) | 対象。バイナリアセットあり・実機検証済み |
| Linux x86_64 | 対象。バイナリアセットあり・CI で検証 |
| Linux aarch64 | ソースからの `cargo install` 経路のみ(バイナリアセットなし) |
| WSL2 | Linux x86_64 としてサポート(実機検証は #465 スコープ) |
| Windows ネイティブ | **未サポート**。デーモン IPC が unix のみのため `ac daemon` 系コマンドは動作しない |

詳細と検証状況は `docs/platforms.md`、段階化の決定は
`docs/adr/ADR-0006-os-scope-phasing.md` を参照。

## 導入

### 前提

- Rust ツールチェーン(`rust-toolchain.toml` が version の正本。
  `mise` を使う場合は `mise install` で揃う)
- `git`
- AtCoder 認証は project-local の credential file
  (`<project>/.ac/credentials/`)で動作する。OS の資格情報ストアは
  使わない(ADR-0019)

### ビルドと配置

GitHub Release のビルド済みバイナリが最短経路(macOS arm64/x64、
Linux x64 の `ac-<target>.tar.gz` + `.sha256`):

```sh
tar -xzf ac-aarch64-apple-darwin.tar.gz   # 対象 platform のアセット
./ac --version                          # ac 0.5.0
```

crates.io / ソースからの導入:

```sh
cargo install atcoder-cli   # crates.io から ac バイナリが入る(v0.2.0〜)
# 開発・旧版はソースから:
cargo install --path crates/ac   # ~/.cargo/bin/ac に入る
# または
cargo build --release            # target/release/ac
```

`cargo install --path` は git clone したリポジトリ内で実行する。
crates.io 上のパッケージ名は `atcoder-cli` で、CLI 名 `ac` は
変わらない(ADR-0011)。

利用者として競技プロジェクトへ導入する場合の正本は
`docs/install.md`(プロジェクトの `mise.toml` 宣言による
プロジェクトローカル導入。グローバル導入は必須ではない)。

### 診断

```sh
ac doctor
```

外部ツール(rustc/cargo/g++ 等)の検出、デーモンの到達性、
プロジェクト `.ac` 領域の書き込み可否、credential store の状態をまとめて
報告する。デーモンが落ちていても `doctor` 自体はスポーンせず動く。

### 認証

AtCoder の公式操作にはログインセッションが必要。通常は `ac login` を
使う。ac が「ac AtCoder session bridge」拡張機能を project の
`.ac/browser-extension/` へ書き出し、検出した既定ブラウザの拡張機能
ページと AtCoder の公式ログインページを開く。利用者が拡張機能を
ブラウザへ読み込み、有効化して AtCoder にログインすると、ac が
project-local credential store に保存する。ブラウザでの読み込みと
ログインは利用者が操作する。詳しい手順と拡張機能ページの URL は
[`docs/install.md`](docs/install.md#ブラウザ拡張の初回設定)を参照。
TUI の sign-in 画面にも同じ手順が表示される。

```sh
ac login           # 公式ブラウザログイン → 検証 → project-local store へ保存
ac auth status     # 保存状態とライブ確認(/settings)を表示
```

セッション値は引数・ログ・出力に表示されない。期限切れ時も
`ac login` で再認証する。`ac doctor` は credential store と
extension ファイルの staged 状態を報告する。これはブラウザへの
インストールや接続状態の確認ではない。詳細は `docs/cli.md` の auth
節を参照。

## クイックスタート

デーモン機能を使うコマンドは、初回実行時に `ac daemon` が
自動起動される。状態確認だけなら `ac daemon status`。

まず競技プロジェクトのルートで一度だけ `ac project init` を実行し、
`.ac/project.json` を作る(#480)。ac の状態・デーモン・cache は
すべてそのプロジェクト配下の `.ac/` に閉じる。プロジェクト外から
操作する場合だけ `ac --project <path> ...` を付ける。

### Algorithm コンテスト

問題中心の短いコマンドが基本経路。ログインなしの練習もそのまま
進められる。コンテストの URL や slug はそのまま渡せる。

```sh
ac project init                        # 競技プロジェクトのルートで一度だけ
ac get https://atcoder.jp/contests/abc351/tasks/abc351_a
# ↑ 問題文・サンプル・雛形を ./abc351_a に準備(ネットワークのみ、
#   公式登録・ログインは不要)

cd abc351_a
ac test                                # サンプル等を一括実行
ac edit                                # src を $EDITOR で開く
ac run                                 # 標準入力からの単発実行
ac submit preview                      # 送信内容(言語・SHA-256)を確認
ac submit send --watch                 # 送信して終端状態まで追跡
```

コンテスト全体をまとめて準備する場合:

```sh
ac join abc351                         # practice 参加で ./abc351 を準備
cd abc351 && ac test a                 # 問題 a をテスト
```

カレントディレクトリを動かさずに操作することもできる
(例: `ac test abc351 a`。`ac join` で作ったセッションの問題なら
`ac submit abc351 a` で preview→確認→送信まで行える)。

対話型に進めたい場合は `ac tui`(引数なしの `ac` も同じ)で
全画面クライアントを起動できる(Unix 系のみ)。Find contest /
Get problem から問題選択・テスト・提出までをキーボード操作で
行い、内部では CLI と同じ `ac-ipc` 契約だけを使う。

上級者向けの階層コマンド(`ac contest …` / `ac problem …` /
`ac algorithm …` / `ac submit preview|send|list` 等)も利用できる。
完全なリファレンスは `docs/cli.md` を参照。

### Heuristic コンテスト(AHC 等)

`ahc*` で始まる slug は `ac join` が自動的に heuristic
セッションとして扱う(それ以外は `--kind heuristic` を明示)。
ツールセット・シード集合・実験が 1 つずつの間は ID の再入力なしで
連鎖できる。

```sh
ac join ahc001                            # heuristic セッション + ワークスペース

ac heuristic toolset prepare --problem a \
    --score-direction max --score-kind absolute   # 公式ツールを取得・ビルド・永続化
ac heuristic seeds define --kind eval --range 1 100 1
ac heuristic experiment define exp-1 --seed-set <SEED_SET_ID> \
    --candidate src/main.rs           # bare PATH はファイルステムが候補 id になる

ac heuristic eval                      # 非同期評価(--wait で同期モード)
ac heuristic eval --status             # 進捗確認、--cancel で中断
ac heuristic compare                   # 候補 vs ベースラインの同一シード比較
ac heuristic promote main              # 候補を選択としてピン留め
ac heuristic submit                    # promote 済み候補を提出
ac submit status --watch               # 提出結果を終端まで追跡
```

`--toolset`・`--contest`・実験 ID は、対象が 1 つに定まる場合は
省略できる。全フラグと IPC メソッドは `docs/cli.md` の heuristic
節を参照。

## 既存環境からの移行

cargo-compete のワークスペース adopt、ac-test の testcase YAML
取込、手動フローからの置き換え指針は `docs/migration.md` に
まとめてある。

## ドキュメント

利用者向け:

- `docs/cli.md` — 全コマンド・IPC メソッド・終了コードの正本
- `docs/algorithm-flow.md` — Algorithm 競技フローの手順書
- `docs/migration.md` — cargo-compete / ac-test / 手動フローからの移行
- `docs/workspace-layout.md` — 生成されるワークスペース構造
- `docs/platforms.md` — 対応 OS と既知の制約

開発者・要求の正本:

- `docs/requirements/` — 製品要求・ユースケース・品質受入の正本
- `docs/adr/` — 設計判断の記録
- `docs/verification/` — 縦スライス検証の証跡
- `AGENTS.md` / `CONTRIBUTING.md` / `docs/development.md` — 開発フロー

## 既知の制限

- Windows ネイティブは未サポート(Phase 2 以降)。WSL2 は Linux と
  して動くが一部実機検証が残る。
- `ac results list/show` は未実装スタブ(#34)。
- `ac analyze`(ソース静的資源解析)は**実験的**機能。自動で
  有用な上界を導くことはまだ達成しておらず(受入基準 AC-19 は
  未達、別系統で継続中)、結果には保証種別・仮定・coverage・
  仕様相関の検証状態が表示される。通常の競技操作
  (参加・問題取得・テスト・提出)に Charon 等の解析ツールは
  不要で、解析を使わない限り導入も不要。
- 解析 run のキャンセルは Charon コンパイル実行中にのみ有効で、
  lowering/binding 等の後段フェーズでは効かない。代わりに
  ジョブ全体の壁時計予算(既定 300 秒)が `timed_out` で打ち切る。
- 実 atcoder.jp に対する動作は fixture ベースの E2E と実サイト
  検証記録(`docs/verification/`)に基づく。認証済みの実提出は
  利用者自身の操作でのみ行われる。
- OS キーリングが使えない環境では AtCoder 認証が利用できない。

## リポジトリ構成

```text
crates/ac/          # CLI バイナリ(パッケージ名 atcoder-cli、実行名 ac)
crates/ac-*/        # domain ライブラリ群(session/daemon/ipc/algorithm/heuristic 等)
docs/               # canonical product & engineering documents
quality/            # machine-readable quality gate profile
.agents/skills/     # vendored project-local agent skills
skills-lock.json    # skill source / revision lock
```

# ac

AtCoder 専用・CLI ファーストの統合競技プログラミング環境。
CLI 名は `ac` に確定。製品名・リポジトリ公開名は未確定。

Algorithm / Heuristic 両方の競技を同格の独立した基盤として扱う。
製品要求の正本は `docs/requirements/` を参照。

> 開発中のプロダクトであり、配布バイナリはまだ提供していない。
> ソースからビルドして利用する(後述)。

## できること

- `ac contest join` で公式参加登録・セッション作成・ルール取得・
  ワークスペース生成までを一括で行う
- `ac problem get` / `copy` / `edit` で問題文の取得・クリップボード
  コピー・エディタ起動を行う
- `ac algorithm test` / `cases` / `run` でローカルテストと
  テストケース生成を行う
- `ac submit preview` / `send --watch` / `status` / `list` で、
  送信バイトを SHA-256 で固定した安全な提出と結果追跡を行う
- `ac heuristic toolset|seeds|experiment|eval|compare|promote|submit`
  で AHC 系コンテストのツール取得・実験・評価・選択・提出を行う
- セッションと提出履歴はローカルに永続化され、デーモンが
  オンデマンドで起動して状態を管理する

コマンドの完全なリファレンスは `docs/cli.md` を参照。

## 対応環境

| OS | 状態 |
| --- | --- |
| macOS (arm64 / x86_64) | 対象。実機検証済み |
| Linux (x86_64 / aarch64) | 対象。CI で検証 |
| WSL2 | Linux としてサポート(一部実機検証が残る) |
| Windows ネイティブ | **未サポート**。デーモン IPC が unix のみのため `ac daemon` 系コマンドは動作しない |

詳細と検証状況は `docs/platforms.md`、段階化の決定は
`docs/adr/ADR-0006-os-scope-phasing.md` を参照。

## 導入

### 前提

- Rust ツールチェーン(`rust-toolchain.toml` が version の正本。
  `mise` を使う場合は `mise install` で揃う)
- `git`
- OS の資格情報ストア(keyring)。ヘッドレス環境などで利用できない
  場合は AtCoder 認証が使えない(平文ファイルへの退避はしない)

### ビルドと配置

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

### 診断

```sh
ac doctor
```

外部ツール(rustc/cargo/g++ 等)の検出、デーモンの到達性、
データディレクトリの書き込み可否、認証ストアの状態をまとめて
報告する。デーモンが落ちていても `doctor` 自体はスポーンせず動く。

### 認証

AtCoder の公式登録・提出には `REVEL_SESSION` セッション cookie が
必要。パスワードログインは Cloudflare Turnstile で不可能なため、
ブラウザでログインして cookie 値を取り込むのが唯一の経路。

```sh
# ブラウザで https://atcoder.jp にログインし、
# 開発者ツール等で REVEL_SESSION cookie の値をコピーしてから:
ac auth import     # 対話プロンプト、または stdin へパイプで貼り付け
ac auth status     # 保存状態とライブ確認(/settings)を表示
```

cookie 値は引数・ログ・出力のいずれにも現れない。期限切れ時は
`ac auth status` が案内する手順で再取り込みする。詳細は
`docs/cli.md` の auth 節を参照。

## クイックスタート

デーモン機能を使うコマンドは、初回実行時に `ac daemon` が
自動起動される。状態確認だけなら `ac daemon status`。

### Algorithm コンテスト

```sh
ac contest list                        # 開催中・参加可能なコンテスト
ac contest join abc351                 # 公式登録 + セッション + ワークスペース生成
# slug の代わりに atcoder.jp のコンテスト URL もそのまま渡せる

ac problem list                        # 問題一覧
ac problem get a                       # 問題文・サンプル・制限を表示
ac problem edit                        # 問題の src/main.rs をエディタで開く

ac algorithm test                      # サンプル+手動+生成ケースを一括実行
ac algorithm cases                     # テストケース生成(Level-1)や YAML 取込
ac algorithm run                       # 標準入力からの単発実行

ac submit preview                      # 送信内容(問題・言語・SHA-256)を確定
ac submit send --watch                 # 送信して終端状態まで結果を追跡
ac submit list                         # 提出履歴と前回との差分
```

問題ディレクトリ内のターミナルからなら、ソース引数なしで
`submit` 系が動く。詳細な手順は `docs/algorithm-flow.md`。

対話型に進めたい場合は `ac tui` で全画面クライアントを起動できる
(Unix 系のみ)。コンテスト選択から問題表示・テスト実行・提出追跡までを
キーボード操作で行い、内部では CLI と同じ `ac-ipc` 契約だけを使う。

### Heuristic コンテスト(AHC 等)

`ahc*` で始まる slug は `contest join` が自動的に heuristic
セッションとして扱う(それ以外は `--kind heuristic` を明示)。
ツールセット・シード集合・実験が 1 つずつの間は ID の再入力なしで
連鎖できる。

```sh
ac contest join ahc001                 # heuristic セッション + ワークスペース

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
- 実 atcoder.jp に対する動作は fixture ベースの E2E と部分的な
  実機確認に基づく。最新の検証状況は `docs/verification/` を参照。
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

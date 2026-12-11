# インストールと導入後確認

crates.io 公開版 `ac` の導入手順。公開体制の決定は ADR-0011、
リリース手順は `docs/release.md` を参照。

## 前提

- Rust toolchain は不要(crates.io のビルド済みバイナリを入れる)
- `git`
- AtCoder 認証は project-local の credential file
  (`<project>/.ac/credentials/`)で動作し、OS の資格情報ストアは
  使わない(ADR-0019)。ヘッドレス環境でも `ac login` のブラウザ
  連携が使える

## プロジェクトへの導入(正本)

ac はユーザー全体のグローバルアプリケーションではなく、競技
プログラミングプロジェクトにローカル導入するツールである(#480)。
導入の正本は利用者プロジェクトのツール宣言であり、プロジェクト
ごとに版を選択できる。mise を使う場合はプロジェクトの
`mise.toml` に宣言する:

```toml
[tools]
"cargo:atcoder-cli" = "0.4.0"
```

`mise install` でそのプロジェクト専用の版が入り、
`mise exec -- ac ...` または mise の activate 済みシェルから
`ac` を実行できる。`mise.lock` があれば版が固定される。
共有パッケージキャッシュ(cargo registry 等)はツールマネージャ
自身の領域であり、ac のプロジェクトデータとは別物である。

crates.io 未公開の commit を試す場合は git rev を直接宣言
できる(ソースからビルドされるため初回は時間がかかる):

```toml
[tools]
"cargo:https://github.com/rebuildup/ac[crate=atcoder-cli]" = "rev:<commit-sha>"
```

グローバル導入は必須ではない。`mise use -g cargo:atcoder-cli`
や `cargo install` + PATH/profile 変更は、複数プロジェクトで
同じ版を使い回す場合の便宜的な経路としてのみ案内する。
ac 自体はグローバル daemon やユーザー共通 state を要求しない。

## cargo から導入(代替経路)

```sh
cargo install atcoder-cli          # 最新版
cargo install atcoder-cli --version 0.2.0   # 版固定
```

`~/.cargo/bin/ac` に `ac` バイナリが入る。crates.io 上の
パッケージ名は `atcoder-cli`、CLI 名は `ac`。

## mise から導入(代替経路)

mise の `cargo:` backend 経由で同じ crates.io パッケージを
グローバルに入れられる:

```sh
mise use -g cargo:atcoder-cli
```

## 対応 OS

| OS | 状態 |
| --- | --- |
| macOS (arm64 / x86_64) | 対象。実機検証済み |
| Linux (x86_64 / aarch64) | 対象。CI で検証 |
| WSL2 | Linux としてサポート。`cargo install` は WSL 内で実行する |
| Windows ネイティブ | 対象。デーモン IPC は named pipe で実装(#465)。ジョブ実行の隔離は unix より限定的(ADR-0006 Phase 2) |

WSL では Windows 側ではなく WSL ディストリビューション内で
インストール・実行する。`/mnt/c` 配下のワークスペースは
パス変換の問題があるため、WSL 内 FS に置く前提
(`docs/platforms.md` の WSL 節を参照)。

## 導入後確認

```sh
ac --version    # ac 0.2.0
ac doctor       # 外部ツール・daemon・プロジェクト .ac 領域・認証ストアの診断
```

`ac doctor` が正常なら、競技プロジェクトのルートで一度だけ
`ac project init` を実行して `.ac/project.json` を作る(#480)。
以降の `contest join` / `session create` / `submit` などの状態と
デーモンはすべてそのプロジェクト配下の `.ac/` に閉じる。
`ac project init` 以外のコマンドはプロジェクト未確定の場所では
永続状態を作らず失敗する。詳細は `docs/cli.md` の
「プロジェクト所有境界」を参照。

その後は README のクイックスタート
(contest join → problem get → algorithm test → submit)に進める。
AtCoder の公式操作には `ac login` でのブラウザ認証が必要
(README「認証」節)。通常経路は「ac AtCoder session bridge」
browser extension の install で、`ac login --export-extension <dir>`
が同梱ファイルを書き出す。書き出した directory を browser の
extension ページで load unpacked する。extension を使えない環境では
`ac login --print-userscript` の出力を Tampermonkey の新規 script
へ貼り付ける上級 fallback がある。

## `ac` がシステムコマンドへ解決される場合

macOS にはログイン時間集計用の `/usr/sbin/ac` がある。`ac login`
が `total ...` だけを出力して終了するときは、AtCoder CLI ではなく
そのシステムコマンドを実行している。`command -v ac` と
`ac --version` を確認し、AtCoder CLI の `ac` が version を返す
ことを確かめる。mise shim が tool を active として解決できない
環境では、意図しない `ac` へ到達することがある。開発版を試す
場合は `cargo install --path crates/ac` で `~/.cargo/bin/ac` を
作るか、ビルド済みバイナリを直接実行する。

## デーモンとのバージョン整合

`ac` は必要に応じて `ac-daemon` を同じバイナリから自動起動する。
crates.io 版を更新した場合、旧バージョンの daemon が残っていると
`ac daemon restart` で新バイナリへ交代させる。`ac doctor` の
daemon 項で到達性を確認できる。

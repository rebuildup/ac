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

## ビルド済みバイナリから導入(推奨)

GitHub Release に対象 platform ごとのアーカイブと `.sha256`
sidecar を同梱する。アセット名は POSIX が `ac-<target>.tar.gz`、
Windows が `ac-<target>.zip`:

| アセット | target |
| --- | --- |
| `ac-x86_64-unknown-linux-gnu.tar.gz` | Linux x64 |
| `ac-aarch64-apple-darwin.tar.gz` | macOS arm64 |
| `ac-x86_64-apple-darwin.tar.gz` | macOS x64 |
| `ac-x86_64-pc-windows-msvc.zip` | Windows x64 |

```sh
# release ページから対象アセットを取得し、checksum を検証して展開する
tar -xzf ac-aarch64-apple-darwin.tar.gz
./ac --version    # ac 0.5.0
```

Windows では zip を展開して `ac.exe` を PATH の通った場所へ置く。
Windows ネイティブアセットは x64 のみで、実機での動作検証は
まだ完了していない(`docs/platforms.md` 参照)。Windows で
検証済み環境が必要な場合は WSL 内に linux-x64 版を入れる
(後述)。

プロジェクトのツール宣言に GitHub Release アセットを直接
指す mise github backend も使える。アセットが platform ごとに
異なるため `platforms` で `asset_pattern` を切り替える:

```toml
[tools."github:rebuildup/ac"]
version = "0.5.0"

[tools."github:rebuildup/ac".platforms]
macos-arm64 = { asset_pattern = "ac-aarch64-apple-darwin.tar.gz" }
macos-x64 = { asset_pattern = "ac-x86_64-apple-darwin.tar.gz" }
linux-x64 = { asset_pattern = "ac-x86_64-unknown-linux-gnu.tar.gz" }
windows-x64 = { asset_pattern = "ac-x86_64-pc-windows-msvc.zip" }
```

## プロジェクトへの導入(正本)

ac はユーザー全体のグローバルアプリケーションではなく、競技
プログラミングプロジェクトにローカル導入するツールである(#480)。
導入の正本は利用者プロジェクトのツール宣言であり、プロジェクト
ごとに版を選択できる。mise を使う場合はプロジェクトの
`mise.toml` に宣言する:

```toml
[tools]
"cargo:atcoder-cli" = "0.5.0"
```

`mise install` でそのプロジェクト専用の版が入り、
`mise exec -- ac ...` または mise の activate 済みシェルから
`ac` を実行できる。`mise.lock` があれば版が固定される。
共有パッケージキャッシュ(cargo registry 等)はツールマネージャ
自身の領域であり、ac のプロジェクトデータとは別物である。
ビルド済みバイナリを使う場合は `cargo:` backend の代わりに
前節の mise github backend 宣言を使う。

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
| macOS (arm64 / x86_64) | 対象。バイナリアセットあり・実機検証済み |
| Linux x86_64 | 対象。バイナリアセットあり・CI で検証 |
| Linux aarch64 | ソースからの `cargo install` 経路のみ(バイナリアセットなし) |
| WSL2 | Linux x86_64 としてサポート。アセットまたは `cargo install` を WSL 内で実行する |
| Windows x64 ネイティブ | 開発中。named pipe IPC はコード上実装済み(#465)で、バイナリアセット(x64 のみ)あり。ただし実機未検証のため正式サポート対象外 |
| Windows ARM64 | アセットなし。WSL またはソースからの `cargo install` 経路 |

WSL では Windows 側ではなく WSL ディストリビューション内で
インストール・実行する。`/mnt/c` 配下のワークスペースは
パス変換の問題があるため、WSL 内 FS に置く前提
(`docs/platforms.md` の WSL 節を参照)。

## 導入後確認

```sh
ac --version    # ac 0.5.0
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
(README「認証」節)。初回は以下の手順で拡張機能を読み込み、ブラウザ
上で自分で有効化する。`ac` は既存ブラウザ設定を変更しない。

### ブラウザ拡張の初回設定

1. 競技プロジェクトのルートで `ac login` を実行する。
2. `ac` が「ac AtCoder session bridge」拡張機能を
   `<project>/.ac/browser-extension` に書き出し、検出したブラウザの
   拡張機能ページと `https://atcoder.jp/login` を開く。端末に表示された
   `extension files:` の絶対パスを確認する。
3. 下表のページで Developer mode を有効にし、**Load unpacked** を選ぶ。
   端末に表示された絶対パスのフォルダを選択する。macOS のファイル選択
   画面では `Cmd+Shift+G` を押し、パスを貼り付けて移動できる。
4. **ac AtCoder session bridge** が一覧に表示され、有効になっていること
   を確認する。すでに開いていた AtCoder タブがあれば再読み込みする。
5. ブラウザ上で AtCoder に通常どおりログインする。`ac` が拡張機能との
   接続を確認し、セッションを検証してこのプロジェクトへ保存する。

| ブラウザ | 拡張機能ページ |
| --- | --- |
| Chrome | `chrome://extensions` |
| Microsoft Edge | `edge://extensions` |
| Vivaldi | `vivaldi://extensions` |
| Brave | `brave://extensions` |
| Arc | `arc://extensions` |
| Opera | `opera://extensions` |

Safari はこの拡張機能に対応していない。対応ブラウザで設定する。
ブラウザ側で拡張機能を読み込み、有効化し、AtCoder にログインする
操作は利用者自身が行う。`ac doctor` は拡張機能ファイルが project に
用意されていることを診断するが、ブラウザへのインストールや接続済み
であることは示さない。

拡張機能が 90 秒以内に検出されない場合、`ac login` は残り 10 分を
待たずに終了し、拡張機能のパスと再実行手順を表示する。上表のページで
設定を終え、開いたままの AtCoder タブを再読み込みしてから
`ac login` を再実行する。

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

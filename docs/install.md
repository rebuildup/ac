# インストールと導入後確認

crates.io 公開版 `ac` の導入手順。公開体制の決定は ADR-0011、
リリース手順は `docs/release.md` を参照。

## 前提

- Rust toolchain は不要(crates.io のビルド済みバイナリを入れる)
- `git`
- OS の資格情報ストア(keyring)。ヘッドレス環境では AtCoder 認証が
  使えない。詳細は `docs/platforms.md`

## cargo から導入

```sh
cargo install atcoder-cli          # 最新版
cargo install atcoder-cli --version 0.2.0   # 版固定
```

`~/.cargo/bin/ac` に `ac` バイナリが入る。crates.io 上の
パッケージ名は `atcoder-cli`、CLI 名は `ac`。

## mise から導入

mise の `cargo:` backend 経由で同じ crates.io パッケージを入れられる:

```sh
mise use -g cargo:atcoder-cli
# プロジェクト単位なら mise.toml の [tools] に cargo:atcoder-cli を追加
```

## 対応 OS

| OS | 状態 |
| --- | --- |
| macOS (arm64 / x86_64) | 対象。実機検証済み |
| Linux (x86_64 / aarch64) | 対象。CI で検証 |
| WSL2 | Linux としてサポート。`cargo install` は WSL 内で実行する |
| Windows ネイティブ | 未サポート(デーモン IPC が unix のみ) |

WSL では Windows 側ではなく WSL ディストリビューション内で
インストール・実行する。`/mnt/c` 配下のワークスペースは
パス変換の問題があるため、WSL 内 FS に置く前提
(`docs/platforms.md` の WSL 節を参照)。

## 導入後確認

```sh
ac --version    # バージョンを表示
ac doctor       # 外部ツール・daemon・データ dir・認証ストアの診断
```

`ac doctor` が正常なら、以降は README のクイックスタート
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

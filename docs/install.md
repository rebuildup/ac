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
AtCoder の公式操作には `ac auth import` での cookie 取り込みが
必要(README「認証」節)。

## デーモンとのバージョン整合

`ac` は必要に応じて `ac-daemon` を同じバイナリから自動起動する。
crates.io 版を更新した場合、旧バージョンの daemon が残っていると
`ac daemon restart` で新バイナリへ交代させる。`ac doctor` の
daemon 項で到達性を確認できる。

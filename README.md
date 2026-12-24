# atc

AtCoder の Rust 向け CLI・TUI です。問題文はブラウザで読み、解答はいつものエディタで書きます。ターミナルではサンプルの実行、出力の比較、提出、判定の確認ができます。

**1 コンテストが 1 つの Cargo プロジェクトです。** A 問題の解答は `abc350/src/a.rs` に、B 問題は `abc350/src/b.rs` に置き、ケースと問題情報は `abc350/cases/a/` にまとめます。コンテストのフォルダだけを取り出しても、Cargo でビルド・実行できます。

[配布ファイル](https://github.com/rebuildup/atc/releases) · [crates.io](https://crates.io/crates/atcoder-cli) · [TUI のキー操作](#tui) · [旧版からの移行](#migration)

## インストール

サンプルの実行には Rust と Cargo が必要です。バイナリは macOS（Apple Silicon / Intel）、Linux（x86_64）、Windows（x86_64）向けに配布します。

### mise でプロジェクトごとに導入する

複数のコンテストを置く作業ディレクトリを一つ作ります。すでにある場合はその中で始めてください。

```sh
mkdir atcoder
cd atcoder
```

[Releases](https://github.com/rebuildup/atc/releases) で利用する版を選び、次を実行します。

| 利用する版 | 作業ディレクトリで実行 |
| --- | --- |
| v3.0.0 | `mise use github:rebuildup/atc@3.0.0` |
| v2.1.1 | `mise use github:rebuildup/ac@2.1.1` |
| v2.1.0 | `mise use github:rebuildup/ac@2.1.0` |

v3.0.0 以降の実行ファイル名は `atc`、v2.1.x 以前は `ac` です。`mise` を有効にしたシェルで `atc --version`(旧版は `ac --version`)を実行し、選んだ版を確認します。別のコマンドが起動する場合は `mise exec -- atc --version` で確認できます。

### Cargo で導入する場合

パッケージ名は [`atcoder-cli`](https://crates.io/crates/atcoder-cli)、実行ファイル名は `atc` です。crates.io の同名パッケージ `atc` は別のプロジェクトです。以下でバージョンを指定できます。

```sh
cargo install atcoder-cli --version 3.0.0 --locked
```

## 過去問を解く

まずはログインせず、[ABC350 A](https://atcoder.jp/contests/abc350/tasks/abc350_a) のサンプルを試します。以下は作業ディレクトリの直下で実行します。

```sh
atc init
atc doctor
atc join abc350_a
nvim abc350/src/a.rs
```

`nvim` は好きなエディタに置き換えられます。解答を書いて保存したら、同じディレクトリから実行します。

```sh
atc test abc350_a
atc test abc350_a --case 1
```

コンテスト全体を準備するには `atc join abc350` を使います。次のコンテストも同じ場所で `atc join abc351` と実行できます。

```text
atcoder/
├── .ac/                  設定、セッション、実行結果
├── abc350/
│   ├── Cargo.toml
│   ├── src/
│   │   ├── a.rs
│   │   └── b.rs
│   └── cases/
│       └── a/
│           ├── sample_1.in
│           ├── sample_1.out
│           └── problem.json
└── abc351/
    ├── Cargo.toml
    └── src/a.rs
```

`abc350/cases/a/` に移動すると、引数なしの `atc test` でその問題を実行できます。作業ディレクトリに複数の A 問題がある場合は、`abc350_a` のように問題を指定してください。

> **レイアウトについて**:v2.1.0 で問題レイアウトが `src/<label>.rs` + `cases/<label>/` に変わりました。公開済みの v2.0.0(実行ファイル名 `ac`)で `ac join` すると `<label>/main.rs` + `<label>/cases/` 形式で生成され、v2.0.0 の package は v2.1.0 では拒否されます。[移行手順](#migration) を参照してください。

### Cargo だけで実行する

`abc350/` に移動し、入力を渡して標準出力を確認します。親の `.ac/` や `atc` コマンドは不要です。

```sh
cargo run --quiet --bin a < cases/a/sample_1.in
```

PowerShell では次のように入力を渡せます。

```powershell
Get-Content -Raw cases/a/sample_1.in | cargo run --quiet --bin a
```

<a id="tui"></a>

## TUI

作業ディレクトリで `atc` を引数なしで起動します。別ペインでエディタや `atc test` を使いながら、TUI で進捗とテスト結果を確認できます。常駐デーモンは不要です。

| キー | 操作 |
| --- | --- |
| `↑` / `↓` または `k` / `j` | 問題を選択 |
| `o` / `O` | 問題文 / 順位表をブラウザで開く |
| `t` / `r` | サンプルを実行 / 問題データを再取得 |
| `s` | 選択した問題の提出確認を開く |
| `c` | コンテストの切り替え・開始待ち（Watch-Join） |
| `u` | プロフィール・レート計算 |
| `Ctrl+P` または `:` | コマンドパレット |
| `,` / `?` | 設定 / ヘルプ |
| `q` / `Ctrl+C` | 終了 |

## ログインと提出

1. 作業ディレクトリで `atc login` を実行します。
2. 初回は Chrome の `chrome://extensions` でデベロッパーモードを有効にし、「パッケージ化されていない拡張機能を読み込む」から表示された `.ac/browser-extension/` を選びます。
3. 拡張機能を読み込んだブラウザで、端末に表示されたペアリング URL を開き、AtCoder へのログインを完了します。端末で接続結果を確認してください。

**次のコマンドは AtCoder に実際に提出します。** 問題と保存済みの解答を確認し、提出するときだけ実行してください。提出後は判定結果を待ちます。

```sh
atc submit abc350_a
```

セッションは `.ac/credentials/session.json` に保存されます。ペアリング URL やセッションファイルは共有しないでください。`atc logout` で保存済みのセッションを破棄できます。

## 困ったとき

- **別の `atc` が起動する**　PATH 上に同名の別ツール(例: Debian `bsdgames` の `atc`、AtCoder 向けの別 CLI `DuGlaser/atc`)があると競合することがあります。まず shell でどの実行ファイルが解決されるか確認してください — PowerShell なら `Get-Command atc`、POSIX shell なら `type -a atc` です。意図したバイナリのパスと `atc --version` の出力を確認してから `atc doctor` を実行します(別ツールが先に解決されている場合、そのツールの `doctor` ではなくパスを直してください)。`atc doctor` の `binary` 項目でも PATH 上の `atc` 解決結果と競合を一覧できます。
- **Cargo が見つからない**　`atc test` と同じシェルで `cargo --version` と `rustc --version` を確認します。mise 経由のときだけ失敗する場合は `mise exec -- cargo --version` と比較し、`RUSTUP_HOME` と `CARGO_HOME` の設定を確認してください。
- **`mise exec` 経由で `atc test` が Cargo を起動できない**　atc を mise の project pin で入れ、Rust を rustup 等で別管理している場合、mise の `cargo` shim にバージョンが未設定で `cargo build failed` になることがあります（`atc doctor` が `cargo present but --version failed` を警告します）。プロジェクト内だけで直すには、そのディレクトリで `mise use rust@<version>` を実行して `mise.toml` に rust を追加するか、`~/.cargo/bin` を PATH の先頭に置いて atc のバイナリを直接実行してください。グローバルの mise/rustup 設定は変更不要です。
- **サンプルを取得し直したい**　`atc get abc350_a` で問題データと公式サンプルを更新します。自作ケースには `sample_N.in` / `sample_N.out` 以外の名前を使ってください。

各コマンドの引数は `atc --help` や `atc test --help` で確認できます。機械処理向けの出力には `--json` を付けます。

## v2.1.x からの更新

v3.0.0 で実行ファイル名が `ac` から `atc` に変わりました。コマンドは `atc init`・`atc doctor` など `atc` で始まります。`.ac/` の作業データと資格情報はそのまま使えます。

**mise で導入している場合** — `mise.toml` の tool 指定は repository 単位なので、`github:rebuildup/ac@<version>` の項目を `github:rebuildup/atc@3.0.0` に置き換えてください。repository rename に伴う新しい tool identity であり、旧 pin の自動更新ではありません。`mise install` で新しい `atc` が入り、旧 `ac` の shim はそのまま残ります。

**Cargo で導入している場合** — `cargo install` やアーカイブで更新しても古い `ac` バイナリは自動では消えません。削除する場合は、まず `cargo install --list` でその `ac` が `atcoder-cli` の install 記録に属することを確認し、バージョン指定でその記録だけを外してください。パスを直接消すと、OS 標準の `ac`(`/usr/sbin/ac` 等)や第三者ツールを巻き込む可能性があります。

```sh
cargo install --list          # `atcoder-cli v2.1.1: ac` のように install 元と版を確認
cargo uninstall atcoder-cli@2.1.1
```

アーカイブで入れた場合は、配布元が rebuildup のリリースであることを `ac --version` と取得元で確認したうえで、そのファイルだけを削除してください。

スクリプトやエイリアス、CI 設定で `ac` を呼んでいる箇所は `atc` に書き換えてください。

<a id="migration"></a>

## v0.5 系・v2.0.0 からの移行

旧版の作業ディレクトリはそのまま保存してください。atc は旧レイアウトを自動変換しません。新しいディレクトリで `atc init` と `atc join` を実行し、必要な解答を対応する問題の `src/<label>.rs` に移してください。

v2.0.0 の `<label>/main.rs` + `<label>/cases/` + `<label>/problem.json` 形式の contest package も拒否されます。**package を削除すると解答と自作ケースを失うため、先にコピーをバックアップしてください。** そのうえで次のどちらかで移行できます。

**手動で移行する場合** — package 内で各問題 `<label>` について。各移動の前に、宛先(`src/`・`cases/<label>/`)が既存ファイルやシンボリックリンク/junction で上書きされないこと、パスが package の外を指さないことを確認してください。

1. `<label>/main.rs` を `src/<label>.rs` へ移動する
2. `<label>/cases/` の中身を `cases/<label>/` へ移動する
3. `<label>/problem.json` を `cases/<label>/problem.json` へ移動する
4. `Cargo.toml` の `[[bin]]` の `path` を `src/<label>.rs` に更新する
5. `cargo build` と `atc test <label>` で動作を確認する

package 内の移動だけなので、`Cargo.toml` の依存や手動で追加した `[[bin]]`、`cases/<label>/` の自作ケース、atc root の `.ac/` 状態(結果・ロック)はそのまま保全されます。

**作り直す場合** — 旧 package が collection 内に残っている限り `atc join` は旧レイアウトとして拒否し続けるため、package ディレクトリ全体を **コピーではなく atc root(`.ac/` のあるディレクトリ)の外へ移動**してください。collection 内で別名に変えて残しても検出され続けます。移動の前に、移動先に同名ディレクトリがないこと、移動先パスの途中にシンボリックリンクや junction がないことを確認してください。

1. package ディレクトリ全体(`Cargo.toml`・`src/`・`cases/`・`.gitignore` と問題ディレクトリの中身すべて)を atc root の外へ移動する
2. `atc join <contest>` で新しい package を生成する
3. 解答ファイルを `src/<label>.rs` に戻す
4. 自作ケースは `cases/<label>/` に `sample_N.in` / `sample_N.out` 以外の名前で置き直す
5. 手動で追加した `[[bin]]` があれば、新しい `Cargo.toml` に同じ `name`/`path` で登録し直す
6. `cargo build` と `atc test <label>` で動作を確認する。退避した旧 package はバックアップとして残るので、不要と自分で判断したときだけ削除する

旧版の `ac-*` ライブラリ18件は保守を終了し、v2 では使用していません。新しいプロジェクトの依存先には追加しないでください。[旧版のソース](https://github.com/rebuildup/atc/tree/legacy-v0-5) と [対象パッケージ一覧](https://github.com/rebuildup/ac-legacy-retirement/blob/main/RETIREMENT.md) を参照できます。

## 開発

リポジトリのルートで `cargo build --release --locked` を実行すると、`target/release/` に実行ファイルが生成されます。[設計仕様](docs/v2-design.md) と [開発手順](AGENTS.md) も参照してください。

ライセンスは MIT または Apache-2.0 です。

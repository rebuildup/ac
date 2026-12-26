# atc

AtCoder の Rust 向け CLI・TUI です。問題文はブラウザで読み、解答はいつものエディタで書きます。ターミナルではサンプルの実行、出力の比較、提出、判定の確認ができます。

**1 コンテストが 1 つの Cargo プロジェクトです。** A 問題の解答は `abc350/src/a.rs` に、B 問題は `abc350/src/b.rs` に置き、ケースと問題情報は `abc350/cases/a/` にまとめます。コンテストのフォルダだけを取り出しても、Cargo でビルド・実行できます。

[配布ファイル](https://github.com/rebuildup/atc/releases) · [crates.io](https://crates.io/crates/atcoder-cli) · [TUI のキー操作](#tui)

## インストール

サンプルの実行には Rust と Cargo が必要です。バイナリは macOS（Apple Silicon / Intel）、Linux（x86_64）、Windows（x86_64）向けに配布します。

### mise でプロジェクトごとに導入する

複数のコンテストを置く作業ディレクトリを一つ作ります。すでにある場合はその中で始めてください。

```sh
mkdir atcoder
cd atcoder
```

以下は v3.3.0 の公開後の導入例です。利用する版は配布ページで確認できます。[GitHub Releases](https://github.com/rebuildup/atc/releases)

| 利用する版 | 作業ディレクトリで実行 |
| --- | --- |
| v3.3.0 | `mise use github:rebuildup/atc@3.3.0` |

`mise` を有効にしたシェルで `atc --version` を実行し、選んだ版を確認します。別のコマンドが起動する場合は `mise exec -- atc --version` で確認できます。

### Cargo で導入する場合

パッケージ名は `atcoder-cli`、実行ファイル名は `atc` です。crates.io の同名パッケージ `atc` は別のプロジェクトです。ソースからの導入には Rust 1.88 以降が必要です。以下でバージョンを指定できます。[atcoder-cli の配布ページ](https://crates.io/crates/atcoder-cli)

```sh
cargo install atcoder-cli --version 3.3.0 --locked
```

### リリースアーカイブで導入する場合

[Releases](https://github.com/rebuildup/atc/releases) から、お使いの環境に合うファイルを選びます。アーカイブ名は `atc-v<version>-<target>` 形式です。

| 環境 | アーカイブ |
| --- | --- |
| macOS（Apple Silicon） | `atc-v3.3.0-aarch64-apple-darwin.tar.gz` |
| macOS（Intel） | `atc-v3.3.0-x86_64-apple-darwin.tar.gz` |
| Linux（x86_64） | `atc-v3.3.0-x86_64-unknown-linux-gnu.tar.gz` |
| Windows（x86_64） | `atc-v3.3.0-x86_64-pc-windows-msvc.zip` |

アーカイブと同じページにある `SHA256SUMS.txt` でチェックサムを確認します。**ダウンロードまたはチェックサム確認に失敗した場合は、展開も配置も行わないでください。** 確認できたら展開し、`atc`（Windows は `atc.exe`）を PATH の通った**実在する**ディレクトリに置きます。

```sh
# macOS / Linux の例(v3.3.0・Apple Silicon の場合)
curl -fLO https://github.com/rebuildup/atc/releases/download/v3.3.0/atc-v3.3.0-aarch64-apple-darwin.tar.gz
curl -fLO https://github.com/rebuildup/atc/releases/download/v3.3.0/SHA256SUMS.txt
grep aarch64-apple-darwin SHA256SUMS.txt | shasum -a 256 -c   # OK と出ることを確認してから次へ
tar -xzf atc-v3.3.0-aarch64-apple-darwin.tar.gz
mkdir -p ~/.local/bin                                        # 配置先が存在することを確認
install -m 755 atc ~/.local/bin/atc                          # PATH の通ったディレクトリに置き換えてください
```

Windows では PowerShell で同じ契約を確認します。

```powershell
curl.exe -fLO https://github.com/rebuildup/atc/releases/download/v3.3.0/atc-v3.3.0-x86_64-pc-windows-msvc.zip
if ($LASTEXITCODE -ne 0) { throw "archive download failed" }
curl.exe -fLO https://github.com/rebuildup/atc/releases/download/v3.3.0/SHA256SUMS.txt
if ($LASTEXITCODE -ne 0) { throw "checksum download failed" }
$line = (Get-Content SHA256SUMS.txt | Select-String 'x86_64-pc-windows-msvc' | Select-Object -First 1).Line
$expected = ($line -split '\s+')[0]
$actual = (Get-FileHash .\atc-v3.3.0-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
if ($expected -ne $actual) { throw "checksum mismatch; do not extract" }
# 一致したら:
Expand-Archive .\atc-v3.3.0-x86_64-pc-windows-msvc.zip -DestinationPath .
# atc.exe を PATH の通った実在するディレクトリへ移動
```

`atc --version` で `atc 3.3.0` と表示されれば完了です。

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
atc test abc350_a --verbose
atc test abc350_a --list
```

失敗した各ケースには入力・期待出力・実際の出力と再実行コマンドが表示されます。
`--case 1` は成功時も `dbg!` などの標準エラーを表示し、`--verbose` は全ケースを詳しく表示します。
`--list` はビルドや実行をせず入出力例を確認します。表示が省略された場合は、表示されたコマンドに従って `--json` で全文を取得できます。
テスト結果にはビルド・ケース実行・全体の経過時間が付きます。並列ケースの実行時間は実際にかかった時間を表示します。

競技前に `atc test abc350_a --prepare` を実行すると、その問題をテストと同じ Cargo プロファイルでビルドします。
`atc test abc350_a --prepare --dependencies-only` はそのコンテストの依存を取得します。
参加前に依存をコンパイルするには、collection のルートで `atc test --prepare --dependencies-only` を実行します。TUI ではパレットの `prepare dependencies` を選びます。
atc が選択済み Rust 環境から一時パッケージを生成します。準備が成功すると、同じ collection で後から join したコンテストでも、Cargo が同じ設定の依存成果を再利用します。
明示した Cargo の出力先はそのまま使います。準備時と異なる出力先・プロファイルや Cargo が再コンパイルした依存はテスト時に表示します。

コンテスト全体を準備するには `atc join abc350` を使います。次のコンテストも同じ場所で `atc join abc351` と実行できます。

```text
atcoder/
├── .atc/                  設定、セッション、実行結果
│   └── template.rs        新しい解答の雛形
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

### 解答の雛形を編集する

既存のワークスペースでは、ルートで `atc init` を再実行すると、雛形ファイルがない場合だけ既定の内容が配置されます。雛形は Git で共有できます。

```sh
nvim .atc/template.rs
atc join abc350
nvim abc350/src/a.rs
```

CLI と TUI のコンテスト全体・単問 join、Watch-Join は同じ雛形を使います。編集内容は新しく作る解答に適用されます。既存解答は空ファイルでも保全されます。

`atc doctor --sync-rust --rust-contest abc490` で、公式 Rust 環境の出典と対象コンテストのルールを照合できます。[公式 Rust 同期の詳細](docs/rust-environment.md)

新規コンテストは公式 Rust 環境で生成されます。ワークスペースの `.atc/rust.toml` で版や edition、依存の利用を設定できます。[設定と取得手順](docs/rust-environment.md#ワークスペース設定)

コンテスト内で `atc doctor` を実行すると、要求される Rust/Cargo と現在の環境で選ばれた版を確認できます。

### Cargo だけで実行する

`abc350/` に移動し、入力を渡して標準出力を確認します。親の `.atc/` や `atc` コマンドは不要です。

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

パレットの **prepare selected solution** と **prepare dependencies** は CLI と同じ準備操作です。
信頼したワークスペースで **allow automatic builds and tests this session** を選ぶと、エディタで保存した選択問題を先行ビルドします。
`auto_test_on_save` が有効なら、保存後にサンプルテストまで実行します。同じ保存をまとめ、待機中の自動処理より手動テストを優先します。

## ログインと提出

1. 作業ディレクトリで `atc extension` を実行し、ブラウザ拡張を `.atc/browser-extension/` に書き出します。
2. 初回は Chrome の `chrome://extensions` でデベロッパーモードを有効にし、「パッケージ化されていない拡張機能を読み込む」から表示されたディレクトリを選びます。atc を更新したら `atc extension` を再実行し、同じ拡張機能の「再読み込み」を押します。
3. `atc login` を実行し、開いたブラウザーで AtCoder にログインします。ブラウザーが開かない場合は `atc login --show-pairing-url` を実行し、表示された URL を自分のブラウザーで開いてください。

拡張機能には AtCoder ページを直接補助するモジュールが含まれ、chrome://extensions の「詳細」→「拡張機能のオプション」から機能ごとに ON/OFF を切り替えられます。モジュールはログインや bridge の起動なしで動作するため、ページ補助だけを使う場合は拡張機能の読み込みだけで初期設定は完了します。atc を更新したら `atc extension` を再実行して同梱ファイルを更新し、拡張機能を再読み込みしてください。

これまで Tampermonkey で同等のユーザースクリプトを使っていた場合は、拡張機能側のモジュールと二重に動作しないよう、対象のスクリプトを Tampermonkey 上で無効化してください（これはユーザー操作です。cargo-compete 連携は本バージョンの対象外です）。

拡張機能に同梱される第三者コードのライセンス表示は `THIRD_PARTY_LICENSES.txt`（エクスポート先の `.atc/browser-extension/` 内）と `docs/third-party-licenses.md` を参照してください。

**次のコマンドは AtCoder に実際に提出します。** 問題と保存済みの解答を確認し、提出するときだけ実行してください。提出後は判定結果を待ちます。

```sh
atc submit abc350_a
```

提出前に対象問題・解答ファイル・公式 Rust 言語 ID を照合します。公式フォームがブラウザーでの認証を求める場合は「未送信」として公式問題ページを案内します。そのページで認証し、言語とソースを確認してから提出してください。「送信結果不明」と表示された場合は、再試行前に公式提出一覧を確認してください。

セッションは `.atc/credentials/session.json` に保存されます。ペアリング URL やセッションファイルは共有しないでください。`atc logout` で保存済みのセッションを破棄できます。

## 困ったとき

- **別の `atc` が起動する**　PATH 上に同名の別ツール(例: Debian `bsdgames` の `atc`、AtCoder 向けの別 CLI `DuGlaser/atc`)があると競合することがあります。まず shell でどの実行ファイルが解決されるか確認してください — PowerShell なら `Get-Command atc`、POSIX shell なら `type -a atc` です。意図したバイナリのパスと `atc --version` の出力を確認してから `atc doctor` を実行します(別ツールが先に解決されている場合、そのツールの `doctor` ではなくパスを直してください)。`atc doctor` の `binary` 項目でも PATH 上の `atc` 解決結果と競合を一覧できます。
- **Cargo が見つからない**　`atc test` と同じシェルで `cargo --version` と `rustc --version` を確認します。mise 経由のときだけ失敗する場合は `mise exec -- cargo --version` と比較し、`RUSTUP_HOME` と `CARGO_HOME` の設定を確認してください。
- **`mise exec` 経由で `atc test` が Cargo を起動できない**　atc を mise の project pin で入れ、Rust を rustup 等で別管理している場合、mise の `cargo` shim にバージョンが未設定で `cargo build failed` になることがあります（`atc doctor` が `cargo present but --version failed` を警告します）。プロジェクト内だけで直すには、そのディレクトリで `mise use rust@<version>` を実行して `mise.toml` に rust を追加するか、`~/.cargo/bin` を PATH の先頭に置いて atc のバイナリを直接実行してください。グローバルの mise/rustup 設定は変更不要です。
- **サンプルを取得し直したい**　`atc get abc350_a` で問題データと公式サンプルを更新します。自作ケースには `sample_N.in` / `sample_N.out` 以外の名前を使ってください。

各コマンドの引数は `atc --help` や `atc test --help` で確認できます。機械処理向けの出力には `--json` を付けます。

## 開発

リポジトリのルートで `cargo build --release --locked` を実行すると、`target/release/` に実行ファイルが生成されます。[設計仕様](docs/v2-design.md) と [開発手順](AGENTS.md) も参照してください。

ライセンスは MIT または Apache-2.0 です。

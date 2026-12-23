# ac

AtCoder の Rust 向け CLI・TUI です。問題文はブラウザで読み、解答はいつものエディタで書きます。ターミナルではサンプルの実行、出力の比較、提出、判定の確認ができます。

**1 コンテストが 1 つの Cargo プロジェクトです。** A 問題の解答は `abc350/src/a.rs` に、B 問題は `abc350/src/b.rs` に置き、ケースと問題情報は `abc350/cases/a/` にまとめます。コンテストのフォルダだけを取り出しても、Cargo でビルド・実行できます。

[配布ファイル](https://github.com/rebuildup/ac/releases) · [crates.io](https://crates.io/crates/atcoder-cli) · [TUI のキー操作](#tui) · [旧版からの移行](#migration)

## インストール

サンプルの実行には Rust と Cargo が必要です。バイナリは macOS（Apple Silicon / Intel）、Linux（x86_64）、Windows（x86_64）向けに配布します。

### mise でプロジェクトごとに導入する

複数のコンテストを置く作業ディレクトリを一つ作ります。すでにある場合はその中で始めてください。

```sh
mkdir atcoder
cd atcoder
```

[Releases](https://github.com/rebuildup/ac/releases) で利用する版を選び、次を実行します。

| 利用する版 | 作業ディレクトリで実行 |
| --- | --- |
| v2.1.1 | `mise use github:rebuildup/ac@2.1.1` |
| v2.1.0 | `mise use github:rebuildup/ac@2.1.0` |

`mise` を有効にしたシェルで `ac --version` を実行し、選んだ版を確認します。別のコマンドが起動する場合は `mise exec -- ac --version` で確認できます。

#### Windows PowerShell で裸の `ac` を使う

Windows PowerShell 5.1 / PowerShell 7 では、`ac` が `Add-Content` の組み込み別名として存在し、エイリアスは実行ファイルより先に解決されます。そのため PATH に `ac.exe` があっても、裸の `ac` は `Add-Content` を起動して入力待ちになります。プロジェクトで mise を使う場合は、`mise.toml` に次の hooks を追加してください。プロジェクト内で `ac.exe` がプロジェクトの pin 版に解決される場合に限り、プロジェクト内にいる間だけ `ac` が `ac.exe` を指し、外に出ると自動で元の別名に戻ります。pin が未インストールの場合や、`ac.exe` が pin 版以外に解決される場合は何も変更しません。

```toml
[[hooks.enter]]
shell = "pwsh"
script = '''
$acItem = Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue
$owner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
if ($null -ne $acItem -and $acItem.Definition -eq 'Add-Content' -and
    ($acItem.Options -band [System.Management.Automation.ScopedItemOptions]::Constant) -eq 0 -and
    $null -eq $owner) {
    $acExe = Get-Command ac.exe -ErrorAction SilentlyContinue
    $dataDir = $env:MISE_DATA_DIR
    if (-not $dataDir -and $env:LOCALAPPDATA) { $dataDir = Join-Path $env:LOCALAPPDATA 'mise' }
    $shimPath = if ($dataDir) { Join-Path $dataDir 'shims\ac.exe' }
    $__acEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { $resolved = & mise which ac 2>$null | Select-Object -Last 1 } catch { $resolved = $null }
    $ErrorActionPreference = $__acEap
    if ($null -ne $acExe -and $null -ne $resolved -and "$resolved" -match 'ac\.exe$' -and
        ($acExe.Source -eq $resolved -or $acExe.Source -eq $shimPath)) {
        $prevDef = $acItem.Definition
        $prevOpts = $acItem.Options
        Set-Alias -Name ac -Value 'ac.exe' -Option $prevOpts -Force -Scope Global -ErrorAction SilentlyContinue
        if ((Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue).Definition -eq 'ac.exe') {
            $global:__AC_HOOK_PREV_DEF = $prevDef
            $global:__AC_HOOK_PREV_OPTS = $prevOpts
            $global:__AC_HOOK_OWNER = $env:MISE_PROJECT_ROOT
        }
    }
}
'''

[[hooks.leave]]
shell = "pwsh"
script = '''
$owner = Get-Variable -Name __AC_HOOK_OWNER -Scope Global -ValueOnly -ErrorAction SilentlyContinue
if ($owner -eq $env:MISE_PROJECT_ROOT) {
    $cur = Get-Alias -Name ac -Scope Global -ErrorAction SilentlyContinue
    $prevDef = Get-Variable -Name __AC_HOOK_PREV_DEF -Scope Global -ValueOnly -ErrorAction SilentlyContinue
    $prevOpts = Get-Variable -Name __AC_HOOK_PREV_OPTS -Scope Global -ValueOnly -ErrorAction SilentlyContinue
    if ($null -ne $cur -and $null -ne $prevDef -and
        $cur.Definition -eq 'ac.exe' -and $cur.Options -eq $prevOpts) {
        Set-Alias -Name ac -Value $prevDef -Option $prevOpts -Force -Scope Global
    }
    Remove-Variable -Name __AC_HOOK_OWNER, __AC_HOOK_PREV_DEF, __AC_HOOK_PREV_OPTS -Scope Global -Force -ErrorAction SilentlyContinue
}
'''
```

セットアップは次の順で行ってください。hooks は trust 済みの config で `cd` 後の最初のプロンプトでのみ動作し、pin が未インストールの間は enter が何もしないため、順序を誤ると `cd` し直すまで適用されません。

1. プロジェクトで `mise use github:rebuildup/ac@2.1.1` を実行し、pin と `mise.toml` を作ります(ツールもインストールされます)。
2. 上の hooks を `mise.toml` に追加します。
3. `mise trust` と `mise install` を一度実行します。
4. すでにプロジェクト内にいる場合は、一度外に出て `cd` で入り直してください。pin をあとからインストールした場合も同様に入り直します。

mise の有効化は profile への追加なしで始められます。現在のセッションで使うだけなら `(& mise activate pwsh) | Out-String | Invoke-Expression` を実行してください(Windows PowerShell 5.1 でも使えます。`mise activate powershell` ではこの hooks は動きません)。毎回有効にする場合は profile に同じ行を追加します。

`ac` の別名が `Add-Content` 以外の場合や、独自の別名を設定している場合は何も変更しません。プロジェクト内で自分で別名を変更した場合も、退出時にそれを上書きしません。hooks を使わない場合は `ac.exe` または `mise exec -- ac` で実行できます。

### Cargo で導入する場合

パッケージ名は [`atcoder-cli`](https://crates.io/crates/atcoder-cli)、実行ファイル名は `ac` です。crates.io の同名パッケージ `ac` は別のプロジェクトです。以下でバージョンを指定できます。

```sh
cargo install atcoder-cli --version 2.1.1 --locked
```

## 過去問を解く

まずはログインせず、[ABC350 A](https://atcoder.jp/contests/abc350/tasks/abc350_a) のサンプルを試します。以下は作業ディレクトリの直下で実行します。

```sh
ac init
ac doctor
ac join abc350_a
nvim abc350/src/a.rs
```

`nvim` は好きなエディタに置き換えられます。解答を書いて保存したら、同じディレクトリから実行します。

```sh
ac test abc350_a
ac test abc350_a --case 1
```

コンテスト全体を準備するには `ac join abc350` を使います。次のコンテストも同じ場所で `ac join abc351` と実行できます。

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

`abc350/cases/a/` に移動すると、引数なしの `ac test` でその問題を実行できます。作業ディレクトリに複数の A 問題がある場合は、`abc350_a` のように問題を指定してください。

> **レイアウトについて**:v2.1.0 で問題レイアウトが `src/<label>.rs` + `cases/<label>/` に変わりました。公開済みの v2.0.0 で `ac join` すると `<label>/main.rs` + `<label>/cases/` 形式で生成され、v2.0.0 の package は v2.1.0 では拒否されます。[移行手順](#migration) を参照してください。

### Cargo だけで実行する

`abc350/` に移動し、入力を渡して標準出力を確認します。親の `.ac/` や `ac` コマンドは不要です。

```sh
cargo run --quiet --bin a < cases/a/sample_1.in
```

PowerShell では次のように入力を渡せます。

```powershell
Get-Content -Raw cases/a/sample_1.in | cargo run --quiet --bin a
```

<a id="tui"></a>

## TUI

作業ディレクトリで `ac` を引数なしで起動します。別ペインでエディタや `ac test` を使いながら、TUI で進捗とテスト結果を確認できます。常駐デーモンは不要です。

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

1. 作業ディレクトリで `ac login` を実行します。
2. 初回は Chrome の `chrome://extensions` でデベロッパーモードを有効にし、「パッケージ化されていない拡張機能を読み込む」から表示された `.ac/browser-extension/` を選びます。
3. 拡張機能を読み込んだブラウザで、端末に表示されたペアリング URL を開き、AtCoder へのログインを完了します。端末で接続結果を確認してください。

**次のコマンドは AtCoder に実際に提出します。** 問題と保存済みの解答を確認し、提出するときだけ実行してください。提出後は判定結果を待ちます。

```sh
ac submit abc350_a
```

セッションは `.ac/credentials/session.json` に保存されます。ペアリング URL やセッションファイルは共有しないでください。`ac logout` で保存済みのセッションを破棄できます。

## 困ったとき

- **別の `ac` が起動する**　macOS では `/usr/sbin/ac`、Windows では PowerShell の `Add-Content` 別名と競合することがあります。Windows でプロジェクトに mise を使っている場合は、上記の hooks を `mise.toml` に追加するとプロジェクト内で裸の `ac` が使えます。`mise exec -- ac doctor` で実行ファイルの場所を確認することもできます。
- **Cargo が見つからない**　`ac test` と同じシェルで `cargo --version` と `rustc --version` を確認します。mise 経由のときだけ失敗する場合は `mise exec -- cargo --version` と比較し、`RUSTUP_HOME` と `CARGO_HOME` の設定を確認してください。
- **`mise exec` 経由で `ac test` が Cargo を起動できない**　ac を mise の project pin で入れ、Rust を rustup 等で別管理している場合、mise の `cargo` shim にバージョンが未設定で `cargo build failed` になることがあります（`ac doctor` が `cargo present but --version failed` を警告します）。プロジェクト内だけで直すには、そのディレクトリで `mise use rust@<version>` を実行して `mise.toml` に rust を追加するか、`~/.cargo/bin` を PATH の先頭に置いて ac のバイナリを直接実行してください。グローバルの mise/rustup 設定は変更不要です。
- **サンプルを取得し直したい**　`ac get abc350_a` で問題データと公式サンプルを更新します。自作ケースには `sample_N.in` / `sample_N.out` 以外の名前を使ってください。

各コマンドの引数は `ac --help` や `ac test --help` で確認できます。機械処理向けの出力には `--json` を付けます。

<a id="migration"></a>

## v0.5 系・v2.0.0 からの移行

旧版の作業ディレクトリはそのまま保存してください。ac は旧レイアウトを自動変換しません。新しいディレクトリで `ac init` と `ac join` を実行し、必要な解答を対応する問題の `src/<label>.rs` に移してください。

v2.0.0 の `<label>/main.rs` + `<label>/cases/` + `<label>/problem.json` 形式の contest package も拒否されます。**package を削除すると解答と自作ケースを失うため、先にコピーをバックアップしてください。** そのうえで次のどちらかで移行できます。

**手動で移行する場合** — package 内で各問題 `<label>` について。各移動の前に、宛先(`src/`・`cases/<label>/`)が既存ファイルやシンボリックリンク/junction で上書きされないこと、パスが package の外を指さないことを確認してください。

1. `<label>/main.rs` を `src/<label>.rs` へ移動する
2. `<label>/cases/` の中身を `cases/<label>/` へ移動する
3. `<label>/problem.json` を `cases/<label>/problem.json` へ移動する
4. `Cargo.toml` の `[[bin]]` の `path` を `src/<label>.rs` に更新する
5. `cargo build` と `ac test <label>` で動作を確認する

package 内の移動だけなので、`Cargo.toml` の依存や手動で追加した `[[bin]]`、`cases/<label>/` の自作ケース、ac root の `.ac/` 状態(結果・ロック)はそのまま保全されます。

**作り直す場合** — 旧 package が collection 内に残っている限り `ac join` は旧レイアウトとして拒否し続けるため、package ディレクトリ全体を **コピーではなく ac root(`.ac/` のあるディレクトリ)の外へ移動**してください。collection 内で別名に変えて残しても検出され続けます。移動の前に、移動先に同名ディレクトリがないこと、移動先パスの途中にシンボリックリンクや junction がないことを確認してください。

1. package ディレクトリ全体(`Cargo.toml`・`src/`・`cases/`・`.gitignore` と問題ディレクトリの中身すべて)を ac root の外へ移動する
2. `ac join <contest>` で新しい package を生成する
3. 解答ファイルを `src/<label>.rs` に戻す
4. 自作ケースは `cases/<label>/` に `sample_N.in` / `sample_N.out` 以外の名前で置き直す
5. 手動で追加した `[[bin]]` があれば、新しい `Cargo.toml` に同じ `name`/`path` で登録し直す
6. `cargo build` と `ac test <label>` で動作を確認する。退避した旧 package はバックアップとして残るので、不要と自分で判断したときだけ削除する

旧版の `ac-*` ライブラリ18件は保守を終了し、v2 では使用していません。新しいプロジェクトの依存先には追加しないでください。[旧版のソース](https://github.com/rebuildup/ac/tree/legacy-v0-5) と [対象パッケージ一覧](https://github.com/rebuildup/ac-legacy-retirement/blob/main/RETIREMENT.md) を参照できます。

## 開発

リポジトリのルートで `cargo build --release --locked` を実行すると、`target/release/` に実行ファイルが生成されます。[設計仕様](docs/v2-design.md) と [開発手順](AGENTS.md) も参照してください。

ライセンスは MIT または Apache-2.0 です。

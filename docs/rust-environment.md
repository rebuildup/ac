# AtCoder 公式 Rust 環境の出典

2026-12-26 に公式告知 → 言語一覧 → Rust の構築定義 → 固定コミットの Cargo.lock を確認した。ABC490 のルールに表示する Rust と、構築定義が指定する Rust/Cargo は 1.89.0 で一致した。構築定義のファイル名には古い版番号が残っているため、本文の `display`、`rust_version`、`rust_channel` を照合する。

- [AtCoder 重要な告知](https://atcoder.jp/important-posts?lang=ja)
- [公式言語・ライブラリ一覧](https://img.atcoder.jp/file/language-update/2025-10/language-list.html)
- [公式構築定義（CC0-1.0）](https://img.atcoder.jp/file/language-update/2025-10/088-1-82-0_rustc.toml)
- [構築定義が指定する Cargo.lock](https://raw.githubusercontent.com/rust-lang-ja/atcoder-proposal/7a724cdf84202ce3bef84527676e2c398bca7b6e/Cargo.lock)
- [ABC490 ルール](https://atcoder.jp/contests/abc490/rules?lang=en)

同梱スナップショットには edition 2024、直接依存 68 件、各版と明示 feature、`--cfg atcoder`、Cargo.lock の解決結果を収録する。`proconio` は `=0.5.0` に `derive` を指定する。Cargo.lock の SHA-256 は `048cc72a33e7ad848794bfbd0e8044ce18a2fe57bd2ec34143febff26727075e`。本体用 Rust と競技用 Rust は別に管理する。

## ワークスペース設定

`atc init` は `.atc/rust.toml` がない場合に設定例を配置する。省略時は公式追従になる。新規コンテスト生成時に初回または前回成功から 24 時間経過後に再同期し、期限内でも新しいコンテストの rules と保存済みの Rust 版を照合する。版が異なる場合は再同期する。TUI の join・Watch-Join も同じ処理を使う。

```toml
# 固定する場合の例
snapshot = "bundled"
toolchain = "1.89.0"
edition = "2024"
dependencies = "none"
```

`dependencies = "all"` は公式の全直接依存を選ぶ。`dependencies = "none"` と空のリストは標準ライブラリのみで始める。リストは選択したスナップショットの直接依存名で指定する。個別設定は選択済みの依存に適用し、省略した項目はスナップショットの値を引き継ぐ。`version` は具体版、`features` は明示 feature の置き換え、`default-features` は既定 feature の有効・無効を指定する。

```toml
dependencies = ["proconio", "itertools", "ac-library-rs"]

[dependency-overrides.itertools]
version = "0.13.0"

[dependency-overrides.proconio]
features = ["derive"]
```

依存の選択や指定を変えると、公式 lock を起点に Cargo が必要な差分を解決する。解決に必要なレジストリ情報が未取得ならネットワークと指定版の Cargo が必要になる。解決に失敗した場合はコンテストを生成しない。公式一覧の明示指定は `language-list` に保存できる。

新規コンテストには `rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock`、`.cargo/config.toml` が揃う。コンテストに移動して `cargo fetch --locked` でクレートを取得できる。取得済みなら `cargo build --locked --offline --bin a` で単体ビルドできる。

競技前には collection のルートで `atc test --prepare --dependencies-only` を実行する。TUI の `prepare dependencies` も同じ collection の準備を行う。選択済みの依存、lock、toolchain、ビルドプロファイルで依存をコンパイルする。Cargo の出力先が既定なら `.atc/cache/dependency-target/` を使い、以降の `atc test` と `atc test <problem> --prepare` が同じ場所を参照する。明示した Cargo の出力先を使う場合は、準備とテストの両方から同じ場所が見える必要がある。準備用の一時パッケージ内にしか出力できない場合は取得だけ行い、その理由を表示する。

Cargo は実効コンパイラ・設定・対象・依存の組み合わせごとに成果の再利用を判断する。`atc test --json` の `dependencies` は、問題ごとに Cargo が fresh と報告したビルド単位数、再コンパイルした数、準備との不一致を記録する。問題を指定した依存準備と、単体コンテストから実行する依存準備はクレートを取得する。取得前にオフラインで使う場合は `dependencies = "none"` を選び、指定版の Rust/Cargo を用意する。

## 同期と照合

```sh
atc doctor --sync-rust --rust-contest abc490
atc --json doctor --sync-rust --rust-language-list https://img.atcoder.jp/file/language-update/2025-10/language-list.html
```

恒久的な機械可読インデックスは確認できなかった。同期は重要な告知から一覧を探し、一覧の Rust 欄から構築定義へのリンクを辿る。告知から発見できない場合は `--rust-language-list` で公式一覧 URL を指定できる。上流の HTML や構築定義の形式が変わった場合は未確認として扱う。

TUI のコマンドパレットでは `sync Rust environment` から再同期できる。

## 実効ツールチェーンの診断

`atc doctor` は公式データの確認状態と、作業場所で要求・選択される Rust/Cargo を表示する。コレクションでは `.atc/rust.toml` の要求版、コンテストではそのコンテストの `rust-toolchain.toml` の要求版を診断する。診断は `atc test` と同じコンテストディレクトリから Cargo と rustc を調べる。JSON では `rust-environment` 行の `data` に対象、公式版、要求版、実測値が入る。

要求版が実行できない場合や実測値が要求版から外れた場合は `FAIL` と非ゼロ終了になる。要求版が動作し、公式版と異なる場合は `WARN` になる。Cargo のコンパイララッパーが設定されて実測を確定できない場合は未確認として表示する。診断時は Rustup と mise の自動導入を無効にする。

同期は構築定義から宣言部分を抽出し、シェルを実行せずに検証する。取得元を `atcoder.jp`、`img.atcoder.jp` の言語更新ディレクトリ、固定コミットの公式 Cargo.lock 参照に制限する。同期に失敗した時刻は前回の成功時刻と別に記録する。失敗時は前回検証済みのキャッシュを優先し、初回オフライン時は同梱値を表示する。明示同期が失敗した場合の終了コードは非ゼロになる。

コンテスト内の doctor は、設定に対する直接依存と feature の差、解決済み lock の差、現在の Cargo キャッシュでオフライン準備が成立するかを確認する。診断は `--locked --offline` を使用する。利用する Rustup 版が環境変数で明示され、コンテストの固定版と異なる場合は、テストと提出も処理の入口で理由を表示して停止する。

## 既存コンテストの更新

```sh
atc doctor --sync-rust --rust-contest abc490
atc doctor --inspect-rust --rust-contest abc490
atc doctor --apply-rust <PLAN> --rust-contest abc490
```

差分確認で表示された計画 ID を指定して適用する。公式追従の場合は有効期限内の検証済みデータを使う。コンテスト内では `--rust-contest` を省略できる。TUI では対象コンテストを選んで `inspect contest Rust update` を開き、差分を確認して `a` で適用する。確認後に対象ファイルや計画が変わった場合は、再確認してから適用する。

更新が中断されたときは同じコンテストで再度差分を確認する。復旧計画が表示された場合は、内容を確認してその計画 ID を適用すると更新前の構成に戻る。更新中に別の編集が加わった場合は、手動で確認するまで復旧を停止する。

更新対象はマニフェストに atc の生成記録があり、管理ファイルがその記録と一致するコンテスト。未管理コンテストや Rust ファイルを手編集したコンテストは、現在の標準ファイルで引き続き使える。適用時には `[[bin]]`、解答、問題メタデータ、サンプルを保持する。通常の join と同期では既存コンテストの Rust ファイルを更新しない。

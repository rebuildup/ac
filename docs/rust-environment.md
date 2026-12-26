# AtCoder 公式 Rust 環境の出典

2026-12-26 に公式告知 → 言語一覧 → Rust の構築定義 → 固定コミットの Cargo.lock を確認した。ABC490 のルールに表示する Rust と、構築定義が指定する Rust/Cargo は 1.89.0 で一致した。構築定義のファイル名には古い版番号が残っているため、本文の `display`、`rust_version`、`rust_channel` を照合する。

- [AtCoder 重要な告知](https://atcoder.jp/important-posts?lang=ja)
- [公式言語・ライブラリ一覧](https://img.atcoder.jp/file/language-update/2025-10/language-list.html)
- [公式構築定義（CC0-1.0）](https://img.atcoder.jp/file/language-update/2025-10/088-1-82-0_rustc.toml)
- [構築定義が指定する Cargo.lock](https://raw.githubusercontent.com/rust-lang-ja/atcoder-proposal/7a724cdf84202ce3bef84527676e2c398bca7b6e/Cargo.lock)
- [ABC490 ルール](https://atcoder.jp/contests/abc490/rules?lang=en)

同梱スナップショットには edition 2024、直接依存 68 件、各版と明示 feature、`--cfg atcoder`、Cargo.lock の解決結果を収録する。`proconio` は `=0.5.0` に `derive` を指定する。Cargo.lock の SHA-256 は `048cc72a33e7ad848794bfbd0e8044ce18a2fe57bd2ec34143febff26727075e`。本体用 Rust と競技用 Rust は別に管理する。

```sh
atc doctor --sync-rust --rust-contest abc490
atc --json doctor --sync-rust --rust-language-list https://img.atcoder.jp/file/language-update/2025-10/language-list.html
```

恒久的な機械可読インデックスは確認できなかった。同期は重要な告知から一覧を探し、一覧の Rust 欄から構築定義へのリンクを辿る。告知から発見できない場合は `--rust-language-list` で公式一覧 URL を指定できる。上流の HTML や構築定義の形式が変わった場合は未確認として扱う。

同期は構築定義から宣言部分を抽出し、シェルを実行せずに検証する。取得元を `atcoder.jp`、`img.atcoder.jp` の言語更新ディレクトリ、固定コミットの公式 Cargo.lock 参照に制限する。同期に失敗した時刻は前回の成功時刻と別に記録する。失敗時は前回検証済みのキャッシュを優先し、初回オフライン時は同梱値を表示する。明示同期が失敗した場合の終了コードは非ゼロになる。

# problem system-cases 検証記録(#100)

`ac problem system-cases`(公開 Dropbox 共有リンクからのシステム
テストケース取得)の検証記録。

## 検証範囲と方法

実 Dropbox API トークンを持たない環境のため、実リンクへの
ライブフェッチは実施していない。検証は次の層で行った。

- **単体テスト**(`crates/ac/src/dropbox.rs`、
  `crates/ac/src/system_cases.rs`):
  - トークンの読み込み・JSON 検証・`Debug` 赤化(トークン値が
    出力に現れないこと)。
  - 共有リンク解析(`dropbox.com` の `/sh/`・`/s/` のみ受理、
    他ホスト・非共有パスを拒否)。
  - スクリプト化 `Transport` による Dropbox API クライアントの
    契約テスト: `files/list_folder` のツリー走査・`etc/` 除外・
    カーソルページネーション・409 `path` エラーの `NotFound` 写像・
    401 の `Unauthorized` 写像・`Dropbox-API-Arg` ヘッダ形式。
  - ケース分類・ペアリング(`in/`/`out/` 任意深さ、`.in`/`.out`/`.ans`、
    bare `input.txt`/`output.txt`、緩いファイルの入力既定)、
    zip 展開(実 zip をメモリ上で生成して検証)、`.meta.json`
    プロベナンス、管理ファイルのみの置き換え、パストラバーサル拒否。
  - 問題文 HTML からのリンク抽出(スキーム有無・プロトコル相対・
    非 Dropbox ホストの除外)。
- **デーモン結合テスト**(`crates/ac/src/daemon.rs`):
  `FakeDropbox`(`DropboxApi` トレイトの差し替え)で
  `problem.system_cases` IPC を検証 — 明示 `--link` での書き込みと
  `CaseKind::System` 発見、コミュニティ索引の `not_found` 結果
  (パス `/abc351/a` へのプローブを記録)、トークン未設定時の
  `invalid_request` エラー、`--all`+`--link` の拒否。
- **品質ゲート**: `mise run check`(fmt + clippy `-D warnings` +
  workspace テスト)green。

## 実リンクに関する注記

- 検証環境に Dropbox API トークンが存在しないため、公開リンクへの
  実フェッチは未実施。API 呼び出し形状は snowchains
  (`snowchains_core` 0.13.3、MIT OR Apache-2.0)の実動コードと
  同一エンドポイント・同一引数形式であり、同梱の
  `dropbox-path-prefixes.json` も同リソースをそのまま vendored した
  もの。
- コミュニティ索引が指す共有リンクは、AtCoder 運営がテストケースを
  一時非公開化したとの告知(Codeforces rng_58 の投稿)以降、
  `not_found` を返す可能性がある。その場合でも明示 `--link` による
  取得経路は独立しており、問題が公開リンクを持つ限り機能する。
- `ac doctor` の `dropbox` 項目は設定有無とファイルモード(0600 か)
  のみを報告し、トークン値は JSON・人間出力のいずれにも現れない。

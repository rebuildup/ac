# v0.2.0 crates.io 初回公開 検証記録

`v0.2.0` の crates.io 初回公開(12 クレート)と、公開レジストリからの
導入・基本操作実測の記録。公開戦略は ADR-0011、手順は
`docs/release.md` を正本とする。

## 1. 対象

- リリース統合: `release-0-2-0` → `main`(PR #179、merge commit
  `16366bd`)。keywords 修正(#181 → PR #182)を含む最終 main を対象。
- 公開物: `atcoder-cli` v0.2.0(CLI バイナリ名 `ac`)と内部ライブラリ
  `ac-*` 11 クレート、全て v0.2.0。ライセンス MIT OR Apache-2.0。

## 2. 公開結果

`cargo publish -p <crate> --locked` を `scripts/release/publish.sh` の
依存順(ac-services → ac-analysis → ac-heuristic → ac-spec →
ac-session → ac-max → ac-network → ac-algorithm → ac-iogen →
ac-daemon → ac-ipc → atcoder-cli)で実行。Infisical `ac` project
`prod`/`/publish` の `CARGO_REGISTRY_TOKEN` を環境変数注入。

- 12/12 クレートが crates.io に受理され、`GET /api/v1/crates/<name>/0.2.0`
  が全件 200 を返すことを確認。
- `cargo publish` の verify ステップ(パッケージ .crate の再ビルド)は
  全クレートで通過。後続クレートは先行クレートをレジストリから
  ダウンロードして解決しており、path+version 依存の公開整合が
  実測で確認できた。

### 初回公開で発生した問題と対処

- **新規クレートのレートリミット**: crates.io が "published too many
  new crates in a short period of time" (429)を返し、5 クレート公開後に
  約 10 分間隔のスロットルが掛かった。`publish.sh publish` の
  skip 判定と組み合わせ、クールダウンごとに未公開分のみ再試行して
  完走させた(合計約 1 時間)。runbook の「部分失敗時の再開」手順が
  そのまま有効だった。
- **keyword 長制限**: `atcoder-cli` の `competitive-programming`
  (23 文字)が crates.io の 20 文字未満制限で 400 拒否。
  `["atcoder", "contest", "cli"]` へ修正(#181 / PR #182)し、
  修正内容と同一のツリーから publish した。

## 3. Trusted Publishing

`POST /api/v1/trusted_publishing/github_configs` で 12 クレート全てに
GitHub Actions 連携を登録した。

- repository_owner: `rebuildup` / repository_name: `ac`
- workflow_filename: `publish.yml` / environment: `release`
- 2 回目以降のタグ push では `publish.yml` が OIDC で publish し、
  API トークンを GitHub Secrets に置かない(ADR-0011)。

## 4. 導入実測

| 環境 | 手順 | 結果 |
| --- | --- | --- |
| macOS arm64(開発機) | `cargo install atcoder-cli --version 0.2.0 --locked` | `~/.cargo/bin/ac` が `ac 0.2.0` を報告。`ac doctor` 正常(外部ツール検出・データ dir 書込可・keyring セッション保持) |
| WSL2 Ubuntu(`devnode-win-uuu-recreated` 経由) | 同上(WSL 内で実行) | `ac 0.2.0` 導入・`ac doctor` 実行可。ヘッドレスのため credential store は `No default store` と報告(既知の制約、`docs/platforms.md`) |

## 5. RA1 基本操作の実測(crates.io 版バイナリ)

- `ac contest list` / `ac contest show abc486`: 公式サイトからの
  一覧・詳細取得が匿名セッションで完動(Mac / WSL 両方)。
- `ac problem get abc486_a`: 取得済みキャッシュから問題文・サンプル・
  実行制限を表示(cache hit)。
- `ac algorithm test --problem a`: ワークスペースソースをビルドし、
  公式サンプル 2 件が PASS。
- `ac analyze spec build a` / `get`: 問題文から `ac-spec/1` を抽出・
  永続化(complete=true, unparsed=0)。
- `ac analyze max solve a --cost "N * 100"`: BoundResult を計算し
  `analysis/bounds/` へ永続化。
- `ac analyze io generate a`: std-only I/O スケルトンを生成。

## 6. 人間ゲート・未検証項目

- **AtCoder 認証が必要な操作**: `contest join`・`problem samples`
  取得・`submit` はログイン済み cookie が必要で、匿名セッションでは
  `authentication required` で fail-closed することを確認。
  `ac auth import` による cookie 取り込みと実アカウントでの
  join → submit はユーザー操作が前提(README「認証」節)。
- **TUI**: `ac tui` のインタラクティブ操作は未実施(端末対話が必要)。
- **GitHub Release `v0.2.0`**: タグ push 後に `publish.yml` が作成する。
  本記録時点ではタグ未 push(公開物は全てレジストリ上に存在)。
- **デーモン**: `ac daemon` が crates.io 版 v0.2.0 として自動起動し、
  既存セッション 4 件を adopt したことを `ac daemon status` で確認。

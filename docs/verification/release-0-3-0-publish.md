# v0.3.0 公開記録

Issue #281 / PR #236(TUI 実用版、ADR-0013 案 A)の公開実行記録。
公開物・手順・検証の正本は `docs/release.md`。

## 1. リリース統合

- PR #236(`release-0-3-0` → `main`)を merge commit で merge。
  merge commit: `9b653dd`。
- `v0.3.0` タグは当該 merge commit に付与
  (`git rev-parse v0.3.0^{}` = `9b653dd7b8077981193a415d23143c417d57343c`)。

## 2. crates.io 公開(18/18)

新規 6 クレート(`ac-frontend`/`ac-llbc`/`ac-llbc-lowering`/
`ac-llbc-extract`/`ac-resource`/`ac-binding`)は Trusted Publishing
で初回公開できないため、docs/release.md の bootstrap 手順に従い
Infisical `ac` project `prod`/`/publish` の `CARGO_REGISTRY_TOKEN`
を `infisical run` で注入し、`./scripts/release/publish.sh publish`
を依存順に実行した。

- 1 回目: 15 クレート公開後、`ac-binding` の upload で crates.io
  の新規クレート rate limit(429、"published too many new crates")
  に抵触。指定時刻(2026-12-01 08:43:58 UTC)経過後に同コマンドを
  再実行し、skip 判定で公開済み 15 件を飛ばして残り 3 件
  (`ac-binding`/`ac-ipc`/`atcoder-cli`)を完走。resume 契約が
  実運用で有効だった。
- 結果: `./scripts/release/publish.sh plan` が空、
  `GET /api/v1/crates/<name>/0.3.0` が全 18 クレート 200。

## 3. Trusted Publishing 登録

`POST /api/v1/trusted_publishing/github_configs` で新規 6 クレート
全てに GitHub Actions 連携を登録した(owner `rebuildup` / repo `ac` /
workflow `publish.yml` / environment `release`)。既存 12 クレートは
v0.2.0 で登録済み。いずれも API トークン認証で実施し、トークン値は
記録していない。

## 4. GitHub Release

`v0.3.0` タグ push で publish.yml が起動。`plan` は空
(全件公開済み)のため publish ステップは skip され、
「Verify all crates published」と「Create GitHub Release」のみ
実行されて成功。Release 本文は `docs/release-notes/0.3.0.md` の
内容へ差し替え、末尾に自動生成の PR 一覧を残した。

## 5. レジストリ導入検証

| 環境 | 手順 | 結果 |
|---|---|---|
| macOS(arm64) | `cargo install atcoder-cli --version 0.3.0 --locked` | 成功。`ac 0.3.0`。`ac doctor` 正常、旧 v0.2.0 daemon を `ac daemon restart` で v0.3.0 へ更新(セッション 8 件維持)。`ac contest list` が実サイト匿名 GET で完動 |
| WSL2 Ubuntu | 同上(WSL 内で実行) | 成功。`ac 0.3.0`。`ac doctor` 正常(credential store はヘッドレス既知の制約)、`ac contest list` 完動、daemon は検証後に停止 |

## 6. 公開後の状態

- v0.3.x の修正は `release-0-3-0` 系統へ入り、次回リリースで
  `main` へ還流する。RA2(AC-19)は独立系統(#230 系)で継続。
- 既知の非ブロッキング観測: Issue #277(TUI contest detail の
  `loading…` 滞留)は v0.3.x 保守対象。

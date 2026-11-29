# ADR-0007: 実用化スプリントの要求差分と設計判断

- Status: Accepted
- Date: 2026-11-29

## Context

release-0-1-0 候補(`98253e0`)の freeze 後、実機導入検証
(実 atcoder.jp・匿名アクセス・終了済みコンテスト abc486)で
cargo-compete との機能差と実害バグが判明した。本 ADR は
実用化スプリントで採用する設計判断を記録する。コード差分は
`98253e0` と同一のまま新規作業を `release-0-1-0` に積むため、
実用化候補が更新される時点で freeze を明示的に解除し、
収束後に再 freeze する。

## Decision

### D-1. 問題文パーサは実ページキャプチャを正本 fixture とする

`ac-network` のパーサ契約テストは手書き合成 HTML に依存しており、
問題文パーサは実 AtCoder マークアップ(`span.lang >
span.lang-ja/lang-en`)と非互換の `[data-lang]` を仮定していた。
今後、ネットワークパーサの fixture は **実ページの sanitized
キャプチャ**を正本とし、合成 fixture は構造が実ページと一致する
ことを確認した場合のみ許容する。空の parse 結果を silent
success にしない(構造不一致はエラーまたは明示的 degraded)。

### D-2. 公式サンプルは testcase ファイルとして永続化する

cargo-compete の `new`/`retrieve testcases` 相当として、公式
サンプルを `<problem>/testcases/` 配下へ保存する。配置は
`testcases/samples/` 名前空間とし、case discovery の
`generated/` と同じ規則で `CaseKind::Sample` に分類する
(実行時に live fetch するサンプルと区別可能にする)。
再取得は同コマンドの再実行で行い、statement cache TTL と
独立に `--refresh` でキャッシュを迂回できる。provenance
(出典 URL・取得時刻)を sidecar メタデータに記録する。

### D-3. システムテストケースは Dropbox 公式経路のみ

AtCoder のシステムテストケースは問題ページが指す Dropbox
リンク経由でのみ公開されている。cargo-compete `--full` と
同じく、**利用者が自分で発行した Dropbox API トークン**
(`files.metadata.read` + `sharing.read`)を入力とし、
`{data_dir}/tokens/dropbox.json`(権限 0600)に保存する。
トークンは Infisical/コミット対象外。公開リンクの取得・
展開は公式経路のみで、アクセス制限の回避は行わない。

### D-4. credential store 障害は公開経路を道連れにしない

`Client::new` の credential load 失敗は、匿名 jar で継続し
`store_error` を `auth.status`/`doctor` で可視化する
(auth.status の既存パターンに揃える)。資格情報の保護
(C-01: 平文退避なし)と、書き込み系操作の fail-closed は維持する。

### D-5. TUI は `ac tui` サブコマンド + ratatui/crossterm

architecture.md §5 が既に ratatui/crossterm を規定済み。
TUI は CLI と同じ `ac-ipc` クライアント経由でデーモンの
ドメイン契約を利用し、TUI 固有の状態管理・ドメインロジックを
持たない。イベント購読 IPC は未実装のため、垂直スライスでは
`eval.status` 等のポーリングを使う(イベントストリームは後続)。

## Consequences

- パーサ修正は全下流(problem get/copy、algorithm test/cases、
  rules period)を一括で実用化する最優先事項。
- サンプル永続化・システムケース取得は testcase acquisition
  の一貫した操作体系として `docs/cli.md` に追記する。
- TUI は P5 の完全形ではなく垂直スライスとして先行し、
  #39 の残り(精進・分析・ダッシュボード)は後続 Issue に残す。

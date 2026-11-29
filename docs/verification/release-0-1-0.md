# release-0-1-0 リリース候補 検証記録

`release-0-1-0` のリリース候補に対する包括的検証の記録。
個別機能の受入は `p2-a-slice.md` / `p2-h-slice.md` /
`ahc-real-archive.md` を参照。本記録は固定候補に対する
品質・実機・実用性の横断検証をまとめる。

## 1. 対象と方法

- **対象コード**: `7723298`(PR #92 merge 後の `release-0-1-0` 先頭)。
  本記録と `docs/cli.md` の追記のみを加えたコミットを最終候補とし、
  コード差分は `7723298` と同一である。
- **検証方針**: 実 atcoder.jp へのトラフィック・実提出・実資格情報は
  使わない。ネットワーク面は `AC_ATCODER_FIXTURE_DIR` の
  スクリプト化 fixture、実機面は各 OS ネイティブ環境での
  ビルド・テスト・E2E に限定する。認証と実提出のみが人間境界
  (#51)。

## 2. 品質ゲート(固定 SHA)

| ゲート | コマンド | 結果 |
| --- | --- | --- |
| fmt + clippy + test | `mise run check` | green。clippy `-D warnings` 通過、workspace テスト **374 件全 pass / 0 fail**(ac 69, ac-algorithm 27, ac-daemon 15, ac-heuristic 80, ac-ipc 23, ac-network 42+12, ac-services 63, ac-session 43) |
| 統合ゲート | `mise run validate:integration` | green(`check` と同一) |
| E2E(fixture) | `scripts/e2e/run.sh` | **74/74 PASS**(accepted / unknown 両シナリオ、auth import/status/logout 含む) |

## 3. OS 別実機検証

| 環境 | 到達経路 | `cargo test --workspace` | E2E | `ac doctor` |
| --- | --- | --- | --- | --- |
| macOS arm64(開発機) | ローカル | green(374 件) | 74/74 PASS | 正常 |
| Linux native Debian 13(`herdr-shared-vps`) | ssh | green(374 件) | **74/74 PASS** | 実行可。注記は §5 |
| WSL2 Ubuntu(`devnode-wsl-worker-1`、Windows node 経由) | ssh → `wsl` | green(374 件) | **74/74 PASS** | 正ツール検出、データ dir 書込可 |
| Windows native(`devnode-win-uuu-recreated`) | ssh | green(同一コード、rustup toolchain) | daemon は POSIX-only で fail-closed(ADR-0006、仕様どおり) | 外部ツール全検出 |

- Windows については PR #92 の `windows` CI job(fmt + clippy +
  workspace test、`windows-latest`)も同一コードで green。
  ネイティブ実機では `cargo test --workspace` green と
  `ac.exe doctor` のツール検出を確認済み。
- WSL2 ではデーモン・IPC・ジョブの POSIX 経路が実環境で完動した
  (E2E が実デーモン経由のため)。
- Linux VPS はシステムに C コンパイラがなく、リンクに zigcc
  (`~/opt/bin/cc`、clang 20 shim)を使用した。`g++` を要求する
  doctor 項目は `not found` と表示される(§5)。

## 4. 実アーカイブ・縦スライス受入(再掲)

- AHC 実ツール: ahc001(2021 legacy batch)/ ahc073(2026 batch)/
  ahc074(2026 interactive)の実 zip で prepare→eval→score 完走。
  詳細と SHA-256 は `ahc-real-archive.md`。
- P2-A / P2-H 縦スライス受入は `p2-a-slice.md` / `p2-h-slice.md`。

## 5. 既知の制約・残存事項

- **デーモンライフサイクル**: `ac daemon stop`/`restart` と
  バージョン stale 検出を導入済み(#86)。ジョブ・eval・提出の
  保全は adopt/recover 機構で担保。残存ギャップ(capability 検出、
  unknown method 誘導、stop 時警告、endpoint/state root 独立解決)
  は Issue #93(P2、非ブロッカー)に記録。
- **認証情報ストア**: OS キーストア必須(C-01、平文退避なし)。
  ヘッドレス Linux/WSL では secret-service プロバイダ
  (gnome-keyring・keepassxc 等)が必要。`docs/cli.md` に追記済み。
- **Windows**: デーモン・IPC・ジョブは Phase 1 では POSIX-only
  (ADR-0006)。`cargo test`/`doctor` は動作するが対話機能は
  Unix 系のみ。`docs/platforms.md` 参照。
- **mise 管理 rust on Windows**: rustup toolchain 直指定が確実
  (mise の rust は broken symlink になる事例を観測)。
- **`ahc*` スラッグ自動判定**: `contest join --kind` 省略時の
  heuristic 判定を `docs/cli.md` に追記済み。
- **VPS 環境**: `~/.local/state/ac` が root 所有で herdr-shared
  ユーザーから書込不可(検証用の別 state dir では影響なし)。
  実利用時は権限修正が必要。
- **ホスト環境**: 開発機のディスク逼迫により Docker Desktop /
  colima が I/O エラーで停止中(本リポジトリの検証には影響なし、
  回復は利用者判断)。

## 6. 人間依存として残る項目

- **#51**: 実 atcoder.jp での公式認証(`ac auth import`)と
  実提出。自律検証は fixture で完結済み。
- **#52**: 実機項目の残り(Windows ネイティブでの対話利用、
  OBS セットアップ等)。自律実行可能分は本記録で消化。
- **PR #4**: `release-0-1-0` → `main` のマージは明示承認待ち。

## 7. 実用化候補の再 freeze(2026-11-29)

実用化スプリント(Issue #103)で `98253e0` の freeze を解除し、
実 atcoder.jp を対象にした実機 dry-run で検出した欠陥・機能差を
全て修正した上で、**`1dd8e12`(PR #112 merge 後の
`release-0-1-0` 先頭)を新候補として再 freeze** した。

### 7.1 固定候補の品質ゲート

| ゲート | コマンド | 結果 |
| --- | --- | --- |
| fmt + clippy + test | `mise run check` | green(`1dd8e12`) |
| E2E(fixture) | `scripts/e2e/run.sh` | **74/74 PASS** |
| Windows CI | windows-latest job | green(PR #112 head `14c318d` で check+windows pass) |

### 7.2 実 atcoder.jp dry-run(匿名・終了済みコンテスト abc486)

`~/.cargo/bin/ac`(cargo install、release build)と実 daemon で実施:

- `contest join --participation practice` → workspace 生成・全7問題
- `problem get` → 実問題文・制約・サンプルを取得(#94 で実 HTML 対応)
- `problem samples --all` → 全7問題・計12サンプルペアを
  `testcases/samples/` に永続化(`.meta.json` provenance 付き)
- `algorithm test` → 永続化サンプルを `sample` kind で実行。
  既存解答の出力形式バグを正しく FAIL 検出 → 修正後 2/2 PASS
- `ac daemon restart` でバイナリ更新後の daemon 世代交代を確認
  (#86 の stop/restart + #115 の registry 正規化が実機で機能)

### 7.3 実導入先

| 環境 | 導入 | 状態 |
| --- | --- | --- |
| macOS arm64 | `cargo install --path crates/ac` → `~/.cargo/bin/ac` | v0.1.0(`1dd8e12`)、doctor 正常 |
| WSL2 Ubuntu | 同上 → `~/.cargo/bin/ac` | v0.1.0(`1dd8e12`) |
| Windows native | 対話機能は Phase 2(ADR-0006)。`cargo test`/`doctor` は CI+実機で検証済み | `docs/platforms.md` 参照 |

### 7.4 TUI

`ac tui`(ratatui/crossterm、PR #112)を実装。Sessions →
Contests → Problems → Statement → Test → Submit →
Submissions → Experiments → Status の垂直スライス。
IPC のみ使用・ドメインロジック重複なし。PTY smoke で実描画と
`q` 終了を確認済み(worker 報告)。非 TTY では明示エラーで終了
(実機で確認)。

### 7.5 残存 Issue・既知の制約

- **#93**(P2): daemon capability/protocol 検出・build identity・
  stop 時活動警告 — 非ブロッカー
- **#106**: macOS キーチェーンの ACL 確認ダイアログが credential
  store 読み取りをブロックし、CLI が無期限ハングし得る。
  今回の実機で顕在化(バイナリ更新のたびに再確認が必要)。
  恒久対応は別 Issue で検討
- **#100 実 fetch**: Dropbox 公式経路の実取得はユーザー自身の
  Dropbox API トークン(`{data_dir}/tokens/dropbox.json`)が前提。
  実装と fixture 検証は完了、実 fetch はトークン設定後
- **#51/#52**: 実 atcoder.jp 認証(`ac auth import`)・実提出、
  Windows ネイティブ対話利用・OBS — 人間境界として継続

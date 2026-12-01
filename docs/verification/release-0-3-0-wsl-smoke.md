# release-0-3-0 公開前 WSL スモーク記録

Issue #281 / PR #236 最終レビューの残件「WSL の代表経路を公開前の
最小スモークで確認」に対応する記録。v4 記録
(`release-0-3-0-candidate-v4.md`)は macOS のみだったため、
WSL2 の代表経路を別途確認した。

## 対象

- 環境: WSL2 Ubuntu(`devnode-win-uuu-recreated` の Windows node
  経由 `wsl.exe -d Ubuntu`。WSL 直結 ssh(22224)は不通のため
  従来通り Windows 経由)。
- バイナリ: `ac 0.3.0` debug build、worktree
  `~/ac-030-smoke` @ `22c5c37`。その後 release-0-3-0 は
  `40e7b45`(PR #280 マージ)へ進んだが、差分は
  `scripts/release/publish.sh`・`publish_test.sh`・ci.yml のみで
  `crates/` 配下に変更がなく、バイナリは同一。
- ビルド: `cargo build -p atcoder-cli`(dev profile)2m38s、
  rustc 1.100.0 / cargo 1.100.1。

## 結果

| 確認項目 | 結果 |
|---|---|
| `ac --version` | `ac 0.3.0` |
| `ac doctor` | 外部ツール検出・データ dir 正常。credential store はヘッドレス既知の制約で `No default store`(docs/platforms.md 記載の想定内) |
| `ac contest list` | 実 atcoder.jp への匿名 GET が完動しコンテスト一覧を返す(daemon 自動起動・IPC・永続化の POSIX 経路が実環境で完動) |
| `ac tui`(pty) | `script` 経由の疑似端末で起動・ホーム描画・`q` 終了 exit 0(alt-screen 出入りを確認) |

## スコープ外

- TUI の全フロー(join→test)は macOS の v4 記録でカバー済み。
  WSL では起動・終了の最小確認に留めた。
- `cargo install atcoder-cli --version 0.3.0` による
  レジストリ導入は公開後の検証項目(Issue #281)。

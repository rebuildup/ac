# v0.5.0 候補 新規環境 install→競技フロー proof

- 対象: macOS arm64(この機体)。binary は `cargo build --release
  --locked -p atcoder-cli --bin ac` を CI の asset 命名・
  `.sha256` sidecar と同じ手順で梱包したもの
  (`ac-aarch64-apple-darwin.tar.gz`、sha256 は同 dir の
  `.sha256` ファイル)。配布経路そのもの(mise github backend /
  GitHub Release)は tag 公開後にのみ実測可能で、ここでは
  「同一アーティファクトの展開→利用」を検証した。
- 環境: 新規 dir `.tmp/install-proof/`、`HOME`/`XDG_*` を
  空 dir に差し替え。開発 checkout の `ac`・グローバル
  `~/.local/bin/ac` には触れていない。

## 実施と結果(`install-proof.log` / `tui-home.*` / `tui-unit.*`)

1. tarball 展開 → `.tools/bin/ac`、`ac --version` = `ac 0.5.0`
2. `ac doctor`: 外部ツール一覧を正常表示。project 未初期化を
   正しく診断(`no ac project root found`)
3. `ac project init` → `.ac/project.json` marker + endpoint
   `.ac/ac.sock` が project 内に生成されることを JSON で確認
4. `ac project unit-init` → ローカル unit binding 作成
5. `src/main.rs`(A+B) + `testcases/case1/{in,out}.txt` を配置し
   `ac algorithm test` → **1 cases: 1 pass**(build ok 111ms)
6. source 修正後の再 test も PASS(同一 run の CLI 観測)
7. `ac tui` 実 PTY: Home に `p1 Algorithm · local`、unit view に
   `1 cases · 1 pass` + `submit n/a — local work unit` —
   CLI と同一 run を TUI で観測(`tui-home.png/txt`,
   `tui-unit.png/txt`)
8. 外部書き込み監査: 差し替えた HOME/XDG 4 箇所に ac 由来の
   ファイル 0 件(検出された 2 件は mise/gh 自身の生成物)

## x86_64-apple-darwin smoke(`x86_64-smoke/`)

release-0-5-0 head `ad5d927` 系の `cargo build --release
--target x86_64-apple-darwin` 産物を Rosetta 経由で実行
(`arch -x86_64`)。新規 project `/tmp/ac-x64-smoke` で:

1. `ac --version` = `ac 0.5.0`、`ac project init` / `unit-init` /
   `unit-resolve` / `doctor` すべて正常(project-local daemon
   `.ac/ac.sock` 起動)
2. `src/main.rs` + `Cargo.toml` + `testcases/samples/` を配置し
   `ac algorithm test` → **1 cases: 1 pass / CasePass**
   (`session: null` の sessionless unit として解決)
3. `ac tui` 実 PTY: Home に `hello Algorithm · local`、unit view
   に Target/Analysis/Test/Submissions が描画
   (`tui-home.*` / `tui-unit.*`)

既知 gap: problem-first shortcut(`ac test`/`ac run`)は
sessionless unit を解決できないが、namespaced
`ac algorithm test|run` と TUI は正常 — Issue #579 に記録、
v0.5.0 非ブロッキングとして disposition を要 triage。

## 未カバー(公開後ゲート)

- mise `github:` backend による Release asset 解決・checksum
  検証・lockfile 固定は tag/Release 存在後にのみ検証可能
  (readiness 記録の人間/事後作業 #3)。
- 公式問題取得・認証・実提出は AtCoder ログインが必要な人間
  ゲート。fixture E2E(scripts/scenarios)は CI/ローカルで別途
  実施済み。
- Windows/WSL 実機は #465 スコープ。

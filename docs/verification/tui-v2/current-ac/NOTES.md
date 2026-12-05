# 現行 ac TUI 画面の観察(T01 設計証拠)

TUI v2 が置き換える現行 `ac tui` の実画面。観察日: 2026-12-04、
release-0-5-0(v0.4.0 還流後)の `target/debug/ac`、fixture transport
(`AC_ATCODER_FIXTURE_DIR`)で実 PTY 駆動。再現: `scripts/tty-evidence/run.sh anon`。

## 観察した画面(120×40)

| ファイル | 現行 Screen | v2 移行先(画面契約 §4) |
|---|---|---|
| `anon-home.txt` | `Home` | Home(Home recent / discover 導線) |
| `anon-setup-contest.txt` | `Contest`(join setup) | Discover detail / Join wizard |
| `anon-joinfail.txt` | `Problems`(内部 session ID 表示) | Algorithm workspace(Problems sidebar) |

## 現行構造の問題点(v2 が解消する対象)

- 全画面が `┌─…─┐` の全枠 box で囲まれ、内部 session ID
  (`s-18ecd4202d7439f8-518d-0`)・daemon 状態・生 key 列挙が常時表示される。
- `PROBLEM NAME DIR TIME MEM` のような表形式列挙で、対象(競技・問題)の
  コンテキストが画面遷移ごとに失われる。
- footer は `↑↓/jk select · Enter open · c contest · u url …` と全 key を
  羅列し、context 別の主要操作が区別できない。
- これらは screen-contract §1「全領域の枠囲いをしない」「内部 ID を
  入力させない」「footer は主要3〜5操作と palette だけ」への直接の
  差分として記録する。

## Screen 移行台帳の照合結果

`crates/ac/src/tui/mod.rs` の `enum Screen` 全 29 variant を
screen-contract §4 の移行表と照合した。未収録 variant はなく、
`Experiments`/`ExperimentDefine` は表で1行に集約されている。
対応は完全であり、正本の修正は不要(詳細は
`docs/requirements/tui-v2/mocks/INDEX.md`)。

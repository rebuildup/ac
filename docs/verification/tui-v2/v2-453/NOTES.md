# TUI v2 実画面証拠(T03 / issue #453)

TUI v2(`AC_TUI_V2=1 ac tui`)の Home / Discover / Join wizard の実 PTY
証拠。観察日: 2026-12-05、branch `453`、fixture transport
(`AC_ATCODER_FIXTURE_DIR`)で実 daemon 経由。再現:
`scripts/tty-evidence/run.sh v2home`(scenario: `v2home.exp`)。
端末 120×36・dark の実 renderer 出力を `vt100dump` で再構成したもの。

## 画面一覧

| ファイル | 状態 | 確認ポイント |
|---|---|---|
| `v2-home-empty.txt` | Home・匿名・session なし | action 行のみ + `none yet`、全枠 box なし |
| `v2-discover.txt` | Discover・contest.list 取得後 | 検索 field・一覧・detail pane の 3 領域 |
| `v2-join-title.txt` | Join wizard Title | 全 step 一覧表示・Rules notice・footer |
| `v2-join-review.txt` | Join wizard Review | `▸ Review` active marker・review summary |
| `v2-join-confirm.txt` | Confirm overlay | `Join this contest?`・Cancel/Confirm |
| `v2-join-done.txt` | join 完了後 Discover | overlay 解放・detail 維持 |
| `v2-home-recent.txt` | Home・join 後 | recent row `abc351 Algorithm · Practice` |
| `v2-home-recent-refresh.txt` | Home `r` refresh 後 | session.list 再取得で recent 維持 |

## フロー実測

`c`(Home→Discover)→ Enter(search 確定)→ Enter(detail focus)→
Enter(join wizard)→ Enter×4(Title→Participation→Workspace→Review)→
Enter(Confirm)→ Tab(Confirm 選択)→ Enter(`contest.join` 実行)→
Esc(Home)→ `r`(refresh)。fixture の `contest.join` は practice
参加として受理され、`session.list` に session が現れることを
Home recent で確認した。

## 補足

- wizard の Enter 遷移は「次 step」1 操作。Review での Enter が
  confirm gate に入り、Tab で Confirm を選んで Enter で送信する
  (schema: `Overlay::Confirm(ConfirmKind::Join)`)。
- `contest.show` の `rules.divisions` に `With AI`/`Human Only`
  が無い contest では Division step は出ない(abc351 は非分割)。
  分割 contest の Division step と `with_ai`/`human_only` param は
  `interaction.rs` の fixture test
  `join_wizard_division_step_and_with_ai_param` で検証済み。

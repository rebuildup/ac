# TUI v2 実画面証拠(T04 / issue #454)

TUI v2(`AC_TUI_V2=1 ac tui`)の Algorithm workspace の実 PTY 証拠。
観察日: 2026-12-05、branch `454`、fixture transport
(`AC_ATCODER_FIXTURE_DIR`)で実 daemon 経由。再現:
`scripts/tty-evidence/run.sh v2alg`(scenario: `v2alg.exp`)。
端末 120×36・dark の実 renderer 出力を `vt100dump` で再構成したもの。

## 画面一覧

| ファイル | 状態 | 確認ポイント |
|---|---|---|
| `v2alg-statement.txt` | Statement・problem.get 取得後 | sidebar problem 一覧・header・制約/出力/サンプル |
| `v2alg-statement-extra.txt` | `r` refresh + `g` samples 後 | `samples synced` notice |
| `v2alg-tests.txt` | Tests・`t` 実行後 | build ok・2/2 PASS・case detail・metrics |
| `v2alg-analysis-source.txt` | Analysis Source sub | pipeline 説明・`s`/`x`/`r` ヒント |
| `v2alg-analysis-spec.txt` | Analysis Spec sub | `no spec built yet`・`b` Build / `r` Reload |
| `v2alg-analysis-max.txt` | Analysis Max sub | cost expression 入力欄 |
| `v2alg-analysis-io.txt` | Analysis IO sub | reader style radio(token/scanner/line/proconio) |
| `v2alg-submissions.txt` | Submissions | 空履歴 + `u Submit` / `r Refresh` |
| `v2alg-submit-preview.txt` | `u` submit preview | 匿名は auth required で notice(送信 POST なし) |
| `v2alg-submit-result.txt` | preview 失敗後 | notice が本文最終行を専有(重なりなし) |
| `v2alg-copy-picker.txt` | `c` copy chooser | Statement/Samples/Link radio overlay |
| `v2alg-copy-done.txt` | copy 実行後 | `copied to clipboard` notice |
| `clipboard-v2alg.txt` | clipboard 実測 | statement 本文がそのまま capture された |
| `v2alg-problem-b.txt` | sidebar で問題切替 | `abc351_b` statement へ遷移・sidebar 選択移動 |
| `v2alg-sidebar.txt` | Ctrl+B sidebar toggle | sidebar 非表示で main 全幅 |
| `v2alg-editor-returned.txt` | `e` editor round-trip | `AC_EDITOR` stub が `a/src/main.rs` を open |

## フロー実測

join(Discover wizard)→ Esc で Home → recent session `jj`+Enter で
resume → `session.resolve` → `problem.list` → 先頭問題 `abc351_a` の
Statement 着地 → `r`/`g` → `2` Tests で `t` 実実行(debug build、
sample 2 case PASS)→ `3` Analysis で `[`/`]` subtab 巡回 →
`4` Submissions → `1` Statement で `u` submit preview(匿名は
`authentication required` notice、confirm overlay は preview 成功時
のみ開く)→ `c` copy picker → Enter で clipboard → `e` editor →
Tab×2 で Sidebar focus → `j`+Enter で `abc351_b` へ問題切替 →
Ctrl+B で sidebar toggle。

## 補足

- `submit.preview`→confirm→`submit.send`→`submit.status` poll の
  confirm→send 経路は匿名 fixture では auth required で止まるため、
  `interaction.rs` の `submit_gate_requires_explicit_confirm` test が
  session.get→resolve_submit→preview→confirm→send の全 chain を
  検証している。
- `source.analyze` は persisted spec + Charon が前提のため本
  scenario では未起動(idle 画面のみ)。spec.build/max.solve/
  io.generate の起動経路は dispatch 実装済み。
- `vt100dump.rs` を全角文字対応に修正済み(従来は 1 文字=1 cell で
  日本語本文がずれて phantom 文字が出ていた)。
- daemon chained fetch(session.resolve→problem.list→problem.get 等)
  が `Runtime::drain` で drop されていた bug を修正 — drain が
  reducer の返す Effect を呼び出し側へ返し、v2 loop が
  `execute_effects` で daemon/local に振り分ける。result 着地時の
  redraw も `drain` の touched フラグで保証。

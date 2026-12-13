# Issue #500 残存範囲の限定是正 — 実PTY証跡

2026-12-15 取得。対象は branch `500` の debug build
(`target/debug/ac`、workspace `cargo build` 成果物)。
実TTYは PTY + `pyte` エミュレータで画面をテキスト化したもの。
fixture は `scripts/scenarios/fixtures` の abc351
(`AC_ATCODER_FIXTURE_DIR` 経由、statement/spec 取得のみ)。

## 環境

- project root: `/tmp/ac-evidence-500/proj`(`ac project init`)
- sessionless local WorkUnit: `a-local/x`
  (`ac project unit-init`、公式接続なし、task `x`)
- sessionless 公式 WorkUnit: `official-ws/b`
  (`.ac/workspace.json` の contest mapping を持つ dir で
  `ac project unit-init` → `official.abc351_b` 添付。
  **open session なし**。`ac analyze spec build abc351_b` で
  fixture statement から実 `analysis/spec.json` を生成)
- 観測TUIは `ac tui` を project root で起動した実daemon。
  編集はすべて外部プロセスによるファイル書き換えで、
  TUIへの入力は画面遷移のみ(自動実行の起動操作なし)

## ファイル対応

### sessionless unit の観測面

- `home-work-units.txt` — Home の Work units 節。
  `local x`(Algorithm · local)と `official b`
  (Algorithm · abc351/abc351_b)が session なしで同一一覧に出る
- `official-unit-observation.txt` — 公式 unit `b` の観測面。
  Analysis 節に watcher が積んだ sessionless run
  `analysis-18f0bae7a2efc470-7e2a-0` と `automation blocked`
  (Charon 未導入の環境要因)、Test 節に `6 cases · 2 pass · 4 exec`
  の自動実行結果、submit gate は `arm off`
- `local-unit-route.txt` — local unit `x` の観測面。
  `spec missing`(spec source なし → analysis gate が正しく閉じる)、
  Test 節は前世代の結果 `7 cases` を表示
- `local-unit-after-save.txt` — `src/main.rs` 外部保存直後。
  `analysis stale — source changed since the recorded run` と
  automation 状態が新 generation を反映し始める
- `local-unit-run-settled.txt` — 新 generation の自動test完了後。
  build `544ms`・`7 cases` の最新結果に更新

### durable record / run provenance(ground truth)

- `local-unit-automation.json` — `a-local/x/.ac/automation.json`。
  保存ごとに `test_generation` が進み `test_history` に
  4世代分の run が記録される。最新は外部保存→
  `test-18f0bb0b13b6c398-7e2a-4`(finished)
- `official-unit-automation.json` — `official-ws/b/.ac/automation.json`。
  `analysis_source_hash` + `analysis_run` が記録され、
  spec gate を通った sessionless analysis が queue されている
- `local-unit-test-report.json` / `official-unit-test-report.json` —
  `.ac/test-reports/` の実 report。両方とも
  `"session": null` + `"unit": "unit-…"` の provenance で、
  `problem`/`task` が unit binding 由来

## 観測された挙動の対応

- daemon 起動後の初回安定 scan で、両 sessionless unit に
  自動test が queue される(local: `…-0` finished、
  official: `…-1` finished)。session workspace が存在しない
  project でも watcher が unit を canonical に解決する(#500)
- `official-ws/b` は `analysis/spec.json` が存在するため
  自動analysis も queue される。run は Charon 未導入で
  `blocked` に落ちるが、queue・provenance・record までは
  session problem と同一経路(#500「対応箇所でのみ analysis」)
- local unit `x` は spec source を持たないため analysis run は
  一切 queue されない(spec.json の捏造なし、gate が閉じる)
- `src/main.rs` の外部保存 → coalesce 安定後に新 generation の
  自動testが queue・完了。同一 bytes の再書き込みでは
  generation が変わらず新 run は積まれない(dedup)
- `testcases/extra5.in` の追加 → testcase tree を含む digest が
  変わり新 generation・新 run が積まれる
- submit arm は unit では評価経路に到達しない
  (`contest_session: None` のため `maybe_armed_submit` は
  呼ばれない)。TUI 上も `arm off` のみ表示

## 既知の制限

- analysis run の完走は Charon binary が環境にないため未検証。
  queue・spec gate・record・status 取得は実 daemon で確認済み
- session workspace との重複 watch 防止・opt-out・世代再訪は
  `daemon::tests::save_watcher_*` の unit test で担保
  (実PTYでは session を張っていない)

# Issue #504 残存要求の局所是正 — 実PTY証跡

2026-12-14 取得。対象は branch `504` の debug build
(`target/debug/ac`、workspace `cargo build` 成果物)。
実TTYは `script` 相当の PTY + `pyte` エミュレータで画面を
テキスト化したもの。fixture は `scripts/scenarios/fixtures` の
abc351(AtCoder fixture `AC_ATCODER_FIXTURE_DIR` 経由)。

## 環境

- project root: `/tmp/ac-evidence-504/proj`(`ac project init` +
  `ac get abc351 a` で contest ws `contest/ws/a` を用意)
- sessionless WorkUnit: `a-local/x`(`ac project init` 配下の
  公式接続なし local unit、task `x`)
- 観測TUIは別プロセス・別PTY。CLI発火は `ac algorithm test` /
  `ac algorithm interactive run` を第2PTYで実行

## ファイル対応

### sessionless WorkUnit の選択・観測(修正1)

- `home-work-units.txt` — Home の Work units 節。公式接続なしの
  `local x` と公式 task units(`a`/`b`/`c`)が同一一覧に出る
- `unit-route-wide.txt` — 120x36。unit `x` を選択した観測面。
  Target は実 source path・`problem x · local x`・公式URLなし、
  submit gate は `policy test_only` で提出先なしを明示
- `unit-test-wide.txt` / `unit-test-narrow.txt` — Test 節。
  120x36 では比較合格 `2 pass` と実行検査 `3 exec` が分離表示、
  60x20 でも件数要約 `5 cases · 2 pass · 3 exec` が残る
- `unit-sync-before.txt` → `unit-sync-after-noinput.txt` —
  Test 節 focus 後に別PTYで `ac algorithm test` を実行し、
  TUIへ一切入力せずに `extra4` case と計測値(29ms→256ms)が
  反映されることを確認(daemon event → fetch-on-select 経路、
  約2秒で画面更新)

### 公式session unit の外部保存同期(既存経路の対照)

- `session-route.txt` — session unit `a` の観測面(公式URLあり)
- `session-after-external-save.txt` — `src/main.rs` へ外部追記後、
  無操作で build が `2ms → 336ms` の再実行結果に更新

### 対話run の turn 送受信・baseline 復元(修正3)

- `interactive-run-local.txt` — 対話run側PTYの transcript
  (`> turn-one` / `> echo:turn-one`)
- `interactive-tui-baseline.txt` — run 開始**後**に開いたTUIが
  `interactive.sessions` baseline で `run-27670… · running` を復元
- `interactive-turn1.txt` / `interactive-turn2.txt` — turn 送信ごとに
  `1 turns → 3 turns` と running 状態・turn数が逐次更新
- `interactive-run-end-local.txt` — 対話run側の終端
  (`verdict: {"incomplete":{"reason":"cancelled"}}`)
- `interactive-tui-end.txt` — 別TTY TUIが `finished · 4 turns` と
  verdict tail を終端前/後に観測

## 既知の制限

- 対話session行は Test 節の下端に最大3件・status優先で描画。
  60x20 未満の下限は本件の検証範囲外(既存の縮退規則に従う)
- 終了済みsessionも baseline に残るが、観測は最新id順3件まで
- `analysis blocked` / `spec ready` 等は fixture 由来の実状態であり、
  本件の変更とは無関係

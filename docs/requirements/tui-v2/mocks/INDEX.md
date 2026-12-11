# TUI v2 セルモック(T01 設計証拠)

> 改訂注記（#496、2026-12-12）：本モック群は機能別tab前提の設計証拠として保存する歴史的記録である。現在の規範は [local-first.md](../../local-first.md) §10 の縦方向観測面であり、tab構成のモックを新規実装の受入に使わない。

screen-contract / surface-contract の実装規範を、terminal cell 単位の
文字グリッドへ落とした設計検証用モック。**製品の仮実装ではない**。
production 実装(T02〜)はこのグリッドを契約テストの期待値として使う。

## 規約

- 各ファイルは端末全画面を表す。`120x36/` は W=120,H=36、`80x24/` は
  W=80,H=24 の代表サイズ。60×20 / 100×30 の振る舞いは画面契約 §1 の
  条件分岐に従い、T07 の resize stress で検証する。
- `<…>`・`…` は fixture 可変部(問題名・パス・数値)を示す。実値は
  fixture/daemon response に従う。
- 行頭の `│` は RowList の選択行 marker(screen-contract §2)。
- `[Tab]` は active tab、`(•)` は選択済み radio/checkbox。
- 末尾空白は意味を持たないため削ってある。末尾の空行も省略してあり、
  ファイルの最終行が画面最下行とは限らない。実装では footer を最下行、
  header を先頭行に配置する(screen-contract §1)。列位置が意味を持つ行
  (sidebar・表・modal)は契約の寸法式どおりに配置している。
- modal/picker/help/palette/error は背景 dim 上の overlay として描き、
  最終行に背面 route の footer を残している。
- ファイル配置は surface ごとの subdirectory(`alg/`・`heuristic/`・`form/`・
  `overlay/`)に整理し、basename の hyphen を 1 個以下に抑えている。
  mock 内容は PR #449 の canonical と同一で、配置のみ repository の
  命名規約へ適合させた。

## 寸法の適用

- 120×36: sidebar 28列 + gap 2 + main 残幅(88列)。
- 80×24: sidebar 非表示、main 全幅。問題/実験の選択は `Ctrl+B` の
  picker overlay で行い、対象コンテキストは header
  (`ac / ABC 486 / C`)と main 見出しで維持する。
- modal は幅 min(76, W-4)・高さ min(22, H-4) に収め、内側左右1 cell。

## Surface → モック対応

| surface-contract §1 | 120×36 | 80×24 | 備考 |
|---|---|---|---|
| Home(空) | home-empty.txt | home-empty.txt | Find contest が初期 focus |
| Home(履歴あり) | home-recent.txt | home-recent.txt | recent は最終活動降順 |
| All sessions picker | overlay/sessions.txt | overlay/sessions.txt | Picker overlay として描画 |
| Discover | discover.txt | discover.txt | wide=一覧/詳細2領域、compact=一覧→詳細 |
| Join wizard | join-wizard.txt | join-wizard.txt | review step を代表表示 |
| Algorithm / Statement | alg/statement.txt | alg/statement.txt | |
| Copy picker | overlay/copy.txt | overlay/copy.txt | overlay |
| Algorithm / Tests(pass) | alg/tests-pass.txt | alg/tests-pass.txt | |
| Algorithm / Tests(fail) | alg/tests-fail.txt | alg/tests-fail.txt | |
| Algorithm / Analysis / Source | alg/analysis-source.txt | alg/analysis-source.txt | |
| Algorithm / Analysis / Spec | alg/analysis-spec.txt | alg/analysis-spec.txt | |
| Algorithm / Analysis / Max | alg/analysis-max.txt | alg/analysis-max.txt | |
| Algorithm / Analysis / IO | alg/analysis-io.txt | alg/analysis-io.txt | |
| Algorithm / Submissions | alg/submissions.txt | alg/submissions.txt | detail 行を含む |
| Submit preview(Algorithm) | overlay/submit-confirm.txt | overlay/submit-confirm.txt | overlay・Cancel 初期選択 |
| Heuristic / Overview | heuristic/overview.txt | heuristic/overview.txt | Compare tab 例は契約 wireframe と同構造 |
| Toolset form | form/toolset.txt | form/toolset.txt | |
| Heuristic / Seeds | heuristic/seeds.txt | heuristic/seeds.txt | |
| Seed form | form/seed.txt | form/seed.txt | overlay |
| Experiment form | form/experiment.txt | form/experiment.txt | overlay |
| Heuristic / Evaluation | heuristic/evaluation.txt | heuristic/evaluation.txt | |
| Heuristic / Compare | heuristic/compare.txt | heuristic/compare.txt | |
| Heuristic / Submissions | heuristic/submissions.txt | heuristic/submissions.txt | |
| Submit preview(Heuristic) | heuristic-overlay/submit-confirm.txt | heuristic-overlay/submit-confirm.txt | overlay |
| Status | status.txt | status.txt | |
| Auth form | form/auth.txt | form/auth.txt | masked 入力・overlay |
| Help | overlay/help.txt | overlay/help.txt | overlay |
| Palette | overlay/palette.txt | overlay/palette.txt | overlay・query `test_` |
| Error/detail overlay | overlay/error.txt | overlay/error.txt | overlay |

## 設計上の確定事項・未解決事項

- **OpenCode 観察との整合**: `docs/verification/tui-v2/opencode-2.4.4/`
  の実画面と本モックを照合。採用した構造(文脈を保つ主領域、幅に応じた
  sidebar、検索可能な全操作、状態に応じたキー表示、静かな背景面と
  局所的強調、入力欄のみの枠)は一致。OpenCode の下端 status bar
  中心・sidebar 属性 pane・chat 前提の遷移は採用せず、ac の
  header/footer・選択/進捗 sidebar・競技 route を維持する(理由は
  NOTES.md)。
- **現行画面との照合**: `enum Screen` 29 variant は全て移行表に対応
  (docs/verification/tui-v2/current-ac/NOTES.md)。内部 ID・全枠・
  key 羅列は v2 で撤去対象として確定。
- **modal の枠**: 画面契約は「全枠 border は modal と明示的な入力欄に
  限る」と許容する。本モックは dialog を `┌─┐` で囲むが、実装は
  surface/chrome を分離し、modal 外周の二重枠(外側 panel + 内側
  dialog)を作らないこと。
- **Discover compact**: 契約は「compact で一覧→詳細」。80×24 モックは
  一覧と選択中概要を同一画面に圧縮配置した。実装では幅に応じて
  一覧→詳細遷移(overlay または置換)を選び、一覧項目の必須情報
  (競技名・開催状態・開始/時間)を欠落させない。
- **Join wizard の step**: モックは review 直前の統合表示。実装は
  同一 overlay 内 step 遷移(draft 保持・戻る可)とし、各 step の
  field/error 表示は surface-contract §1 Join wizard 行に従う。
- **数値・色**: fixture 値(得点・時間・メモリ・スコア)は例示。
  theme token は screen-contract §2 の semantic 値を使い、画面側に
  生色を書かない。
- **未解決(実装時に契約内で確定可)**: sidebar 行の公式 status 表記幅
  (4〜7 cells)の内訳、DataTable の厳密な列幅配分、palette ranking の
  同順位タイブレーク実装詳細。これらは契約の範囲内の実装判断であり、
  画面構成の変更ではない。

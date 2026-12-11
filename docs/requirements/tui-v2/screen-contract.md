# TUI v2 — 画面・操作契約

> 改訂注記（#496、2026-12-12）：機能別タブ（Statement/Tests/Analysis/Submissions）前提のレイアウト、Route型、数字キー規則は [local-first.md](../local-first.md) §10 の縦方向観測面に置き換えた。本文のタブ前提部分は歴史的記録として残し、規範としての優先順位は本注記と local-first.md を上位とする。寸法帯、semantic token、生成管理、focus保持の規則は local-first.md §10 と整合する範囲で維持する。

[Spec](spec.md) の実装規範。座標・寸法の単位は terminal cell。画面例の競技名・値は fixture であり本番に固定しない。

## 1. 共通レイアウト

W=端末列、H=行。外周左右1 cell、上端1行 header、下端1行 footer。内側 W-2 × H-2 を body とする。header は左から ac / 競技略称 / 問題記号・画面名、右端に mode / 接続異常のみ（正常時は小さい connected 表示可）。競合時に右側の補助情報から省略し対象名は残す。footer は左に現 context の主要 action、右に Ctrl+P Commands。message は body 内の status 行で表示し layout を跳ねさせない。

| 条件 | body の構成 |
|---|---|
| W≥120, H≥24 | sidebar 28列 + gap 2 + main 残幅。main の見出し2行、tab 1行、空き1行、content、action 1行。 |
| 100≤W<120, H≥24 | sidebar 24列 + gap 2 + main 残幅。 |
| 80≤W<100 または H<24 | sidebar は非表示。Ctrl+B で幅 min(28,W-4) の picker overlay。main 全幅、コンテキスト header 維持。 |
| 60≤W<80, H≥20 | header を対象短名に圧縮、tabs は現在＋前後タブ、詳細は縦積み。全 action は palette で到達。 |
| W<60 または H<20 | サイズ不足と必要寸法を1画面で表示、resize/quit 可。元の route、draft、選択は保持。 |

Home は sidebar なし、中央に最大72列の content column、左揃え。上からタイトル、一次操作、最近の競技、補助操作。垂直中央寄せは空状態のみ、件数増加時は上からスクロール。Discover は wide で一覧/詳細の2領域、compact で一覧→詳細。sidebar は問題/実験の選択と進捗だけで、操作ボタンや診断の羅列をしない。sidebar 自体を全枠で囲まない。Ctrl+B は wide でも表示/非表示を切替、対象・focus 復元。overlay は中央、幅 min(76,W-4)、高さ min(22,H-4)、狭幅では body 全体。背景は dim、overlay 内で Tab が巡回、Esc で閉じて元 focus を復元。

## 2. テーマ・プリミティブ

下表は v2 dark/light の初期規範値。terminal-default は foreground/background を Reset とし ANSI 16色で役割を保つ。RGB対応端末のみ RGB を出す。テーマ切替は palette から行い client-local 設定へ保存、daemon を変更しない。別テーマの独自色を画面側に直書きしない。

| semantic token | dark | light | 用途 |
|---|---|---|---|
| canvas | #101012 | #F7F7F8 | 全体 |
| surface | #191B20 | #EDEEF0 | sidebar / code / details |
| selection | #292C36 | #DCE4F7 | 選択面 |
| text | #E8E8EB | #202126 | 本文 |
| muted | #A1A1AA | #5E6069 | 補足・metadata |
| divider | #303035 | #CFD1D6 | 必要な分割線 |
| accent | #A5B4FC | #3659AF | focus / active tab / primary |
| success | #8CBF92 | #28653C | 公式AC / local PASS（ラベル区別） |
| error | #E5A0A0 | #A32E38 | WA / RE / error |
| warning | #E5C080 | #805610 | pending / stale / conditional |
| unknown | muted | muted | 不明・未検証 |

Primitive: Shell、SectionHeading、RowList、DataTable、TabStrip、StatusLabel、CodeBlock、KeyHint、FormField、Dialog、EmptyState、Progress、Notice。RowList は1行/項目、選択行の先頭に縦線（│、ASCII fallback >）＋選択面。focus は selection と別、active pane の見出し/marker を accent。非選択行は色面なし。DataTable は比較に必要な画面のみ、ヘッダと行、罫線なし、数値右揃え、列は意味に基づく最小/最大幅と優先順位。全枠 border は modal と明示的な入力欄に限る。本文・見出しの間に1空行、section 間1空行。タイトル bold は画面/section に限定。情報のラベルをすべて bold にしない。状態は色だけに依存せず AC/PASS/WA/Running/Unknown 等を併記。アイコンは ASCII fallback を備え Nerd Font を必須としない。

Unicode は grapheme cluster と terminal display width で切り詰め、結合文字・全角を途中で切らない。ellipsis は …（ASCII fallback ...）、重要列を先に確保し長い名前・パスは省略、detail/clipboard で完全な値へ。コード・I/O・数式は行と空白を保存して横スクロール可、本文は折返し。選択行が viewport 外へ出る場合は scroll offset を追従。不可視制御文字・ANSI を外部入力からそのまま実行しない。

## 3. 画面構成例（規範的な領域・順序）

### Home（セッション有、120×36）

```text
 ac                                                          Connected
                         ac
                         Competitive programming

                         Find contest…                     c
                         Open URL or contest ID…           o

                         Recent contests
                         │ ABC 486   Algorithm · Practice
                           2/7 solved · abc486
                           AHC 060   Heuristic · Practice
                           1 running evaluation · ahc060

                         Status & sign-in                  i
 ↑↓ Select   Enter Open                                    Ctrl+P Commands
```

0件時は Recent contests を「No recent contests」に置換、Find contest を focus。認証なしは practice 可と1行で示す。内部UUID・daemon ping の羅列は禁止。

### Algorithm / Tests（wide）

```text
 ac / ABC 486 / C                                     Practice · Connected
 Problems                   C. <problem name>
   A  <name>          AC    300 pts · 2 sec · 1024 MiB
   B  <name>          AC    Statement  [Tests]  Analysis  Submissions
 │ C  <name>          WA
   D  <name>           —    Tests                         2/3 passed
   E  <name>           —    ✓ Sample 1                         2 ms
   F  <name>           —    ✓ Sample 2                         2 ms
   G  <name>           —    │ × Sample 3                       3 ms
                            Input
 2/7 solved                 1 2 3
                            Expected             Actual
                            42                   41

                            r Run again   u Submit
 Ctrl+B Problems  Tab Focus  1–4 View                       Ctrl+P Commands
```

Tests は build error → summary → case list → selected case detail の順。W≥100 かつ main≥66なら expected/actual を等幅並置 (gap2)、それ以外は縦積み。差分行を error/success と +/- で識別。case detail は input / expected / actual / stderr / time / memory / failure reason の欠損を隠さない。長い出力は独立 scroll、コピー action を提供。local PASS は sidebar の公式 AC を上書きしない。

### Algorithm / Analysis

```text
 ac / ABC 486 / C                                     Practice · Connected
 Problems                   C. <problem name>
 ...                        Statement  Tests  [Analysis]  Submissions
                            [Source]  Spec  Max  IO

                            Source analysis      Finished · current source
                            Iterations     O(N)   conditional
                            Abstract steps —     unknown
                            Peak bytes     —     upper bound not implemented

                            Bounds  (n results)     filter / sort
                            │ <selected resource bound>
                              <another bound>

                            Guarantee / Domain / Assumptions / Coverage
                            <selected bound detail, scrollable>
                            Auto analysis · current   x Cancel (running only)
 1–4 View  Tab Focus                                       Ctrl+P Commands
```

summary は main-scope の資源量ごとに個別、正確/上界/下界/条件付き/Unknown を区別。空間上界未実装なら明示。結果から O 表記を独断で合成しない。入力変更後は stale を表示し、旧結果を現ソースの保証としない。詳細は式/数値/資源単位/domain/仮定/根拠/未解決/coverage/最適化/終了性、source span、IO結合を保持。全 bound にフィルタ・ソート・ページ/スクロールで到達。Spec は symbols/constraints/unparsed/evidence。Max は式 editor→solve→BoundResult。IO は style selector→preview→write 確認（既存上書き安全契約）。Source は run/status/report/cancel。

### Heuristic / Compare（wide）

```text
 ac / AHC 060 / Experiment 1                           Practice · Connected
 Toolsets                   Experiment 1 · AHC 060
 │ A  ready                 Overview  Seeds  Evaluation  [Compare]  Submissions
 Experiments
 │ Experiment 1             Eval seeds 100 · maximize · baseline main
   Experiment 2             Candidate      Score      Delta     Failed
                            │ trial-2      123456     +4.2%        0
 Running  0                   main         118479      base        0
 Promoted main
                            Selected candidate · comparison evidence
                            <same-seed summary, missing/failure counts>
                            e Evaluate  E Holdout  p Promote  u Submit
 Ctrl+B Context  Tab Focus                                 Ctrl+P Commands
```

候補名、対象toolset、評価/holdout種別、比較方向、seed重複/欠損、失敗数、promoted candidate は明示。スコア系列が取得できる場合のみ棒/推移、値欠損時は捏造せず表。評価進捗は完了/総数と状態。promote は対象候補を明示して確認。Submit は選択と実際の manifest を照合する。

### Command palette

```text
                     Commands
                     > test_
                     │ Run tests                 t
                       Run tests again           r
                       Show test results         2
                     ↑↓ Select  Enter Run  Esc Close
```

action 表示は現在の context に依存する。検索は action title/alias/key の case-fold 部分一致、完全一致→prefix→substring、同順位は定義順。初期候補は context の主要操作→全 action 定義順。query 空なら同順。無効 action は非表示、無効理由を Help から確認可能。Enter で閉じて action を発火、Esc で query 破棄し focus 復元。状態変更系は確認・form へ、直接送信不可。

## 4. 全既存 Screen の移行表

| 旧 Screen (cf6be88) | v2 route / overlay | 主要操作 |
|---|---|---|
| Home, HeuristicHome | Home（同格 mode） | discover, resume, status |
| Sessions, HeuristicSessions | Home recent / all sessions picker | choose, refresh |
| Contests, ContestLookup | Discover / URL dialog | filter, lookup, select |
| Contest | Discover detail / Join wizard | mode, division, workspace adopt/create/path, confirm, retry |
| Problems, Statement | Algorithm / Statement | select, scroll, copy, browser (edit/fetch as advanced) |
| Copy | Copy chooser | link, statement, sample pairs |
| Test | Algorithm / Tests | run, rerun, select case, copy |
| Analysis | Algorithm / Analysis / Spec | build, reload, evidence |
| MaxSolve | Analysis / Max | edit, solve, inspect |
| IoGenerate | Analysis / IO | style, preview, write |
| SourceAnalysis | Analysis / Source | run, cancel, filter, sort, detail |
| Submit | Algorithm submit confirmation overlay | preview, confirm, track, sign in |
| Submissions, Submission | Algorithm / Submissions / detail | list, status, refresh |
| HeuristicHub | Heuristic / Overview | toolset select, prepare, experiment select |
| ToolsetPrepare | Toolset form | problem, score direction/kind, protocol, prepare |
| HeuristicSeeds, SeedDefine | Heuristic / Seeds / form | list, select multiple, kind/range/values/file, define |
| Experiments, ExperimentDefine | Heuristic sidebar/picker / new experiment form | seed sets, id, candidates, build mode, define |
| Experiment | Heuristic / Evaluation / Compare | eval, holdout, cancel, compare, promote, refresh |
| HeuristicSubmit | Heuristic submit confirmation overlay | candidate/language, preview, confirm, track |
| HeuristicSubmissions | Heuristic / Submissions / detail | linked record, status |
| Status, AuthImport | Status / browser sign-in | refresh, login, retry interrupted action |

## 5. キーと状態遷移

Global: Ctrl+P palette、Ctrl+B sidebar/picker、Tab/Shift+Tab focus next/prev、Esc modal close→detail back→Home（送信中は画面のみ閉じ、取消と混同しない）、Ctrl+C quit（端末復元）、q quit（editing外のみ）、? Help。上下矢印/jk 選択・scroll、Enter open/activate、PgUp/PgDn page、Home/End first/last。テキスト入力中は文字キー/jk/q/数字を入力へ渡し、modal confirm 以外の context action を発火しない。palette は Ctrl+P、Ctrl+B は入力中無効。1–4 Algorithm tabs、1–5 Heuristic tabs、[ / ] Analysis subtabs。e edit source（任意の詳細操作）、t test、r context refresh/rerun（ラベルを明示）、c copy chooser、g fetch samples（詳細操作）、u submit preview、s source analyze（明示再実行）、x cancel（cancelable job only）、f filter、o sort。AHC e eval、E holdout、p promote、c compare、u submit は既存の意味を維持。既存キーで新体系と衝突する操作は palette に必ず残し migration 表を docs/cli.md に記載する。

Route は Home / Discover / Algorithm(session,problem,tab,analysis_tab) / Heuristic(session,toolset,experiment,tab,candidate) / Status。Focus は Sidebar / Tabs / Content / Detail / Overlay。overlay は None / Palette / Picker / Form / Confirm / Auth / Help / Detail。ロード状態は Empty / Loading / Ready / Refreshing(last_value) / Failed(last_value?,reason)。Job state は Idle / Submitting / Running / Cancelling / Terminal / Failed、実際の daemon status へ対応、UIで独自の成功を作らない。対象変化ごとに generation を増やし async response は request target+generation に照合、古い response は cache に反映しても現画面を書き換えない。

Home→Discover→Join settings→Confirm→Joining→Workspace。cancel で draft discard を確認（入力がある場合）、失敗時 draft 保持。既存 session の resume では再join不要。Problem 変更→関連 tab の表示 context だけ更新、選択対象の job 以外を暗黙cancel しない。job開始の多重キーは in-flight action id で重複抑止。cancel は既存サーバー契約の有効 phase だけ、非対応 phase は理由を表示。Sign in は onboarding.md §7 の公式ブラウザ認証。AuthImport は高度な互換操作のみ。成功時に安全な失敗済み join 等だけ retry 契約を適用し、送信は新 preview と明示確認を必須とする。切断中は stale + reconnect、復旧で同じ対象再取得、再接続を busy loop しない。

## 6. 確定と変更管理

この文書の layout / role / action / state は実装規範。画面例の文字列は意味・順序が規範、fixture 値は例示。色や幅の変更が必要なら実寸比較と根拠を同一設計 PR に保存し、受入契約も更新する。production 実装で勝手に別レイアウトを採用しない。

## 7. 問題中心の操作との統合

[problem-first.md](problem-first.md) に従い Home の一次操作に Get problem（問題URL/公式screen name入力）を追加する。既知の問題cwdからの bare ac は当該workspace/Statementへ直接遷移。単独問題ではsidebarを不要とし、同じ Statement/Tests/Analysis/Submissions とヘルプを提供する。test actionはケース準備を含み、手動sample取得/生成を前提にしない。Submitは一操作で確認画面から追跡まで。詳細なケース取得・生成はpaletteに残す。既存wireframeのHome一次操作とキーをT01でこの契約に合わせて更新する。

自動解析・生成の状態は Tests/Analysis に表示する。保存を起点とし、renderやtab選択を処理発火条件にしない。認証画面は公式ブラウザへの案内、待機状態、Cancel、結果を表示する。通常の認証にcookie入力欄を表示しない。

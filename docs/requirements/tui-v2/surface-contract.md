# TUI v2 — Surface 詳細契約

> 改訂注記（#496、2026-12-12）：Statement / Tests / Analysis / Submissions を別surfaceとして排他切替する前提は [local-first.md](../local-first.md) §10 の縦方向観測面（対象・解析→テスト→提出）に置き換えた。各surfaceの内容順序・初期focus・状態語彙は、観測面の節の内容として維持する。Submit preview の毎回確認前提は local-first.md §7 の条件付き提出に置き換えた。

[画面契約](screen-contract.md) の共通 layout / theme / action を使用する。本書の「順序」は上から下（同一行に収まる補助値は右端）、列順は左から右。各画面の primary action は accent、残りは通常文字。情報は既存 daemon response に存在する場合だけ表示。fixture 例は規範値ではない。route/overlay 追加で内部 ID 入力を要求しない。

## 1. 全 surface の内容と初期操作

| Surface | 主領域の順序・列 | 初期 focus / action |
|---|---|---|
| Home | ac → Find contest → Open URL/ID → Recent contests（競技名、mode、participation、進捗/状態、短いworkspace名）→ Status & sign-in | セッションなし: Find contest / c。あり: 最新 session 行 / Enter resume。recent は現在の保存済み最終活動時刻降順、時刻がなければ既存 daemon 順を明記。 |
| All sessions picker | Search → recent順 session行 → 選択概要（競技、mode、phase、workspace） | Search / Enter resume。UUID は detail にのみ。 |
| Discover | 検索欄 → 一覧（競技名、slug、開催状態、開始/時間、rated range）→ 選択概要（開催/部門/参加可否） | Search / Enter detail; detail の primary Join。最新の公式データと cache/stale を区別。URL/ID は同じ解決経路。 |
| Join wizard | 競技タイトル → Participation radio（Practice / Virtual / Official）→ Division（提供時のみ）→ Workspace mode（Create / Adopt / Path）→ Path/preview → Rules/auth notice → Review | Participation / Tab 順。default Practice、division は現行 auto、workspace は既存推奨値のみ。Official は明示選択・確認、資格情報要求を表示。Enter next、最終 Confirm join。 |
| Algorithm / Statement | 問題タイトル＋points、time、memory → sections（問題文の順序）→ samples（番号、input、output）→ browser note（数式/画像等の未対応時） | 初回は Problems の選択、Enter で Statement content。scroll 先頭。t test / c copy / u submit（edit・samplesは詳細操作）。原文の制約や例を落とさない。 |
| Copy picker | Link / Statement / Sample pairs（選択項目の短い preview） | Link / Enter copy、結果を status 行で通知。clipboard 不可時はエラーと代替表示。 |
| Algorithm / Tests | build status → pass/fail summary → case rows（status、名前、time、memory）→ detail（input、expected、actual、stderr、reason） | failure があれば最初の failure、なければ最初の case。結果なしは Run tests。r rerun。実行中は前結果と実行中表示。 |
| Algorithm / Analysis / Source | main scope の summary → run status / progress → bounds rows（resource kind、scope、bound、guarantee）→ detail（式、domain、assumptions、provenance、coverage、termination、evidence） | 結果なしは自動解析の待機/進捗/不能理由、結果あり最初の main scope bound。f filter / o sort / s rerun / x cancel（有効時）。非対応取消 phase を明示。 |
| Algorithm / Analysis / Spec | spec状態/取得元 → symbols/IO protocol → constraints → unparsed/ambiguity → evidence | 未作成は自動抽出の進捗/不能理由、作成済み content先頭。b build / r reload。 |
| Algorithm / Analysis / Max | cost expression input → Solve → bound result（単位、領域、upper/lower、保証、gap、witness区別）→ evidence | 式欄 / Enter solve。e edit / r resolve。元式・領域を保存。 |
| Algorithm / Analysis / IO | style picker → generated source preview → target path / existing file → Write action | Style / Enter preview。w write は対象・差分・上書き条件確認後。生成成功をファイル書込成功と同一にしない。 |
| Algorithm / Submissions | rows（時刻、問題、言語、公式判定、time、memory）→ selected detail（submission id、url、source hash、状態） | 最新行 / Enter detail。r refresh。pending は終端まで追跡、履歴未取得は—。 |
| Submit preview (共通) | 対象競技/問題（AHCはexperiment/candidate）→ 言語 → 送信ソース/manifest → SHA-256 → Rules/auth notice → Review summary → Cancel / Confirm submit | Cancel を初期選択。Enter は選択操作、Confirm は明示選択後のみ。変更された source/target は新 preview 必須。送信後は receipt/status、unknown は履歴照合。 |
| Heuristic / Overview | 競技、toolset状態 → selected toolset（problem、protocol、direction、score kind）→ experiment一覧 → active eval概要 | toolset または Prepare toolset。toolset ready 後 Seeds / New experiment。 |
| Toolset form | problem → protocol → score direction → score kind → source/tool provenance → Prepare | problem field。既存の validation、公式ツール取得/build errorを表示、retryはdraft保持。 |
| Heuristic / Seeds | toolset → seed set rows（name、train/eval、count、spec）→ selected summary → Define seed set / New experiment | first row、Space multi-select。種別混同禁止、選択数を表示。 |
| Seed form | kind(train/eval) → source kind(range/values/file) → spec input → validation → Define | kind。型・範囲・fileエラーを該当欄に表示。 |
| Experiment form | toolset、seed set summary → experiment id → candidates(id=path) → build mode → validation → Define | id。候補重複、未選択 seed、無効 path は既存契約で拒否。 |
| Heuristic / Evaluation | experiment / candidate / seed set / mode → state + completed/total → candidate rows（score、failed、elapsed、progress）→ selected details | candidate first。e eval / E holdout / x cancel（有効時）。 |
| Heuristic / Compare | seed set / direction / baseline → table（candidate、aggregate score、delta、failed/missing）→ selected same-seed detail → Promote / Submit | selected candidate または baseline。Promote確認には current/new candidate。比較不能は理由を表示、差分率の分母0は—。 |
| Heuristic / Submissions | experiment/candidate link → submissions rows（時刻、candidate、official result、score）→ detail | 最新行。公式結果と local eval score を分離。 |
| Status | 接続/daemon version → account auth → session count → environment/credential store → diagnosis / full detail | 異常があれば対応action、なければ Sign in/Refresh。ログ/ID は展開。 |
| Sign in | 公式ブラウザでログインする案内 → waiting/成功/失敗理由 → Cancel / Retry | Sign in。cookie貼付・masked入力なし(ADR-0019)。成功はdaemonの公式アカウント検証で判定。 |
| Help | current actions（key/title/availability reason）→ global keys → legacy aliases → theme switch | Search / Escape return。 |
| Palette | query → matching actions → key / selected hint | query。screen-contract の ranking。 |
| Error/detail overlay | 簡潔な原因 → 影響対象 → Retry / Back / Details（存在時）→ scrollable full details | Retry が安全な場合 Retry、それ以外 Back。送信不明は retry send ではなく status/履歴照合。 |

## 2. 領域の配分

- Workspace main の content 高さ C。単一本文は C 全体。Tests / Source / Evaluation / Compare / Submissions の list+detail は C≥12 で上側 min(max(4, floor(C/3)), 8) 行の list、1行 gap、残り detail。C<12 は listを表示し Enter で detail overlay（Escで戻り選択維持）。Tests は build error を detail 優先にする。
- Wide Discover: body 内で左 min(44, floor((W-4)/2)) 列、gap2、右残幅。一覧の名称優先、開始時刻/rated は detail で常時取得可能。
- Modal は header1、body可変、footer1、内側左右1。長フォームは項目label 1行、value1行、validationは該当項目直下。画面内に収まらない場合 focus した欄まで scroll。
- Problem sidebar の表示列は marker1、gap1、task3、gap1、name残幅、gap1、official status4〜7。progress は下端2行予約（件数と簡潔なバーは総数確定時のみ）。AHC sidebar は toolsets と experiments を section で分け、selected experiment を常に見える位置へ。
- 表の幅不足時の省略順: 補助 path/日時の詳細→補助 time/memory→nameの切詰め。対象IDのユーザー向け短名と状態、失敗理由への入口は維持。完全値は detail に残す。

## 3. 空・失敗・更新の共通表示

Empty は見出し、データがない理由、最短の次操作（例: No test results / Run tests）。Loading は skeleton を実値のように表示せず「Loading …」と操作可能な戻る。Refreshing は直前の成功データを保持して「Refreshing」。Failed は前値を stale として残し、短い原因と復旧 action。Running は実際の completed/total が取得できる場合だけ割合、不明なら状態文字。Cancelled / timed out / failed / finished は異なる終端。古い成功結果を今回の成功とみなさない。全メッセージは対象 context 付き、画面遷移時に他問題へ漏れない。

## 4. モック・実装の境界

この表、画面契約の wireframe、寸法式、theme token は実装の拘束条件。実端末における glyph/focus/scroll の観察は T01 で具体的なセルモックと capture に固定し、必要な差分は設計 PR で改訂する。T01 は設計検証であって production の仮画面開発ではない。

## 5. 単独問題のsurface

Homeには Get problem と Find contest を並べ、問題URL入力では単独問題、contest URL入力では競技準備へ分岐する。単独問題の作業画面はAlgorithm/Heuristicの該当surfaceをそのまま利用し、複数問題の選択欄を作らない。Testsの主操作は Run tests、詳細操作は Full tests / Stress tests。ケース取得・生成は [問題中心契約](problem-first.md) の自動準備へ統合。ケース状態や失敗理由を画面で表示する。Submitは同じ契約の一操作確認・追跡を用いる。

Tests/Analysisには問題中心契約§9の自動job状態と現ソースへの鮮度を表示。sourceの変更・保存はac外のeditorから行っても同じ。通常のfooterからedit・手動生成を外す。

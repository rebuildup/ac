# 拡張機能モジュール現行適合性監査（release-3-2-0 / Issue #858）

#37 の Tampermonkey 移植 inventory を「移植完了表」ではなく、現行
AtCoder と atc の競技ワークフローに対する実測・採否表として記録する。
本書は #857（共通 UI/状態/設定面）・#859（採択 module の UX 改修）・
#860（project/task スコープ状態）の実装契約の正本であり、設計正本
[v2-design.md](v2-design.md) の release-3.2.0 節から参照される。

## 計測方法と証跡の区分

- 実サイト: 2026-12-25、Chrome 159 (headless, `--remote-debugging-port`
  + `Extensions.loadUnpacked`)、release-3-2-0 系の未変更拡張を
  load unpacked で計測。ブラウザはログアウト状態。
- 実測プローブ: `scripts/extension/pages.mjs`（ページ単位の
  module DOM 観測）、`scripts/extension/modules.mjs`（fixture +
  実クリック検証）、`scripts/extension/analysis.mjs`（MAIN world
  module 検証）。生ログは `.tmp/`（非コミット）に保存。
- 区分: **live** = 実サイトで観測、**fixture** = 合成 DOM/スタブで
  検証、**NOT_RUN** = ログイン必須等で実サイト未検証。
- ログイン壁の事実（2026-12-25 実測）: `/contests/<id>/submissions`、
  `/standings`、`/standings/virtual` は**過去コンテスト
  （abc350）でも `/login` へリダイレクト**される。順位表・提出一覧を
  要する機能の live 検証は実アカウント受入（#597）まで NOT_RUN。
- 開催中コンテストの実ページ・実提出・危険な試行は行っていない。
  本監査のコンテストはすべて終了済み（post-contest）であり、
  pre/during contest の差異はページ構造の静的確認と fixture で
  区別する。

## ページ別観測サマリ（2026-12-25, Chrome 159 headless, 未ログイン）

| URL | 観測 |
|---|---|
| `/contests?lang=en` `/lang=ja` | `#atc-status-pill` =「atc: 待機」が表示。nav タブなし。ac-predictor の sidemenu/estimator・result-notifier コンテナが**出現**（スコープ過剰の証拠） |
| `/contests/abc489`（top/tasks/task/results、EN） | nav タブ 2 系統（公式 + 全ての問題）、dropdown caret + 7 項目、難易度円 7、predictor/estimator/notifier 出現 |
| `/contests/abc489/submissions` `/standings` `/standings/virtual` | `/login` へリダイレクト（loginWall）。pill・predictor・notifier はログイン画面にも出現 |
| `/contests/abc489/results` | 上記と同じ module 群が出現（results は公開） |
| `/contests/abc489/editorial?lang=en` | 公開 EN 解説は G のみ 1 件 → 展開 1。`?lang=ja` は 9 件すべて展開（後述） |
| `/contests/abc489/editorial/30052` | 個別解説ページでは展開なし（正しい） |
| `/contests/ahc075`（top/tasks） | AHC 単一問題形式でも dropdown 1 項目・難易度円 1・全ての問題タブが動作。top ページに userColorized=4（公式の rating 色マークアップ由来、module ではない） |
| `/contests/arc234/tasks`, `/contests/agc080/tasks` | ARC/AGC でも同様に dropdown・難易度円（arc234: 円13/色class7、agc080: 円13/class9 — 円は解説・問題ページ内リンクにも注入される） |
| `/users/tourist`, `?graph=rating` | perf-graph MAIN module が onoff/download ボタン + module canvas 2 面を公式 canvas 2 面と併存。estimator は `/users/<name>` で有効・他ページでは通知+入力無効 |
| `/users/tourist/history` | performance-colorizer が perfCells=148 を live で着色 |
| `/contests/abc350`（過去問） standings/virtual/submissions | すべて `/login`（NOT_RUN）。results・tasks・editorial は公開 |
| `/contests/abc350/editorial?lang=ja` | 54 リンク中・表示中の解説が遅延展開（観測時点で 3 件展開、IntersectionObserver + 200ms pacing で残りは scroll に追従） |

fixture 検証（`scripts/extension/modules.mjs` / `scripts/extension/analysis.mjs`、
最終 rerun は全 PASS・NOT_RUN 3 件を記録）: all-open の URL 集合
一致・失敗ラベル・再試行・20 件 cap・部分失敗ラベル・OFF→ON race、
language-buttons の描画/除去、user-colorizer の crown/class/dot・
teardown、result-notifier の単一 verdict toast・重複なし・dismiss、
standings-analysis の `__vue__` fixture 表、perf-graph の OFF 復元・
race・live data 描画、estimator の engine 一致と scope ガード。

## モジュール別採否表

判定: **retain** = 現行契約で維持、**redesign** = 機能は残すが
スコープ/配置/表示を #859 で改修、**merge** = 他 module と統合、
**remove** = 撤去。既定は catalog の `defaultEnabled`。

| module (出典) | 実測（live/fixture） | 判定 | 既定 | #859 での扱い・必要テスト |
|---|---|---|---|---|
| dropdown-tasks (GF 529085) | live: abc489/arc234/agc080/ahc075/abc350 の contest・tasks ページで caret+項目数が公式問題数と一致。fixture: menu 項目・全ての問題タブ共存 | retain→merge | ON | all-open と「問題ナビゲーション」1 UI に統合。native nav 温存。項目数=公式タスク数の契約テスト |
| all-open (GF 387471) | fixture: 公式 tasks 文書との URL 集合一致、失敗→再試行、25 件→20 cap、worker 部分失敗で N/M 表示、OFF→ON race で stale fetch が tab/DOM を汚さない。live: タブ出現のみ（実クリックの tab 量産は fixture で検証済み） | retain→merge | ON | 同上。明示クリックのみ複数タブ、上限/部分失敗をラベルに残す契約を維持 |
| language-buttons (GF 421663) | live NOT_RUN（submit は login 壁）。fixture: ボタン描画・除去・設定 OFF | retain | ON | 公式フォームの選択/送信を変更しない範囲で簡潔化。atc 言語設定との安全な対応付けは候補。submit 実機は #597 |
| user-colorizer (GF 397710) | live NOT_RUN（submissions login 壁）。fixture: crown/class/dot・teardown 完全 | retain | ON | 公式が既に rating 色を出す範囲と重複しない価値（順位 dot 等）に限定。色のみで情報を伝えない |
| performance-colorizer (GF 371693) | live: `/users/tourist/history` で perfCells=148 着色を確認 | retain | ON | 公式 perf 表示を壊さない・OFF 復元の契約維持 |
| difficulty-display (GF 397185) | live: tasks ページで難易度円+色 class（abc489:7、arc234:13、agc080:13、ahc075:1）。外部依存 kenkoooo.com(AtCoder Problems) | retain | ON | 非公式推定であること・取得時刻/欠損を区別する表示へ。外部 API 失敗時に公式表示を阻害しない契約テスト |
| all-editorials (GF 416554) | live: abc489 JA 9/9・EN 1/1（公開 EN 解説が G のみのため一致）、abc350 JA は lazy 展開を確認。個別解説ページでは不作動（正しい） | retain | ON | 再監査で viewport 自動取得は明示操作契約違反と確定 → per-link「解説を表示」明示クリック時のみ fetch/展開に変更（失敗時は再試行可能な操作へ復帰）。競技中の spoiler 自動取得は行わない。KaTeX 同梱のまま |
| ac-predictor full/minimal (GF 369954/386999) | live: estimator が `/users/tourist` で engine と UI 一致・ratingAnchor 有効、tasks ページでは通知+入力無効の scope ガード動作。**sidemenu/estimator は contests index・login 画面を含む全 atcoder.jp ページに出現**（過剰）。standings cells は login 壁で NOT_RUN | redesign | ON (mode: full) | mode 排他は維持。注入スコープを contest standings/user/task 等の関連ページへ限定し、無関係ページ（contests index・login・設定等）では一切注入しない。外部 API（data.ac-predictor.com）は現行 allowlist のまま |
| result-notifier (GF 371225) | live NOT_RUN（自分の提出確定には login+実提出が必要）。fixture: 単一 verdict toast・wj silent・重複なし・dismiss | redesign | ON | コンテナを全ページに置かず contest/提出関連ページへスコープ。#860 の公式判定 identity と重複通知を防ぐ共通 event identity を待つ |
| standings-analysis (GF 398439) | live NOT_RUN（standings は過去問でも login 壁、2026-12-25 新事実）。fixture: `__vue__` standings で acsa 表・solve rate 描画 | retain | ON | standings が見える環境でのみ動作、不可時は何も注入しない。公式順位表を壊さない OFF/失敗契約 |
| perf-graph (GF 586685) | live: `/users/tourist?graph=rating` で module canvas+onoff/download ボタン、perfStage 描画、predictorElems=2。OFF で module canvas/stage/button 全消去・公式 canvas 生存。race で delayed load ガード | retain | ON | 公式グラフへの重ね描りは現行で成立。色のみ依存の回避・OFF 復元を維持 |
| Easy Test v2 (GF 433152) | upstream 既定 OFF。#828 で対象外決定済み | remove（非搭載のまま） | — | 移植しない。理由: 既定無効・サンプル実行は `atc test` が代替 |
| cargo-compete testcase bridge (local v0.1.0 / ac-test v0.2.1) | #828 で cargo-compete 連携・YAML・localhost bridge は対象外と owner 決定。samples は `atc join/get` で充足を実測済み | remove（非搭載のまま） | — | 移植しない。旧 script の利用者側無効化は移行手順で案内 |

補足（#37 module ではないが #857 の対象）: `#atc-status-pill` は
bridge の視覚的ステータスだが、現行は**全 atcoder.jp ページに
「atc: 待機」を常駐表示**する（contests index・login 画面でも観測）。
これは module 採否とは別に #857 で撤去/再設計する。

## 横断所見

- **スコープ過剰**: `ac-predictor`（sidemenu+estimator）と
  `result-notifier`（コンテナ）は catalog の `urlPrefixes` 未設定で
  全ページに注入される。#859 で関連ページ限定へ改修する。
- **login 壁の拡大**: standings/virtual/submissions は過去コンテスト
  でも認証必須。順位表分析・predictor standings cells・提出色分け・
  言語ボタン・結果通知の live 検証は #597 の実アカウント受入まで
  NOT_RUN とし、fixture 合格を live 合格と混同しない。
- **外部依存**: difficulty-display → kenkoooo.com、ac-predictor →
  data.ac-predictor.com。いずれも公開 GET のみ・allowlist 済み。
  取得失敗/古さ/不明と公式情報の区別を #859 の表示契約に含める。
- **baseline（v3.1.1）UX 評価**: 問題ナビ（dropdown+all-open）は
  公式 nav を壊さず有用。難易度円・perf 色分け・editorial 展開・
  perf-graph は live で価値を確認。一方、全ページ常駐 pill・
  predictor/estimator の無関係ページ表示・module 数分の options
  設定面は競技中の集中を削ぐため #857/#859 で整理する。
- **競技規則**: 実開催中の試行・実提出・未公開解説/解答の取得は
  行っていない。editorials は公開後のみ・リンク毎の明示操作時のみ展開（viewport/scroll では取得しない）。

## 後続 ticket への引き継ぎ

- #857: pill 撤去と共通状態/設定面。module 採否は本書に従う。
- #859: 上表の「#859 での扱い」列が実装契約。merge 対象は
  dropdown-tasks + all-open の問題ナビゲーション統合。
- #860: result-notifier・predictor の状態表示は `.atc/activities/`・
  `.atc/results/` projection と共通 event identity で結合。ブラウザ
  独自 SSOT を作らない。
- #597: login 壁 NOT_RUN 項目（submissions 色分け・standings 系・
  言語ボタン・結果通知の実通知）は実アカウント受入で検証。

## 3.2.0 での解消状況（最終監査対応）

上表の実測値・NOT_RUN 区分は計測時点の記録としてそのまま保持する。
以下は本監査の指摘が出荷コードでどう解消されたかの対応表であり、
未実測項目を PASS とは記録しない。

- **pill 撤去（補足・#857）**: `#atc-status-pill` は削除済み。
  常時面は toolbar badge（cookie 状態 + auth 操作の
  counterpart タブ限定）と action popup。ページ常設の atc 状態は
  `run-status` module の `<details>` chip のみで、live project が
  ある間・対象 contest/task の範囲でのみ描画する。
- **スコープ過剰（横断所見・#859）**: 全 module の catalog
  `urlPrefixes` を関連パスへ限定済み（contract test で空 prefix
  を禁止）。contests index・login 画面では module DOM を注入
  しないことを実ページで確認。
- **問題ナビ統合（#859）**: dropdown-tasks + all-open は
  `problem-nav` 1 module に統合（`mode: list|list-open`、
  legacy settings は `normalize` で一度だけ移行）。明示クリック
  のみ複数タブ・20 件 cap・部分失敗ラベル・OFF→ON stale guard
  の契約は contract/race test で維持。
- **editorials 明示操作（#859）**: viewport 自動取得を撤去し、
  per-link「解説を表示」明示クリック時のみ fetch/展開。
  `scripts/extension/modules.mjs` の live probe も明示クリック
  駆動に更新済み。
- **状態 projection scope（#860）**: `/state` は read-only
  `state_token`（`/auth/*` には不届）と service token を分離。
  `atc-state-query` は sender の origin/contest/task に scope
  した entries のみを返し、popup は全 project の明示選択面。
  `generated_at_ms` の鮮度下限・schema 検査・ambiguous 抑止を
  contract test で固定。実ブラウザ遷移は
  [evidence/3-2-0/state-trace.mjs](evidence/3-2-0/state-trace.mjs)
  の 16 項 machine-judged check（正負両方、失敗時 nonzero）で
  実測。
- **通知 identity（#859/#860）**: result-notifier の確定通知は
  `(contest, submission_id, verdict)` を page `localStorage`
  ledger で claim し、複数タブの二重 toast を防止
  （`navigator.locks` 直列化）。

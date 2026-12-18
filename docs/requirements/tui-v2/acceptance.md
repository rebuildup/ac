# TUI v2 — 受入契約

> 改訂注記（#496、2026-12-12）：機能別タブ切替を前提とするシナリオ（V01のStatement追加手順等）と、毎回確認を前提とするV04は、[local-first.md](../local-first.md) §10/§13 の縦方向観測面と条件付き提出の受入（L01〜L12）に読み替える。本書の他のシナリオは維持する。

[Spec](spec.md) の TV2-01〜12 と [画面契約](screen-contract.md) に対し、既存 AC-18/19 と quality-acceptance §2 を維持した上で以下を追加する。論理検証、性能、視覚評価を独立させる。全項目の proof を同じ freeze SHA に紐付ける。

## 1. 実操作シナリオ

| ID | 操作と成功条件 |
|---|---|
| V01 | 新規隔離state/匿名、Home → Discover → 公開練習コンテスト → workspace create → 問題選択 → Statement → 任意の既存editorで解答保存 → Tests → failure detail → 修正済みソースで rerun → session resume。CLI 事前準備・内部 ID 入力なし。 |
| V02 | 既存 workspace adopt、URLから開始、既存 session resume。問題選択/タブ切替/resize 後も同一 context。 |
| V03 | Spec build/reload → Source run/status/report → bound filter/sort/detail → Max solve → IO preview/write confirmation。保証・仮定・Unknown・未実装・stale の意味が CLI/JSON と一致。 |
| V04 | Algorithm 提出。bytes固定と対象/言語/hash照合を維持し、方針条件を満たす場合は再確認なし、満たさない場合は例外確認だけを行う（local-first.md §7）。fixture send/status → history。実サイトへの不要な POST はしない。認証切れ・曖昧な送信結果・キャンセルで二重提出なし。 |
| V05 | AHC Home → join/resume → toolset → seed set → experiment → eval/holdout → compare → promote → preview/fixture submit → official result link。Algorithm 経由の強制なし。 |
| V06 | Palette で全 action へ到達。text field 中の q/j/k/数字は入力になり、Esc で modal close と focus restoration。disabled submit/cancel の誤発火なし。 |
| V07 | daemon停止/切断・認証期限切れ・ネットワークエラー・解析取消・外部editor失敗・空データ・長時間job。対象保持、再試行、診断、端末復元。 |
| V08 | 長い日本語問題名・複合文字・全角・長い入力出力・大量 bounds・長い path。60×20/80×24/100×30/120×36 で全操作へ到達し、欠損/切断/scrollの破綻なし。 |

操作ステップ数の比較（開始状態を揃える、文字入力は1操作列として記録）: v0.4.0 と v2 を V01〜V05 で実測。問題内でタブ往復する操作に Home/問題一覧への戻りを要求しない。主要操作 test/submit は選択済み問題から各1 action（条件を満たさない場合のみ例外確認が別）。ディレクトリ移動・ac edit・手動ケース生成・手動解析・cookieコピーは0回。palette は1 shortcutで開き、選択・入力・確定で実行可。新規機能のために旧機能を削らない。

## 2. 視覚証拠

- 実際の terminal renderer を同一フォント/色設定で撮影。fixture は同じ事実・同じ対象を旧版と新版に入力する。画像に秘密や識別不要な絶対パスを含めない。
- 120×36 dark/light と 80×24 dark を各 route について保存: Home(empty/recent)、Discover/Join、Statement、Tests(pass/fail)、Analysis(Source/Spec/Max/IO、Unknown含む)、Submissions/confirm、AHC Overview/Seeds/Evaluation/Compare/Submissions、palette、Status/Auth、error/reconnect。60×20 と100×30 は主要フローの resize/scroll stress。terminal-default/ANSI fallback の見え方も記録。
- 各画像の評価軸: 主情報が最初に見える、対象と状態の識別、選択/focusの識別、同一コンポーネントの整合、余白/罫線の抑制、文字切れ/桁揃え、操作発見性、状態色+ラベル、情報密度。各軸 PASS/FAIL と画像領域を指摘する。画像を見ずに renderer test の成功で視覚PASSにしない。
- Blocking visual defect: 重要情報の欠落/重なり、切断/誤選択、操作不能、空白だけの仮画面、全領域の枠囲い、規定外のテーマ/階層、失敗が成功に見える、実データではなく mock のみ。1件でも残れば visual gate 不合格。独立 review を行い、修正した surface の実画像を再確認する。
- README に代表的な Home/Algorithm Tests/Analysis/AHC Compare の実画面を掲載。設計用画像と製品画像を区別。画像の再現条件、fixture、version、commit、terminal寸法、theme、対応シナリオを manifest に記録する。

### 独立レビュー指摘の受入項目(VR01〜VR08)

2026-12-08 の独立レビュー(#457)が #453/#454 の実PTYダンプに対して FAIL と判定した項目を、修正後の受入条件として固定する。各項目は対応する実レンダラ画像で再確認するまで未達とし、最終候補の freeze SHA に紐付ける。

| ID | 指摘(証拠) | 受入条件 |
|---|---|---|
| VR01 | Home header の `ac / ac / Home` 重複、`none yet`、Commands 重複、Help/Get problem の不在 | header の重複を除去し、Home の主操作に Get problem / Find contest、匿名練習可と F1 Help を明示する。Recent は競技名・進捗を示し、phase 等の内部語を主表示しない。Home で無意味な sidebar 操作を出さない。 |
| VR02 | Discover で sidebar 相当の領域が空白、検索欄が `/` のみ、右端案内 `Official: sig…` が切断 | sidebar なしの Discover 専用二領域で body 全体を使う。入力欄と検索対象を明示し、重要な参加条件は省略せず折返し、detail に完全表示する。 |
| VR03 | Join confirm が短文に対し過大な dialog、背景文字と border/focus が連続、成功後も Discover に残留 | dialog 高さを内容に応じて決める。背景処理と border/focus を画像で確認する。practice の既定選択と workspace 自動準備を活用し、不要な Title/Review の進行を削る。成功後は直接 workspace/最初の問題へ遷移する。 |
| VR04 | Statement header に session ID・problem/contest/dir/limits/url/score が反復、日本語の字間 | breadcrumb は競技短名/問題/画面のみ。制限・points は1行。公式 browser を本文の完全閲覧経路とし、TUI は問題の概要・制約・sample/操作を優先する。日本語の字間・全角は実画像で確認する。 |
| VR05 | Tests の列連結(`samples/sample-1samplePASS117ms`)、summary の長文重複、case detail が stdout のみ、footer が画面と不整合 | case name/kind/verdict/time/memory を意味のある gap/列幅で分離する。比較結果を先頭に1回だけ示す。選択 case で input/expected/actual/stderr/failure reason を表示する。Run/Rerun/Submit/Help を context action として提示する。WA/RE/TLE/compile error の実画面を必須とする。 |
| VR06 | Analysis が pipeline 説明と `press s`/`b Build spec` を主情報にし、結果・資源量別結論がない | 自動 job の current/stale/running/blocked と main scope の資源量別結論を先頭に示す。保証と unknown の区別、詳細証拠への到達を可能にする。実 Charon 成功結果・条件付き・Unknown・旧 hash・解析中/失敗の capture を必須とする。手動起動は詳細操作へ下げる。 |
| VR07 | Submit preview で auth required が切断され次操作なし、preview/confirm/receipt が未撮影 | 認証失敗で次操作とキーを表示し、対象を保持する。fixture で固定 target/言語/hash/明示確認/結果追跡を実画面化する。実認証は U07 として分離する。 |
| VR08 | footer の `Ctrl+p Commands`/`Ctrl+P Commands` 重複と状況に無関係な操作 | action registry 由来の主要 3〜5 操作 + F1 Help/Ctrl+P を重複なく表示する。palette/Help の実画面と全 context の操作発見性を検証する。 |

## 3. 性能・健全性

quality-acceptance §2 と #409 の基準環境・計測定義をそのまま適用（閾値の緩和なし）。macOS と基準適合 WSL2 の release binary で populated/operable frame P95≤100ms、キーから表示反映P95≤16.7ms、CLI/IPC/解析非干渉、RSS・idle CPU・test overhead・解析時間の既存契約を確認。first byte と first paint は別記。実データマーカーが欠損する計測、失敗、timeout を合格にしない。TUI 初回と操作遅延は各環境30回以上の固定操作で P50/P95/max と全標本を保存。観測値は保証範囲を明記する。AC-19 の固定40問と同一意味の bound/report を維持し、解析改善が別workstreamで入る場合は変更前後を別に帰属させる。

## 4. 検証実行と完了

通常 ticket は affected model/action/render 契約テスト、変更した画面の代表実画像、必要な局所性能検証。T07 でのみ全 route の実 TTY と全性能契約、AC-18/19 の必要な候補検証を集約。上位要求の未実装機能を fixture で捏造しない。画像・操作trace・実測値・CI結果を docs/verification/tui-v2/ に索引化し、既存契約と本契約の未達を分離。設計書の存在は製品完成を意味しない。全ゲート成立と最終候補の視覚レビュー後に Release PR を承認境界へ渡す。

## 5. 利用開始ゲート

[onboarding.md](onboarding.md) の U01〜U07 を追加する。配布物からのインストール、新規shellでの起動、helpの独立動作、手順を事前に与えない初回操作評価、Windows native/WSLの実用経路を検証する。#464/#465 の未達を視覚PASSやWindowsコンパイル成功で代替しない。

## 6. 競技操作の短縮ゲート

[problem-first.md](problem-first.md) P01〜P11 を必須とする。T07は#466の単独問題、対象解決、ケース自動準備、一操作提出、互換性の証拠を参照する。手順数だけでなく、実際に必要な手動準備・問題の再入力・別commandの要求がゼロであることを検証する。

認証はonboarding §7のU07を実公式サービスで確認。自動処理はP09〜P11を実行し、外部editor保存・任意cwd・自動job・非干渉を検証する。

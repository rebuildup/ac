# release-0-3-0 再候補 実用性検証記録(v2)

Issue #257(親 #236 再レビュー Proof 要件)。先行 Issue
(#251–#256)統合後の固定候補 `release-0-3-0` 先頭
`e58cb3c`(PR #263 マージ)を対象に、**release ビルド・
回避設定なし**での実 TTY 操作・実サービス匿名取得・
AHC 全経路・証跡再現・RA2 影響差分・#232 照合を記録する。
プロダクトコードの変更はなく、検証ハーネス
(`scripts/tty-evidence/`、Issue #255 で git 管理化)の
拡張のみを行った。

先行記録 `docs/verification/release-0-3-0-candidate.md`
(対象 `80e3b6d`・debug ビルド)の差分として、本書は
release プロファイル・新ハーネス・実サイト匿名モードを
カバーする。RA2 固定候補の再集計は
`docs/spikes/analysis/243-ra2-fixed-candidate-reevaluation.md`
(対象 `ff1ed9f`)を参照し、本書 §8 で差分の非影響を検証する。

## 0. 検証対象と環境

- バイナリ: `target/release/ac`(`ac 0.3.0`)、
  `cargo build --release` をワークツリー
  `.tmp/wt-257`(branch `257` = `release-0-3-0` @ `e58cb3c`)
  で実行。`RUST_MIN_STACK` その他の回避設定は**未使用**。
- 実 TTY: expect 経由の疑似端末 `stty rows 40 cols 120` で
  `ac tui` を駆動。画面は typescript から 40x120 グリッドへ
  再構成(`scripts/tty-evidence/vt100dump.rs`)。
- AtCoder 側: 原則 fixture サーバ(`fx-alg` = abc351、
  `fx-ahc` = ahc999、`fx-bad` = ゲートウェイ断、
  `AC_ATCODER_FIXTURE_DIR`)。実 atcoder.jp への通信は
  §6 の匿名公開データ取得(GET のみ)に限定し、認証・実
  POST/提出は人間境界として行っていない。
- 外部ツール: `AC_CHARON=/Users/rebui/work/ac/.tmp/charon/charon`
  (ピン止め 0.1.331)、`AC_EDITOR=vi`(実バイナリ)、
  `AC_CLIPBOARD` は記録用コマンド。
- 隔離: `XDG_STATE_HOME` / `XDG_RUNTIME_DIR` を
  `.tmp/tty-evidence-v2/state-*` に分離。
- 証跡(git-ignored): `.tmp/tty-evidence-v2/`(fixture)、
  `.tmp/tty-evidence-real/`(`TTY_REAL=1` 実サイト TUI)、
  `.tmp/real-anon/`(実サイト CLI)。`out/ts-*.txt` が
  typescript、`out/offsets-*.txt` が記録点、
  `out/screens-*/*.txt` が再構成画面、
  `out/fixture-*-requests.log` が fixture への全リクエスト
  記録。

ハーネス再現手順は `scripts/tty-evidence/README.md`。
本検証での主なハーネス追加: `editor.exp`(実エディタ起終)
`authimp.exp`(TUI 内 cookie import → join 再試行)、
`ahc-submit.exp`(AHC 提出 preview→送信→結果)、
`ahc-flow.exp` の eval/compare/promote 拡張、
`alg1.exp` の失敗解答差分ケース、`ana.exp`/`ana3.exp`
の実行中キャンセル証跡用デッドコード拡充(`run.sh`
`prep_ana` が `a/src/main.rs` に `tty_dead_*` 関数を
補完し、Charon コンパイルを観測可能な時間に引き延ばす)。

## 1. アルゴリズム競技: release 実 TTY 全経路

### 1.1 初回ラン(alg1、匿名・新規状態)

`state-alg` 空状態からホーム first-run 表示
("sessions none yet" / "sign-in anonymous")を確認後:

| 操作 | 結果(画面・記録) |
|---|---|
| `c` → contests → `abc351` → `j` 参加設定 → Enter → `y` | join 完了、`problems — s-18ecde0434812a88-15f72-0` に遷移。問題 `abc351_a`/`abc351_b` がワークスペースに生成 |
| 問題選択 → Enter | statement 画面(問題文・制約・サンプル)正常表示 |
| `e`(editor) | 別シナリオ `editor.exp` で実施(§1.3) |
| `t` test(失敗解答 `main-wrong.rs`) | `samples/sample-1 FAIL(diff L1) 211ms 1.9MiB`。case detail に `verdict FAIL` / `first difference at line 1` / `expected: 6` / `actual: 2` / `-- stdout -- 2` を表示(`screens-alg1/test-fail-b.txt`) |
| `g` samples | サンプルが `a/testcases/samples/sample-{1,2}.{in,out}` + `.meta.json` として永続化(問題 b も同様) |
| `u` submit(匿名) | preview 後の送信で `AtCoder authentication required: … session-expired; … run `ac auth import`` のメッセージを表示(`screens-alg1/submit-sent.txt`)。**fixture への POST は 0 件**(`out/fixture-alg-anon-requests.log` に POST 行なし)— #253「認証前に登録 POST を要求しない」がクライアント側ゲートとして実動作 |
| `c` copy → Enter | canonical problem URL をクリップボードへ(`clipboard-alg2.txt` 等) |

### 1.2 認証 import → join 再試行 → 提出(authimp → alg2)

`authimp.exp`(`state-auth`、匿名・別セッション):

- contest `abc351` の official join が
  `join failed: AtCoder authentication required:
  authentication required: session-expired` で失敗
  (`screens-authimp/auth-joinfail.txt`)。
- 画面の `i sign in` 案内どおり sign-in 画面へ遷移し、
  REVEL_SESSION cookie ペースト欄に fixture 値を入力
  (`auth-import-screen.txt`)。
- import 成功: `credentials stored — signed in as e2e_user`、
  `on Enter the failed join runs again`
  (`auth-import-done.txt`)。
- Enter で join が自動再試行され、`problems` 一覧に到達
  (`auth-join-retry.txt`)— 失効→import→再試行の一連が
  TUI 内で完結。

`alg2.exp`(`state-alg`、認証済み `e2e_user`):

- 再起動後ホーム: `sessions 1 in progress — resume anytime`、
  `sign-in e2e_user (authenticated)`。
- `r` → sessions → Enter で**同一セッション**
  `s-18ecde0434812a88-15f72-0` の問題一覧へ復帰
  (**再起動またぎの再開**を確認)。
- test: `samples/sample-1 PASS` / `sample-2 PASS`
  (認証状態での test 経路も生存)。
- `u` submit → preview → `y`: `outcome accepted` /
  `submission sub-1796054726014-0` / `language Rust (1.70.0)` /
  `attempts 1`(`screens-alg2/submit-sent2.txt`)。
  fixture への POST はちょうど 1 件
  (`POST /contests/abc351/submit`、
  `out/fixture-alg-auth-requests.log`)。
- `l` submissions 一覧・Enter で submission detail・`r`
  refresh まで遷移し、submit 状態機械が完動。

### 1.3 実エディタ起終(editor.exp)

`AC_EDITOR=vi`(実バイナリ)で statement → `e`:

- vi が `workspaces/abc351/a/src/main.rs` を開き
  (`ed-vi-open.txt`)、編集セッション内で
  `// tty-evidence real-editor marker` を追記して `:wq`。
- TUI がサスペンド/復帰し statement 画面が再描画
  (`ed-resumed.txt`)。復帰後の vi バッファ表示にも
  marker 行(13 行目)が残ることを typescript で確認。
- 提出物ソースが実エディタでの編集内容を反映する経路
  (src/main.rs 直接編集)を実測。

### 1.4 adopt 非破壊・匿名 join 失敗・通信断(adopt2/anon/badnet)

- `adopt2.exp`: 参加設定で `w` → `workspace adopt`、
  パス `/tmp/ac-adopt`。確認画面
  `workspace adopt … (never overwritten)`、join 後の
  問題一覧は DIR 列 `-`(生成 dir 不使用)。
  `.ac/workspace.json` 生成・既存ファイル非破壊
  (v1 §2.1 と同じ結論を release で再確認。
  v1 で観察された adopt パス初回不反映は #252 の
  修正対象であり、本ランでは再現しなかった)。
- `anon.exp`(fixture、匿名): official join が
  `join failed: AtCoder authentication required:
  session-expired` で失敗し、`i sign in` /
  `j rejoin` の分岐案内を表示
  (`screens-anon/anon-joinfail.txt`)。
  fixture は参加 POST を認証で拒否する設定のため、
  匿名では join が成立しないことを確認(#253 の
  fail-closed 動作)。
- `badnet.exp`(`fx-bad` ゲートウェイ断): contests で
  `AtCoder gateway unavailable: No such file or
  directory (os error 2) (Internal)` のメッセージを
  表示し、UI は `r` refresh / Esc / `q` に正常応答
  (`screens-badnet/bad-contests.txt`)。

## 2. AHC 全経路(ahc-join → ahc-flow → ahc-submit)

`state-ahc`(匿名)+ `fx-ahc`(ahc999)で、準備から提出
結果まで TUI のみで完結させた。

1. **join**(ahc-join.exp): ahc home → sessions →
   contest `ahc999` → 参加設定 → join。
   `s-…-0 prepared ahc999`、workspace
   `state-ahc/ac/workspaces/ahc999`。
2. **hub**: session(kind heuristic / phase prepared)、
   toolset `ahc999_a-890c214a1245 ready batch max`、
   experiments (empty)。
3. **seed define**: kind train / spec range `1 20 1` →
   `Train 20 seeds` 定義。
4. **experiment define**(ahc-flow.exp): toolset + seed
   set を選択、`i` で id=`x1`、`c` で candidates に
   `solver`・`solver2` の 2 候補を登録。
   **観察**: build 選択の既定 `Auto` は祖先の cargo
   workspace を検出して `cargo build` を選び、
   単一ファイル solver では失敗する。`b` で
   `none`/`auto`/`rustc`/`cargo` を巡回させ
   **`rustc` モード**を明示選択して解決
   (`crates/ac-heuristic/src/experiment/solver_build.rs`
   の `EXPERIMENT_BUILDS`)。明示モードは cargo
   workspace 検出をスキップするため単一ファイルを
   直接コンパイルできる。TUI 上の build 既定値が
   実用上の落とし穴になり得るため §9 に記録。
5. **eval**: `e` → 実験詳細で
   `status completed / elapsed 0.820s /
   trials 40 completed, 0 failed, 0 cancelled,
   0 running, 0 pending (40) / run finished`
   (`screens-ahc-flow/h3-evaldone.txt`)。
6. **compare**: `c` → `baseline x1 / solver /
   conditions identical /
   note: scores are local evaluation results,
   not official ranks` + 候補別統計
   (`h3-compare.txt`)。
7. **promote**: solver2 を選択して `p` →
   `promoted solver2`(`h3-promote.txt`)。
   別途 `ac experiment promote` 相当の CLI でも
   `promoted` 状態を確認。
8. **submit**(ahc-submit.exp、`state-ahc` に認証情報を
   `ac auth import` で投入した状態で実施):
   - preview: `experiment x1 / contest ahc999 /
     language rust / candidate solver2 (promoted) /
     manifest v1 / toolset ahc999_a-890c214a1245`、
     両候補の source hash と snapshot=Reference を表示
     (`hs-preview.txt`)。
   - 匿名状態(ahc-flow 側)では `y` 送信が
     `AtCoder authentication required: …` で拒否
     (`h3-submit-sent.txt`)— 人間境界どおり。
   - 認証済み(ahc-submit)では `y` →
     `submission sub-1796057291119-0` 送信。fixture への
     POST はちょうど 1 件
     (`POST /contests/ahc999/submit`)。
     直後の再送は `duplicate in-flight submission
     exists: sub-1796057291119-0` で二重送信防止を確認。
   - `l` ahc submissions 一覧:
     `sub-1796057291119-0 accepted - ahc999_a solver2 -`、
     Enter で submission detail(`state accepted`、
     `r` refresh・Esc で auto-polls)まで遷移
     (`hs-submissions.txt` / `hs-detail.txt`)。

## 3. ソース解析: 実行中観測・非干渉・キャンセル

`state-alg` の abc351_a で `ac analyze spec build a` により
spec を永続化後、問題一覧 `s` → SourceAnalysis。
`prep_ana` が対象ソースにデッド関数を補完し、
Charon コンパイル時間を延ばして running 状態を観測可能に
した(§0)。`AC_CHARON` はピン止め 0.1.331。

- **idle**: `press s to start · x cancels while running ·
  r reruns`。
- **running 観測**(ana-running / ana3-running):
  `⠸ source.analyze running (x cancels)` /
  `run analysis-…` / `status running` /
  `elapsed 0.909s`。実行中に `j`/`k` スクロールしても
  UI は応答し続ける(ana-scroll)。
- **cancel-during-run 実測**(ana3-cancel / ana3-cancel2):
  submit 直後に `x` → `cancel requested — waiting for
  the run to settle` → **`status cancelled` /
  `elapsed 2.748s` / `error: extraction cancelled` /
  `run cancelled — press r to start a new analysis`**。
  v1 で「fixture が高速で未取得」だった cancelled
  画面を release + 拡充ソースで取得した。
- **非干渉**: 解析 run 中も TUI のスクロール・
  Esc 遷移・問題一覧/statement 往復が可能
  (ana-statement / ana3-statement)。
- **CLI 対応**: `ac analyze source a --no-wait` が
  `analysis-…` run id を即時返却、
  `--status <run>` / `--cancel <run>` が同一 run を
  操作。`--cancel` は `cancel requested` を返し、
  完了済み run には `already finished (finished)` を返す。
- **#232(stack overflow)照合**: debug プロファイルで
  `ac analyze source` がデーモンを SIGABRT させる既知問題
  に対し、**release ビルドでは `RUST_MIN_STACK` なしで
  解析が完走**し bounds レポートを生成した
  (600 fns 規模で `bounds 6003/6003`、elapsed 計測値は
  §9 既知の通り経過時間)。デーモンのクラッシュレポートも
  発生していない。Issue #232 の記述(debug のみ・
  release 非影響)と一致。

### 3.1 観測された問題(要フォローアップ)

1. **大規模ソースの解析 run で `--status` が応答停止**:
   `a/src/main.rs` に約 8000 のデッド関数(約 24,000
   bounds 相当の報告)を持つ状態で、run 完了後の
   `ac analyze source --status <run>`(text/`--json`
   とも)が**無期限にハング**することを 3 回再現
   (run `…-15f72-9`、`…-e451-5`、`…-e451-6`)。
   デーモンプロセス自体は生存し `ac auth status` 等の
   他コマンドには応答するが、当該 run の status 取得と
   TUI の status ポーリング(`connection to daemon
   closed` → 自動再接続表示)が戻らない。2000 関数
   規模(約 6,000 bounds、JSON 約 5 MB)では正常応答。
   レポートサイズ依存の不具合が疑われる。実用上の
   ソース規模では稀と思われるが、release ビルドでの
   再現のためフォローアップ Issue 起票を推奨。
2. **長時間解析中の TUI 切断表示**: 上記大規模 run の
   Charon コンパイル中、TUI が `daemon unreachable:
   connection to daemon closed` → `reconnected` を
   繰り返した。デーモンは生存しており自動復旧するが、
   長時間ジョブ中のソケット応答性は要観察事項。
3. **`elapsed_ms` の意味**(既知): 終端後も単調増加する
   経過時間であり実行時間ではない(先行記録 §5-4 と同じ)。

## 4. CLI/TUI/JSON の実表示比較

同一対象を CLI(text/`--json`)と TUI で取得し対応を確認
(`.tmp/real-anon` = 実 atcoder.jp、`.tmp/tty-evidence-v2`
= fixture)。

| 対象 | CLI text | CLI `--json` | TUI |
|---|---|---|---|
| contest | `ac contest show abc480` → slug/title/duration/rated_range/registerable/period(`out/real-contest-show-abc480.txt`) | `{"slug":"abc480","title":"AtCoder Beginner Contest 480","duration":"100 minutes","penalty":"5 minutes","rated_range":"- 1999","registerable":false,…}`(`real-contest-show-abc480.json`) | contests 一覧・contest detail の同項目(`screens-anon/anon-joinfail.txt` は fixture contest で同レイアウト) |
| problem | `ac problem get abc480_a` → problem/contest/dir/score/time_limit/memory_limit/url/問題文(`real-problem-get-a.txt`) | `{"problem":"abc480_a","contest":"abc480","score":100,"time_limit":"2 sec","memory_limit":"1024 MiB","content_hash":"9250…","from_cache":false,…}`(`real-problem-get-a.json`) | statement 画面の problem/contest/dir/time_limit/memory_limit/url/score/lang + 問題文(`screens-alg2/statement2.txt` 等) |
| problem list | `ac problem list` → `PROBLEM NAME DIR TIME MEM` 表(`real-problem-list.txt`) | `problem-list.json` | problems 一覧の `PROBLEM NAME DIR TIME MEM`(`screens-alg1/problems.txt`) |
| session | `ac session list` → `ID KIND PHASE CONTEST WORKSPACE`(`real-session-list.txt`) | - | sessions 一覧の同列(`screens-alg2/sessions.txt`) |
| analysis | `ac analyze source --status <run>` → run/problem/elapsed/report ready(`cli-analyze-source-a.status`) | `--json` で `SourceAnalyzeReport` 全量(bounds/binding/report メタ) | bounds ブラウザ `bounds N/N` + bound detail(先行記録 §3.1 と同一 report を描画) |

`problem get` の `--json` 再実行で `cache: hit` /
`from_cache` の遷移も確認(初回 cache miss → hit)。
サンプルは `problem samples` で
`testcases/samples/sample-{1..3}.{in,out}` +
`.meta.json` として永続化(実 abc480_a = 3 件、
fixture abc351 = 各 2 件)。

## 5. 実サービス匿名取得(TTY_REAL=1 / 実 CLI)

人間境界(認証・実 POST)を越えない範囲で、実
atcoder.jp への匿名公開データ取得を実測。

### 5.1 TTY 実サイト(anon.exp、TTY_REAL=1)

`.tmp/tty-evidence-real/` で `TTY_REAL=1 run.sh anon`:
fixture transport を外して実 atcoder.jp に接続。

- ホーム: `daemon up` / `sessions none yet` /
  `sign-in` は匿名チェック経路。
- `c` → contests: **実 AtCoder のコンテスト一覧**
  (abc487/abc488/agc080/ahc075/awc0212 等、開始時刻・
  duration・rated 付き)を TUI に表示
  (`screens-anon/anon-joinfail.txt`)。
- 観察: 初回ランはデーモン起動 + 実フェッチが固定
  wait を超過し `loading contests…` のまま記録点を
  過ぎた。2 回目以降はキャッシュ・デーモン済みで
  一覧が描画された。実サイトのレイテンシを考慮した
  wait 調整は今後の課題(§9)。

### 5.2 実 CLI 匿名ラン(`.tmp/real-anon/`)

`XDG_STATE_HOME=.tmp/real-anon/state` で実 atcoder.jp
に対し GET 系コマンドを実行:

- `ac contest list` → 実一覧(TTY と同一内容、
  `real-contest-list.txt`)。
- `ac contest show abc480` → text/JSON とも取得成功
  (`registerable false`、period unix 時刻)。
- `ac contest join abc480 --participation practice` →
  セッション `s-18ecdf849113c798-f849-0`(kind
  algorithm / phase prepared)を作成し、workspace
  `…/workspaces/abc480` に 7 問題を展開
  (`real-session-list.txt`)。practice 参加は登録 POST
  を伴わない設計のため匿名で完結。
- `ac problem list` / `ac problem get abc480_a` →
  問題文・サンプル取得成功。`--json` 再実行で
  `from_cache`/`cache: hit` を確認。
- `ac auth status` → `anonymous (GET /settings)`。
- 送信系: 匿名での official join/submit は fixture・
  実サイトともに `ac auth import` の人間境界で
  fail-closed(§1.1・§2)。実 POST は一切未実施。

## 6. 認証失効・通信断からの復旧(実 TTY)

- **認証失効→import→再試行**: §1.2 authimp で
  `session-expired` の join 失敗 → sign-in 画面での
  cookie ペースト → `credentials stored — signed in as
  e2e_user` → Enter で join 自動再試行成功、を実測。
- **匿名 official join**: fixture/実サイト設計ともに
  `authentication required` で fail-closed、案内
  (`i sign in` / `j rejoin`)を表示(§1.4・§2)。
- **通信断**: `fx-bad` で `AtCoder gateway
  unavailable` を表示しつつ UI 生存(§1.4)。
  デーモン一時切断時の `daemon unreachable —
  reconnecting automatically` → `daemon up` 自動復旧も
  観測(先行記録 §2.3 と同経路)。

## 7. RA2 評価への影響差分(ff1ed9f → e58cb3c)

`git diff ff1ed9f..e58cb3c -- crates/` の内訳:

- `ac`(CLI/TUI/daemon 配線): #239 問題操作フロー、
  #240 heuristic TUI フロー、#242 bounds 表示、
  #252 TUI 内 credential import + adopt 修正、
  #253 認証前 POST ゲート、#255 ハーネス。
- `ac-resource`(静的リソース境界エンジン): #256
  「library 内部反復の課金 + 未証明境界の degrade」。
- `ac-llbc-extract`: #254 キャッシュ crate manifest の
  workspace 隔離(`isolate_manifest_workspace`)。
- **`ac-heuristic`・eval/trial 実行系・`ac-max`・
  `ac-binding`・`ac-analysis`・`ac-frontend` に差分なし**。

したがって ff1ed9f で計測した RA2 固固定候補の評価値
(`docs/spikes/analysis/243-ra2-fixed-candidate-reevaluation.md`)
は eval 経路に影響を受けず、そのまま最終候補
`e58cb3c` に持ち越せる。`ac-resource` の境界結果は
`ac analyze` の表示にのみ使われ、heuristic eval の
trial 採点・比較・promote 判定には関与しない
(依存方向: `ac-resource` ← `ac` のみ、
`ac-heuristic` からの依存なし)。本書の AHC eval
(40 trials)も同一経路で完動を確認済み。
RA2 の AC-19 判定記録は spikes 文書側の結論を参照。

## 8. #232(stack overflow)照合

- Issue #232: debug プロファイルで daemon が
  `ac analyze source` 中にスタックオーバーフロー
  SIGABRT し得る。リリースプロファイルは非影響と
  されていた。
- 本検証: `target/release/ac` で `RUST_MIN_STACK`
  なしに `ac analyze source` を複数回実行し、
  いずれも bounds レポートを正常生成(§3)。
  macOS DiagnosticReports に `ac` のクラッシュ
  レポートなし。**記述どおり release では再現せず**。
- ただし §3.1-1 の大規模入力時 `--status` ハングは
  別種の応答性問題として新規観察(修正効果の照合とは
  別件)。

## 9. 検出した問題・観察(要フォローアップ)

1. **大規模解析 run の `--status` ハング + TUI 切断表示**
   (§3.1): release で再現。レポート規模依存が疑わしい。
   フォローアップ Issue 起票を推奨。
2. **experiment define の build 既定 `Auto`**:
   ac workspace 配下の単一ファイル solver で
   `cargo build` を選び失敗する。`rustc` 明示で回避
   可能だが、既定値の検出ヒューリスティックは
   単一ファイル用途で誤り得る。UX 改善の検討余地。
3. **TTY_REAL 初回の daemon/フェッチ遅延**: 実サイト
   匿名ランで固定 wait 内に contests 一覧が揃わない
   ことがある。ハーネスの wait 調整または実サイト向け
   の余裕設定が望ましい(製品側の問題ではない)。
4. **`elapsed_ms` の意味**(既知): 経過時間であり
   実行時間ではない(先行記録 §5-4)。
5. **llbc キャッシュ/workspace 配置**: 先行記録 §5-2
   の問題は #254(`isolate_manifest_workspace`)で
   修正済み。本ハーネスでは防御的にキャッシュを
   `${TMPDIR}/ac-tty-llbc` へ symlink する運用を継続
   (`run.sh` `prep_ana`)。

## 10. 包括ゲート

- `mise run check`(= `cargo fmt --all -- --check` +
  `cargo clippy --workspace --all-targets -- -D warnings` +
  `cargo test --workspace`)を本ワークツリーで実行:
  **全 green**(fmt/clippy 警告なし、ワークスペース全
  テストスイート合格・失敗 0)。
- 実 TTY 証跡は CI で得られない操作・画面・失敗経路を
  上記の通りカバーし、ハーネスは git 管理下で再現可能。

## 11. 残存制約・人間境界

- 実 AtCoder への認証(`ac auth import` の実 cookie)・
  実 POST/提出は一切行っていない。実サイト検証は
  匿名 GET と practice join(登録 POST なし)に限定。
- fixture の join/submit 受理は fixture 状態機械による。
- TUI 画面証跡は typescript 再構成であり、実フォント・
  色・描画タイミングの最終目視は人間ゲートに残る。
- RA2 の AC-19 最終判定は spikes 記録側の結論に従う
  (本書は eval 非影響の差分検証まで)。

## 12. Go/No-Go 判定

**GO(再候補として妥当)。**

- release ビルド・無回避設定で、初回→join→問題閲覧→
  実エディタ(vi)起終→テスト失敗差分→解析
  (running 観測・スクロール非干渉・cancel-during-run
  `cancelled` 画面)→submit preview→結果→再起動再開の
  全経路を実 TTY 証跡付きで確認。
- AHC 全経路(準備→toolset→seeds→experiment define→
  eval 40 trials→compare→promote→submit preview→
  送信→accepted→submissions/detail)を TUI のみで完結。
- 認証失効→TUI 内 import→join 再試行、匿名 fail-closed、
  通信断時の UI 生存を確認。
- 実サイト匿名取得を TTY/CLI/JSON で区別して記録し、
  fixture 検証と分離。
- RA2 評価経路に差分なしを確認し、ff1ed9f の固定候補
  計測を最終候補へ持ち越し可能。#232 は release で
  非再現を確認。
- §9 の観察事項(特に大規模解析 `--status` ハング)は
  フォローアップ Issue 起票を推奨するが、通常規模の
  利用を阻害する証拠はなく、再候補化のブロッカーとは
  判断しない。

# release-0-3-0 リリース候補 TTY・包括検証記録

Issue #243(親 #237)。PR #236 差し戻しレビューの Proof 要件を満たす
再候補化検証のうち、**実 TTY 操作証跡・契約確認・表示/非干渉・
包括ゲート**を記録する。RA2 固定候補の再集計は同 Issue の前半として
`docs/verification/ra2-release-candidate.md` 系の記録
(ブランチ `243` コミット `bc3ddbe`「243: ra2 fixed-candidate
re-evaluation record」)に譲り、本書はそれを参照する。
プロダクトコードの変更はない。

検証対象: `release-0-3-0` 先頭 `80e3b6d`(PR #250 マージ後)を
ビルドした `target/debug/ac`(`ac 0.3.0`)。実行環境: macOS arm64、
expect 経由の疑似端末 `stty rows 40 cols 120` で `ac tui` を操作し、
画面は typescript から 40x120 グリッドへ再構成した。
AtCoder 側は全て fixture サーバ(`fx-alg` = abc351、`fx-ahc` = ahc999、
`fx-bad` = ゲートウェイ断)で、実 AtCoder への通信・実 POST は行って
いない(人間境界)。

隔離環境: 各ランで `XDG_STATE_HOME` / `XDG_RUNTIME_DIR` を
`.tmp/tty-evidence/state-*` に分離し、`AC_ATCODER_FIXTURE_DIR` で
fixture を指し、`AC_CLIPBOARD` は `tee <file>` 形式の単純コマンド、
`AC_EDITOR` は引数を記録するだけのスクリプト、`AC_CHARON` は
`.tmp/charon/charon`(ピン止め 0.1.331)を指定した。
`RUST_MIN_STACK=67108864` は debug ビルドのデーモン・スタック
オーバーフロー既知問題(ra2 記録 §2)への回避として付与。

証跡の置き場(git-ignored): `.tmp/tty-evidence/`。
`alg1.exp` / `alg2.exp` / `adopt.exp` / `adopt2.exp` / `anon.exp` /
`badnet.exp` / `ahc2.exp` / `ahc3.exp` / `ana*.exp` が操作手順、
`out/ts-*.txt` が端末 typescript、`out/offsets-*.txt` が各記録点の
バイトオフセット、`out/screens-*/*.txt` が再構成画面、
`out/editor.log` / `out/clipboard.txt` が外部プロセス起動の記録。

なお、上記スクラッチ証跡は Issue #255 で `scripts/tty-evidence/` の
再現可能ハーネスとして git 管理化した(手順は同ディレクトリの
README.md)。ハーネス側では `ahc1`〜`ahc3.exp` を
`ahc-join.exp`/`ahc-flow.exp` に再構成し、スクラッチの
`vt100dump.py` を `vt100dump.rs` に移植している。

## 1. アルゴリズム競技の実 TTY 操作記録

### 1.1 初回ラン(alg1、匿名・新規状態)

`state-alg` を空で起動し、ホームの first-run 表示
("sessions none yet — this looks like a first run" /
"sign-in anonymous")から開始。

| 操作 | 結果(画面) |
|---|---|
| `c` → コンテスト一覧 → `abc351` 選択 | contests 一覧に `abc351 Fixture Contest 351` が表示 |
| `j` → 参加設定 | `participation practice` / `workspace generate under the data dir` が既定で表示 |
| Enter → 確認 → `y` | `join abc351 with these settings?` → 問題一覧へ遷移 |
| join 完了 | `problems — s-18ecd341d1e67670-5b7b-0`、問題 `abc351_a`/`abc351_b` が生成ワークスペース `state-alg/ac/workspaces/abc351/{a,b}` に展開 |
| 問題選択 → Enter | statement 画面: 問題文・入出力・制約・サンプルが表示 |
| `g` | サンプル取得後も statement が正常表示(フェッチ経路の生存確認) |
| `e` | `AC_EDITOR` が `…/workspaces/abc351/a/src/main.rs` を引数に起動(`out/editor.log` に記録)。復帰後も statement が再描画 |
| 解答記述 → `t` | test 画面でサンプル実行(結果は 1.2 参照) |
| `c` → copy 画面 → Enter | `link = canonical problem URL` を選択。`AC_CLIPBOARD=tee` が `https://atcoder.jp/contests/abc351/tasks/abc351_a` を `out/clipboard.txt` に書き出し |
| `q` | TUI 終了 |

### 1.2 再起動・再開 + 提出状態機械(alg2、認証済み)

`state-alg` を維持したまま `ac tui` を再起動。

- ホーム: `sessions 1 in progress — resume anytime`、
  `sign-in e2e_user (authenticated)`(fixture の認証情報を
  `ac auth import` 相当で事前投入済み)。
- `r` → sessions → Enter で**同一セッション**
  `s-18ecd341d1e67670-5b7b-0` の問題一覧に復帰(再起動またぎの再開を確認)。
- statement → `c` copy → Enter でリンクをクリップボードへ
  (`clipboard.txt` に canonical URL)。
- `t` test: `samples/sample-1 PASS 251ms 1.9MiB`、
  `samples/sample-2 PASS 244ms 1.9MiB`、case detail に verdict/metrics。
- `u` submit: preview → `y` 送信 → `outcome accepted` /
  `submission sub-1796043131118-0` / `language Rust (1.70.0)` /
  `attempts 1`。`l` submissions 一覧・Enter で submission detail・
  `r` で refresh まで遷移し、状態機械(submit preview → sent →
  status polling → submissions/detail)が fixture 上で完動。
- 人間境界: 提出は fixture の提出状態機械のみで、実 AtCoder への
  POST・実 submission id は発生していない。

## 2. 契約確認

### 2.1 既存ワークスペースの adopt(非破壊)

`state-adopt2` で abc351 に参加し、参加設定で `w` により
`workspace adopt` を選択、パス `/tmp/ac-adopt` を入力。

- 確認画面: `workspace adopt `/tmp/ac-adopt` (never overwritten)`。
- join 後の問題一覧は DIR 列が `-`(生成 `a/` `b/` ではなく
  adopt 先を使用)。
- `/tmp/ac-adopt/.ac/workspace.json` が書き込まれ
  (`contest: abc351`、`problems: [a, b]`)、事前配置した
  `SENTINEL.txt`・`compete.toml`・`a/`・`b/` はそのまま残存
  (上書きなしを実測)。

観察: 初回試行(`adopt.exp`)では adopt パスが確定画面に反映されず
`generate` のまま進んだ。入力タイミング起因の可能性が高いが、
再現条件は未確定のため要フォローアップとして記録する
(adopt 経路自体は adopt2 で実証済み)。

### 2.2 AHC 独立導線

`state-ahc` + `fx-ahc`(ahc999)で、アルゴリズム競技とは独立した
heuristic フローを操作。

- ホーム `a` → **ahc home**: 「session → toolset → seeds →
  experiment define → eval → compare → promote → submit preview」
  の独立フロー説明と `s sessions · c contest · e experiments · i status`。
- `s` → ahc sessions: `s-18ecd449295bea40-f3d7-0 prepared ahc999`
  (workspace `state-ahc/ac/workspaces/ahc999`)。
- Enter → **hub**: session 情報(kind heuristic / phase prepared)、
  toolsets `ahc999_a-890c214a1245 ready batch max`、experiments (empty)。
  toolset は事前に `heuristic toolset prepare`(offline `file://`
  アーカイブ)で構築済み。
- toolset 選択 → Enter → **seeds**(空)→ `d` **seed define**
  (kind train / spec range / input `1 20 1`)→ Enter で
  `seed defined …-train-31eaa129af8c Train 20 seeds`。
- seeds 一覧に seed set が出現 → Space で選択 → Enter →
  **experiment define**(toolset・seed set が表示、`i` で id=`x1`、
  `c` で candidates=`/tmp/solver.rs`、build=none)→ Enter で
  `experiment defined x1 status planned candidates 1`。
- Enter → **experiment** 詳細: `status planned`、
  `trials 0 completed …`、アクション `c compare · e eval · p promote`。

eval / compare / promote / submit preview の後段操作は本記録の
範囲外(define 完了までを証跡とした)。

### 2.3 認証・通信障害からの復旧

- `state-anon`(認証情報なし)の初回ラン: anonymous ホーム、
  contest setup で participation を `p` で巡回
  (official 表記まで確認)。fixture は認証を強制しないため
  anonymous のまま join が受理されセッションが生成された
  — fixture の仕様であり、実 AtCoder では `ac auth import` が
  前提(人間境界)。
- `state-bad` + `fx-bad`(ゲートウェイ断): `c` で contests を
  開くと `AtCoder gateway unavailable: No such file or directory
  (os error 2) (Internal)` のメッセージポップアップが表示され、
  `r` refresh・Esc・`q` は正常に効く(UI は障害で死なない)。
  別ラン(ahc3 初回)ではデーモン起動直後の一時的な
  `daemon unreachable — reconnecting automatically` が自動復旧し
  `daemon up` に戻る画面も観測された。

## 3. 表示検証・非干渉

### 3.1 解析(SourceAnalysis)の実 TTY 実行

`state-alg` の abc351_a ワークスペースで `ac analyze spec build a`
により spec を永続化後、問題一覧で `s` → SourceAnalysis 画面。

- idle: `press s to start · x cancels while running · r reruns`。
- `s` submit → **running 状態を実測**:
  `⠹ source.analyze running (x cancels)` /
  `run analysis-18ecd60e3dd9cb38-12414-3` / `status running`。
- そのまま完了し、finished の bounds ブラウザが描画された:
  `bounds 3/3`、bound #1 `abstract_steps unknown`、
  #2 `iteration_count upper_bound ≤ 18446744073709551615`、
  #3 `bytes_peak lower_bound ≥ 4`(scope `function a::main`、
  conditional/11 open assumptions 等のフラグ付き)。
  `j`/`k` で選択移動すると detail ペインが bound #1→#2 に追従
  (フィルタ `f`・ソート `o`・コンテキスト `Tab` のキー割当も
  フッタに表示)。
- 失敗経路もクリーンに描画されることを確認: spec 未構築時は
  `error: no persisted spec at …; run `ac analyze spec build` first`、
  Charon 未検出時は pinned 版と取得先を含む案内、
  Charon 実行失敗時は診断をそのまま表示し `press r to retry`。
- **キャンセル**: fixture 題材は約 2–3 秒で完了するため、
  running 中に `x` を送ったが settle が先行し `cancelled` 状態の
  画面までは至らなかった。`x` → `Call::SourceAnalyzeCancel` の
  ディスパッチと二重送信防止は単体テスト
  `source_analysis_running_x_cancels_once`
  (`crates/ac/src/tui/mod.rs`)で担保されており、デーモン側の
  cancel は `ac analyze source --cancel <run>` の CLI 経路と
  同一の `source.analyze.cancel` を使う。
- **非干渉**: 解析 run はデーモンの専用ワーカーで実行され、
  ra2 記録 §3 で `ac session list` / `ac daemon status` が解析中も
  即時応答することを実測済み。本記録でも解析完了後に問題一覧・
  statement への往復が即座に行えた。TUI/CLI/JSON の結果意味は
  同一 `SourceAnalyzeReport` を描画する経路であり、JSON の
  bounds 内容と TUI bounds 表の対応は ra2 記録 §1 の
  driver 一致検証に基づく。

### 3.2 通常競技操作への非干渉

§1・§2 の全操作(問題閲覧・テスト・提出・copy・editors・
heuristic フロー)は解析 run と独立に完動し、解析画面からの
Esc 復帰・問題一覧・statement 遷移に支障はなかった。

## 4. 包括ゲート

- `mise run validate:integration`(= `mise run check`:
  `cargo fmt --all -- --check` + `cargo clippy --workspace
  --all-targets -- -D warnings` + `cargo test --workspace`)
  を `release-0-3-0` マージ済みの `243` ブランチ・ワークツリー
  (`.tmp/wt-243doc`)で実行: **全 green**。fmt/clippy 警告なし、
  ワークスペース全テストスイート合格(45 個の test result 全て ok、
  失敗 0)。
- 実 TTY 証跡は CI では得られない操作・画面・失敗経路を上記の
  通りカバーした。

## 5. 検出した問題・観察(要フォローアップ)

1. **adopt パス入力の初回不反映**: `adopt.exp` で `w` → パス入力
   → Enter 後も確定画面が `generate` のままだった(長いパス
   `/Users/rebui/work/ac/.tmp/tty-evidence/ws-adopt`)。
   `adopt2.exp`(短い `/tmp/ac-adopt`)では正常。入力タイミングか
   パス長依存の可能性。再現条件の切り分けを推奨。
2. **llbc キャッシュが cargo workspace 内にあると Charon が失敗**:
   隔離 `XDG_STATE_HOME` をリポジトリ配下(`.tmp/`)に置くと、
   `cache/llbc/work/<digest>/crate` の生成 Cargo.toml が
   `/Users/rebui/work/ac/Cargo.toml` の workspace を親に検出され、
   `current package believes it's in a workspace when it's not`
   で `cargo build --unit-graph` が失敗する。回避として
   `state-alg/ac/cache/llbc` を `/tmp` への symlink に変更して
   解消(証跡は `out/screens-ana2/`)。state dir を任意の場所に
   置ける製品仕様上、workspace 内配置はあり得るため、生成 crate
   manifest への `[workspace]` 付与などの検討余地あり。
3. **debug ビルドのデーモン・スタックオーバーフロー**(既知):
   ra2 記録 §2 の通り `ac analyze source` が dev プロファイルで
   デーモンを abort させ得る。本検証は `RUST_MIN_STACK=64MiB` で
   回避して実施。リリースビルドでの再現有無は別途確認要。
4. **`elapsed_ms` の意味**(既知): 終端後も単調増加する経過時間で
   あり実行時間ではない(ra2 記録 §5)。
5. **`AC_CLIPBOARD` の契約**: シェル文字列ではなく実行可能な
   コマンドとして解釈される。`tee <file>` で動作確認済み。

## 6. 残存制約・人間境界

- 実 AtCoder への通信・公式認証(`ac auth import` による実 cookie)
  ・実 POST/提出は一切行っていない。提出・サンプル取得・
  join の受理は全て fixture の状態機械による。
- AHC の eval / compare / promote / submit preview 以降は
  未操作(experiment define 完了まで)。
- TUI の画面証跡は typescript からの再構成であり、実フォント・
  色・描画タイミングの最終目視は人間ゲートに残る。
- 検証バイナリは debug プロファイル。性能特性は release ビルドと
  異なり得る(ra2 記録 §3 参照)。

## 7. Go/No-Go 判定

**GO(再候補として妥当)。**

- 実 TTY で 新規→join→問題閲覧→editor 起動/復帰→test→
  submit 状態機械→再起動再開 の全経路を操作証跡付きで確認。
- adopt 非破壊・AHC 独立導線(toolset→seeds→experiment define
  まで)・障害時の UI 生存を確認。
- 解析の running 表示・finished bounds ブラウザ・失敗経路の
  描画を実測。キャンセルは単体テスト + CLI 同一経路で担保
  (fixture が高速なため live cancelled 画面は未取得 — 残存制約)。
- `validate:integration` 全 green。
- §5 の観察事項は機能ブロッカーではないが、adopt パス不反映の
  再現切り分けと llbc/workspace 配置問題はフォローアップ Issue
  起票を推奨。

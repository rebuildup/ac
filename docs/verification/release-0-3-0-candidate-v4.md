# release-0-3-0 再候補 実用性検証記録(v4)— 実サイト TTY 証跡

Issue #276(親 #236 再レビュー / ADR-0013 案 A)。先行記録 v3
(`docs/verification/release-0-3-0-candidate-v3.md`、対象
`release-0-3-0` @ `9f03ab4`)は fixture サーバのみでの証跡だった。
本記録はレビュー指摘「AC-18 は実サイトでの代表的な TUI 競技
フローの証跡を要求する」に応え、**実 atcoder.jp に対する匿名
practice join → 問題閲覧 → サンプル永続化 → テスト実行**を
release ビルドの実 TTY で完走させた記録である。

## 0. 検証対象とスコープ

- バイナリ: `target/release/ac`(`ac 0.3.0`)、`release-0-3-0`
  ブランチのツリーで `cargo build --release`。
  回避設定なし。
- 実 TTY: expect 経由の疑似端末 `stty rows 40 cols 120`。
  画面は typescript から再構成
  (`scripts/tty-evidence/vt100dump.rs`)。
- AtCoder 側: **実 atcoder.jp**(`TTY_REAL=1`)。認証・cookie・
  実 POST(提出)は行っていない。join は既定の practice モードで、
  AtCoder への書き込みは発生しない(匿名 GET のみ)。
- 対象コンテスト: **abc480**(AtCoder Beginner Contest 480、
  2026-10-17 開催済み、7 問題 a–g)。終了済みコンテストのため
  匿名で practice join が可能。
- 隔離: `XDG_STATE_HOME` / `XDG_RUNTIME_DIR` を
  `.tmp/tty-evidence-real/state-realpractice` に分離。
- 証跡(git-ignored): `.tmp/tty-evidence-real/out/`。
  `ts-realpractice.txt` が typescript、
  `offsets-realpractice.txt` が記録点、
  `screens-realpractice/*.txt` が再構成画面。
- シナリオ定義: `scripts/tty-evidence/alg/realpractice.exp`
  (`TTY_REAL=1 run.sh realpractice`)。

## 1. シナリオ結果

`TTY_REAL=1 TTY_EVIDENCE_WORK=.tmp/tty-evidence-real
AC_BIN=target/release/ac scripts/tty-evidence/run.sh realpractice`
を実行し、exit 0 で完走。記録点は 13 点:

| 記録点 | 内容 |
|---|---|
| home | TUI 起動、daemon up |
| contest-lookup | slug 入力(`abc480`) |
| contest-detail / contest-detail-loaded | Contest 画面(§3 の観測あり) |
| join-setup / join-confirm | `j` で join 画面、practice が既定選択であることを確認して Enter |
| join-done | practice join 完了、session `s-18ed01f5ad500208-141e1-0`(algorithm, prepared)が workspace `abc480/` に作成 |
| problems | 7 問題(a–g)の一覧が表示される |
| samples-fetched | 全問題のサンプルが `testcases/samples/` に永続化(§2) |
| statement-a / statement-b | 問題文の閲覧(abc480_a / abc480_b) |
| solution-written | 問題 a の正解ソルバーを `AC_EDITOR` 経由で記述 |
| test-done | サンプルテスト 3 件全て `PASS`(§2) |

### 到達画面とシナリオ exit の区別

expect シナリオの exit 0 はスクリプトの完走を意味し、各画面への
実到達は typescript/再構成画面で個別に確認した。上表の全記録点に
対応する `screens-realpractice/*.txt` が存在し、内容も期待通り
(問題一覧・PASS 結果・問題文)であることを目視確認済み。

## 2. 永続化とテスト結果

- サンプル: `abc480/{a..g}/testcases/samples/` に
  `.in`/`.out` が各 16 件ずつ永続化(計 32 ファイル)。
  a:3 件、b/c/d/e/f:各 2 件、g:3 件 — AtCoder 側のサンプル数と
  一致。
- テスト: 問題 a(abc480_a「ADjacent」)の正解ソルバーで
  `samples/sample-1..3` が全て `PASS`(304–305ms、1.8MiB)。
  case detail に `verdict PASS` と stdout(`Yes`)が表示される。
- セッション: `ac session list` で `algorithm / prepared /
  abc480` のセッションが state dir に残ることを確認。

## 3. 観測された既知の挙動(非ブロッキング)

- Contest 画面の detail パネルが記録区間(~85 秒)を通して
  `loading…` のままだった。CLI `ac contest show abc480` は同一
  バイナリで正常に詳細を返す(コールド約 21 秒)。join・問題閲覧・
  テストには影響しない。原因は未特定で、フォローアップとして
  Issue #277 に記録した。
- 実サイトでは `contest.show` が複数の逐次 fetch を行うため、
  コールド状態では画面反映まで十数秒かかる。fixture 環境より
  遅いのは実測通り。

## 4. スコープ外

- 認証・実 POST(提出送信)は行っていない。提出経路は v3 の
  fixture 証跡(alg2/ahc-submit の `outcome accepted` まで)と
  匿名拒否(fail-closed)の記録でカバー済み。
- Windows ネイティブ・WSL2 実機は本記録の対象外(macOS のみ)。
  代表的経路として macOS を選択。
- RA2(AC-19)の解析品質は本記録の対象外(別系統 #230)。

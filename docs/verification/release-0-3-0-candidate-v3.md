# release-0-3-0 再候補 実用性検証記録(v3)

Issue #273(親 #236 再レビュー / ADR-0013 案 A)。先行記録 v2
(`docs/verification/release-0-3-0-candidate-v2.md`、対象
`e58cb3c`)以降に統合された修正群の固定候補
`release-0-3-0` 先頭 `9f03ab4`(PR #274 マージ)を対象に、
**release ビルド・回避設定なし**での実 TTY 証跡を記録する。
プロダクトコードの変更は本記録には含まれない(検証ハーネス
`scripts/tty-evidence/` の拡張のみ、PR #270/#272/#274)。

## 0. 検証対象とスコープ

- バイナリ: `target/release/ac`(`ac 0.3.0`)、
  `cargo build --release` を `release-0-3-0` @ `9f03ab4`
  相当のツリーで実行。`RUST_MIN_STACK` その他の回避設定は
  **未使用**。
- 実 TTY: expect 経由の疑似端末 `stty rows 40 cols 120`。
  画面は typescript から 40x120 グリッドへ再構成
  (`scripts/tty-evidence/vt100dump.rs`)。
- AtCoder 側: fixture サーバのみ
  (`AC_ATCODER_FIXTURE_DIR`)。実 atcoder.jp への通信・認証・
  実 POST は本記録では行っていない(§4)。
- 外部ツール: `AC_CHARON=/Users/rebui/work/ac/.tmp/charon/charon`
  (ピン止め 0.1.331)、`AC_EDITOR=vi`、`AC_CLIPBOARD` は記録用。
- 隔離: `XDG_STATE_HOME` / `XDG_RUNTIME_DIR` を
  `.tmp/tty-evidence-final/state-*` に分離。
- 証跡(git-ignored): `.tmp/tty-evidence-final/out/`。
  `ts-*.txt` が typescript、`offsets-*.txt` が記録点、
  `screens-*/*.txt` が再構成画面、`fixture-*-requests.log` が
  fixture への全リクエスト記録。

### スコープ(ADR-0013 案 A)

v0.3.0 のリリース構成は「TUI 実用版」とし、AC-18
(説明書・CLI 予備設定なしで `ac tui` から競技開始・一連操作
完結)をゲートとする。RA2 の AC-19 収束は別開発系統
(#230、#195–#202/#217)へ分離した
(`docs/adr/ADR-0013-release-composition-tui-vs-ra2.md`)。
本記録は TUI 実用版の証跡であり、RA2 解析品質の受入は
対象外。

## 1. シナリオ結果一覧

`AC_BIN=target/release/ac AC_CHARON=.tmp/charon/charon
TTY_EVIDENCE_WORK=.tmp/tty-evidence-final scripts/tty-evidence/run.sh all`
を release バイナリで実行。全 15 シナリオが exit 0。

| scenario | 記録点数 | 内容 |
|---|---|---|
| alg1 | 22 | 匿名 join → 問題/test(FAIL diff 表示)/samples/submit は認証ゲートで拒否(POST 0 件) |
| alg2 | 14 | TUI 内 cookie import → `e2e_user (authenticated)` → 再起動またぎ resume → test/submit `outcome accepted` → submissions/detail |
| editor | 5 | `AC_EDITOR=vi` 実エディタ起終・編集反映・TUI 復帰 |
| authimp | 6 | 匿名 join の auth-required 失敗 → TUI import → 自動 retry で join 成功 |
| adopt / adopt2 | 8 / 6 | 既存ワークスペース adopt(長短パス)非破壊 |
| ahc-join | 8 | heuristic home → contest → join |
| ahc-flow | 27 | TUI `p` toolset prepare → seeds → experiment → eval 40 trials → compare → promote → submit preview(匿名拒否)→ submissions |
| ahc-submit | 10 | TUI 内 cookie import → preview → send → `outcome accepted` → submissions/detail |
| anon | 3 | 匿名 join が fixture で fail-closed 拒否 + `i sign in`/`j rejoin` 分岐案内 |
| badnet | 3 | fixture transport 断 → gateway unavailable 表示と UI 生存 |
| anaspec | 5 | spec build を TUI のみで実施(CLI・`AC_CHARON` 不要) |
| ana | 8 | 解析 run → 実行中スクロール → `status cancelled` / `error: extraction cancelled` |
| ana3 | 7 | run 直後の即 cancel → 同上 `cancelled` |
| ana4 | 9 | problem b の spec build も TUI → ~9万 bounds 巨大レポートがページ取得で描画 |

## 2. v2 からの差分証跡

### 2.1 AC-18: CLI 予備設定なしの spec build(#269)

`anaspec.exp` は `ac analyze spec build` を一切呼ばず、
Analysis 画面の `b` で Problem Spec を永続化し、
SourceAnalysis idle への到達までを記録する
(`screens-anaspec/ana-spec-built.txt` に spec provenance、
`ana-spec-source-idle.txt`)。#271 以降、Problem Spec の
事前構築は ana 系シナリオでも不要(anaspec が先に永続化)。

### 2.2 AC-18: TUI 内完結の toolset prepare / 認証 import(#271)

- `ahc-flow.exp`: hub の `p` で toolset prepare フォーム →
  Enter。fixture manifest が task page の
  `FixtureTools.zip` リンクと zip 本体を配信し、デーモンの
  `DaemonToolFetcher` が `AC_ATCODER_FIXTURE_DIR` を解釈して
  取得・ビルド(`screens-ahc-flow/h3-toolsetprepare-form.txt` →
  `h3-toolsetprepared.txt`、`toolset ahc999_a-890c214a1245
  ready`)。`ac heuristic toolset prepare` の CLI 事前実行は
  廃止。
- `alg2.exp` / `ahc-submit.exp`: いずれも `ac auth import`
  CLI なしで、ホーム `i` → status `i` → cookie 貼付 →
  `e2e_user (authenticated)` を TUI 内で達成
  (`screens-alg2/authimport2.txt`、
  `screens-ahc-submit/hs-authimport.txt`)。

### 2.3 #265: 巨大レポートのページ取得(ana4)

`ana4.exp` は problem b の `src/main.rs` に 30000 の
`tty_dead_*` 関数を補完(run.sh `topup_ana_fns`、冪等)し、
spec build も TUI で行った上で解析 run を完走させる。
結果 `bounds 90003/90003`(report JSON は IPC inline 上限
16 MiB を大きく超過)が `source.analyze.report` の
ページ取得経由で bounds ブラウザに描画され
(`screens-ana4/ana4-bounds.txt`)、bound 選択で detail が
`== bound #2 — function b::tty_dead_10874 ==` に遷移
(`ana4-detail.txt`)。v2 §9 の既知問題(巨大レポートで
status/TUI がハング)は #266 のページ取得で解消している
ことを実 TTY で確認。

### 2.4 解析 run の cancel(ana/ana3)

cancel token は Charon 子プロセス実行中のみポーリング
され、lowering/binding フェーズでは効かない。release
ビルドでは小規模ソースの解析が数秒で終わり、固定 wait の
`x` が間に合わなかったため、`prep_ana` は dead 関数を
100k(problem a)/140k(ana3 の冷キャッシュ用)/30k
(problem b、ana4)まで補完する。結果:

- `ana`: `status cancelled` / `error: extraction cancelled`
  (elapsed 5.033s、Charon キルを確認、
  `screens-ana/ana-cancel2.txt`)。
- `ana3`: run 直後 cancel → `cancelled`(elapsed 0.734s、
  `screens-ana3/ana3-cancel2.txt`)。
- いずれも cancel 後に `s`/`r` を押さない設計に修正
  (cancelled terminal でこれらは新規 run を submit する
  ため)。

## 3. 既存経路の健全性(v2 からの非回帰)

alg1/alg2/editor/authimp/adopt/adopt2/ahc-join/ahc-flow/
ahc-submit/anon/badnet の全記録点を v2 と同じ観点で
再確認し、join・test FAIL diff・submit preview/send/
outcome・submissions/detail・adopt 非破壊・匿名
fail-closed・ゲートウェイ断時の UI 生存に差分はない。
ahc-submit の fixture POST は認証済み経路で
`state accepted` まで到達(`screens-ahc-submit/hs-outcome.txt`)。

## 4. fixture 検証と実サービス検証の区別

- 本記録の全証跡は **fixture transport** 上のものであり、
  実 atcoder.jp の応答・認証・提出を検証したものではない。
- 実サービス匿名 GET は最終 HEAD で `TTY_REAL=1
  TTY_EVIDENCE_WORK=.tmp/tty-evidence-real
  scripts/tty-evidence/run.sh anon` を再実行し、実
  atcoder.jp のコンテスト一覧(practice/abc487/agc080/
  ahc075/awc0212 等)が `daemon up · anonymous` で描画
  され、contest detail → join setup → join in-flight まで
  到達することを確認(`.tmp/tty-evidence-real/out/`)。
  v2 §5 の実測と同じ経路であり、v2 以降の製品差分
  (#265 レポート転送、#267 submit 認証誘導、#269/#271
  TUI 導線、DaemonToolFetcher の fixture 解釈)はいずれも
  匿名公開 GET の経路を変更しない。
- 認証済み実提出・実 POST は人間境界として本検証でも
  実施していない。

## 5. 既知の残件・非目標

- RA2 解析の AC-19 収束は ADR-0013 により v0.3.0 の
  スコープ外(別開発系統で継続)。
- 実サイト初回ランのレイテンシ(v2 §9)は未解消の既知
  課題として継続。
- Windows 実機検証(#52)等の環境依存受入は本記録の対象外。

## 6. 再現手順

```sh
cargo build --release
AC_CHARON=/path/to/charon \
AC_BIN=$PWD/target/release/ac \
TTY_EVIDENCE_WORK=$PWD/.tmp/tty-evidence-final \
scripts/tty-evidence/run.sh all
```

詳細は `scripts/tty-evidence/README.md`。`ana*` 系は
`AC_CHARON` 未設定時にスキップされる。dead-code 補完は
`run.sh` の `topup_ana_fns` が冪等に行う。

# tty-evidence — 実 TTY 操作証跡ハーネス

Issue #243 で記録した `ac tui` の実端末操作証跡
(`docs/verification/release-0-3-0-candidate.md`)を、git clone のみから
再実行できるようにするためのハーネス(Issue #255)。

各シナリオは expect が割り当てた疑似端末(`stty rows 40 cols 120`)上で
`ac tui` を実際に駆動し、typescript(生の端末出力)と、そこから再構成した
40x120 の画面スナップショットを証跡として残す。AtCoder 側は全て
fixture transport(`AC_ATCODER_FIXTURE_DIR`)で、実 atcoder.jp への通信・
実 POST は発生しない(人間境界)。例外は後述の `TTY_REAL=1` 匿名モード。

## 前提

- `expect`(Tcl)がインストール済みであること(macOS は `/usr/bin/expect`、
  Linux はディストリビューションの expect パッケージ)。
- `rustc`/`cargo` が使えること(`mise install` 済みのプロジェクト
  ツールチェーンで可)。画面再構成ツール `vt100dump.rs` のビルドと、
  AHC ツールセットのビルドに使う。
- `perl` が使えること(動的 fixture 生成の HTML エスケープに使用。
  `scripts/scenarios/run.sh` と同じ依存)。
- 解析シナリオ(`ana`/`ana3`/`ana4`)のみ、ピン止めされた **charon** バイナリが
  必要(後述)。未設定なら自動的にスキップされる。

## 実行

```sh
# 全シナリオ(推奨・初回は十数分かかる)
scripts/tty-evidence/run.sh

# グループ指定
scripts/tty-evidence/run.sh alg      # 現行TUI v2の初回導線・競技フロー
scripts/tty-evidence/run.sh adopt    # 既存ワークスペース adopt(長短パス)
scripts/tty-evidence/run.sh ahc      # ヒューリスティック競技フロー
scripts/tty-evidence/run.sh anon     # 匿名参加エントリ
scripts/tty-evidence/run.sh badnet   # ゲートウェイ断からの復旧
scripts/tty-evidence/run.sh ana      # ソース解析の実行/キャンセル/非干渉

# 個別シナリオ(依存関係に注意。README「シナリオと状態」参照)
scripts/tty-evidence/run.sh alg1 alg2
```

`run.sh` は最初に `cargo build -p atcoder-cli` で `target/debug/ac`
をビルドする(`AC_BIN` で別バイナリを指定可能。その場合は
`TTY_EVIDENCE_SKIP_BUILD=1` を付けるとビルドをスキップする)。

### 環境変数

| 変数 | 既定値 | 説明 |
| --- | --- | --- |
| `AC_BIN` | `<repo>/target/debug/ac` | 検証対象バイナリ |
| `TTY_EVIDENCE_WORK` | `<repo>/.tmp/tty-evidence` | 実行ルート(state-*/out//fixtures/ を生成。git-ignored) |
| `TTY_REAL` | 未設定 | `1` で実 atcoder.jp モード。`anon`/`realpractice` のみ許可 |
| `AC_CHARON` | 未設定 | ピン止め charon バイナリのパス。`ana` に必須 |
| `TTY_EVIDENCE_SKIP_BUILD` | 未設定 | `1` で `cargo build` をスキップ |

## 生成物の見方

実行ルート(`<repo>/.tmp/tty-evidence/` が既定)の `out/` 以下:

- `ts-<name>.txt` — expect の typescript。ANSI エスケープを含む生の
  端末出力。`log_file` で記録される。
- `offsets-<name>.txt` — `<記録名> <バイトオフセット>` の一覧。
  スクリプト中の `evidence_record` が各操作ポイントで追記する。
- `screens-<name>/<記録名>.txt` — offsets の各時点までの出力を
  `vt100dump` が 40x120 の文字グリッドに再構成した最終画面。
  生成後に絶対パスを `<repo>`/`<work>`/`<adopt-ws>` へ正規化して
  ある(タイトルバー等で途中切断されたパスも正規化を試みる)。
- `<name>.log` — expect スクリプトの標準出力(`recorded ...` 等)。
- `clipboard-*.txt` — `AC_CLIPBOARD` が書き出した内容の記録。
- `editor.log` — `AC_EDITOR` スタブが受け取った引数の記録。
- `fixtures/<kind>/requests.log` — fixture transport が記録した
  HTTP リクエスト列。
- `state-*/` — セッション毎に分離した ac プロジェクトルート。
  各シナリオはこの直下に `ac project init` で `.ac/` を作り、
  コンテスト参加状態・ワークスペース・daemon の state.db は
  `state-*/.ac/` 配下に作られる。

画面の再構成は `scripts/tty-evidence/vt100dump.rs` が行う。単一ファイルの
Rust 製ツールで、`run.sh` が `rustc -O` で `<work>/bin/vt100dump` に
ビルドする(AGENTS.md §7 の「新規 .py スクリプト禁止」に従い、
スクラッチの `vt100dump.py` を移植したもの。既存 typescript に対して
旧 Python 実装とバイト一致することを確認済み)。単体で使う場合:

```sh
rustc --edition 2021 -O scripts/tty-evidence/vt100dump.rs -o /tmp/vt100dump
/tmp/vt100dump <typescript> <offsets> <outdir> [rows cols]
```

## シナリオと状態

| グループ | シナリオ | state | fixture | 内容 |
| --- | --- | --- | --- | --- |
| alg | `v2home` | `state-v2home` | abc351 (`scripts/scenarios/fixtures` の複製) | 引数なし `ac` → Help → contest discovery → Practice Join → Home再開 |
| alg | `v2alg` | `state-v2alg` | abc351 (`scripts/scenarios/fixtures` の複製) | TUI v2: Join後再開 → statement/sample → PASS test → analysis画面 → 匿名submit拒否 → copy/editor → problem切替 |
| alg | `alg1` | `state-alg` | abc351 (`scripts/scenarios/fixtures` の複製) | 匿名初回: 参加(practice) → サンプル取得 → エディタ → copy → test(PASS) → 問題 b で失敗解の diff → submit preview → 匿名 send 拒否 → submissions |
| alg | `alg2` | `state-alg`(alg1 の続き) | 同上 | 再起動再開・認証済み (alg2.exp が TUI 内で cookie import) → test → submit → submissions |
| alg | `editor` | `state-alg` | 同上 | `AC_EDITOR=vi` の実エディタ起動/編集/保存/TUI 復帰(編集前後で main.rs を退避・復元) |
| auth | `authimp` | `state-auth` | abc351 | 匿名で contest 参加が auth-required 失敗 → 隠し `ac auth import` CLI で fixture credential を daemon 経由で検証・保存(TUI に cookie 貼付 UI は無い、ADR-0019)→ Status が authenticated を表示 → 自動 retry で join 成功 (#252) |
| adopt | `adopt` | `state-adopt` | abc351 | 既存ワークスペース adopt(長いパス、既知問題の再現) |
| adopt | `adopt2` | `state-adopt2` | abc351 | 同上(プロジェクト内の短い workspace 名、正常系) |
| ahc | `ahc-join` | `state-ahc` | ahc999 (`fixtures/ahc`) | heuristic home → contest → join |
| ahc | `ahc-flow` | `state-ahc` | ahc999 | sessions → hub → `p` toolset prepare(fixture 配信の archive)→ seeds → seed define → experiment define(2 candidates, build=rustc 明示)→ detail → eval → compare → promote → submit preview/send(匿名は拒否)→ submissions |
| ahc | `ahc-submit` | `state-ahc` | ahc999 | TUI 内 cookie import → experiment x1 の submit preview → send → outcome → submissions/detail |
| anon | `anon` | `state-anon` | abc351 | 匿名での参加エントリ(fixture では受理される) |
| badnet | `badnet` | `state-bad` | `fixtures/bad`(manifest 無し) | fixture transport 起動失敗 → gateway unavailable 表示と UI 生存 |
| ana | `anaspec` | `state-alg` | abc351 | spec build を TUI のみで実施(Analysis 画面 `b` → SourceAnalysis 到達)。CLI 事前実行なし (#269) |
| ana | `ana` | `state-alg` | abc351 | spec build 済みの上で解析 run → 実行中スクロール → cancel → 非干渉確認 |
| ana | `ana3` | `state-alg` | abc351 | 同上、run 直後に即 cancel |
| ana | `ana4` | `state-alg` | abc351 (problem b) | problem b の spec build も TUI で実施し、~9万 bounds の巨大レポートがページ取得(#265)で描画されることを確認 |

`alg` group は `v2home` と `v2alg` を実行する。`alg1`/`alg2`/`editor` は旧scenarioの個別再現用であり、現行TUI v2の受入根拠には使わない。

依存関係: `alg2`/`editor`/`anaspec`/`ana`/`ana3`/`ana4` は `alg1` が作った `state-alg` が必要、`ahc-flow`/`ahc-submit` は
`ahc-join` が作った `state-ahc` が必要(toolset prepare と cookie
import は各 exp が TUI 内で行うため CLI 事前実行は不要、#271)、
`ana`/`ana3`/`ana4` は `state-alg` と `AC_CHARON` が必要
(`ana4` の spec は exp 自身が TUI で永続化する)。
spec は `anaspec` が TUI で永続化したものを再利用し、未構築の
場合のみ `run.sh` が `ac analyze spec build a` を CLI で補う。
`anaspec`/`ana4` の spec build は CLI を一切呼ばず TUI の `b` で
永続化する。`anaspec` は spec build のみなので `AC_CHARON` も不要
(#269: AC-18「CLI 予備設定なし」の証跡)。`ana4` の解析 run 自体は
`AC_CHARON` が必要。
`all` はこの順序で全て実行する(`anaspec` を `ana` より先に
走らせ、spec 未構築状態での TUI build を記録する)。

## fixture の構成

- **alg**: `scripts/scenarios/fixtures/` を実行毎に `<work>/fixtures/alg` へ
  複製して使う(committed 側は requests.log 等で汚れない)。
  `submissions_me.html` / `submission_detail.html` は提出ソースに
  依存する動的ページなので、`write_dynamic_fixtures.sh` が
  `solutions/main.rs` の内容から実行毎に再生成する
  (`scripts/scenarios/run.sh` と同じ生成ロジック。これが issue #255 の
  「動的生成部分も再現可能」の要件)。
- **ahc**: `fixtures/ahc/`(ahc999 の manifest + HTML 一式、submit
  系ページを含む)と `fixtures/ahc/batch-tools.zip`(疑似 gen/vis
  ツールのソース zip。task page の `img.atcoder.jp` リンク経由で
  `/ahc999/FixtureTools.zip` として fixture 配信され、TUI の
  `p` toolset prepare が offline で archive を取得・ビルドする、
  #271)。p2-h-slice 検証と
  同じ構成に、AHC 全経路(eval→compare→promote→submit)用の
  `/contests/ahc999/submit`・`/submissions/me`・`status/json`・
  `/submissions/987654` ルートを追加してある。
- **bad**: manifest.json を持たない空ディレクトリ相当。
  `FixtureTransport::open` が失敗し、全リクエストが
  gateway unavailable として表面化する。
- **adopt-ws**: `fixtures/adopt-ws/` は adopt 先として使う既存
  Cargo ワークスペースの雛形(`compete.toml`・`SENTINEL.txt`・
  `a/`・`b/`)。`run.sh` が各プロジェクトルート(`state-adopt` /
  `state-adopt2`)の内側へ複製する。workspace は必ずプロジェクト
  ルート内に置く必要があるため、adopt 対象も `.ac/` の外側の
  プロジェクト配下に作る。

## 解析シナリオ(ana/ana3/ana4)の charon

`ac analyze source` は外部ツール **charon**(LLBC 抽出、ピン止め
0.1.331)を必要とする。リポジトリには含まれないため、利用者が別途
入手して `AC_CHARON=/path/to/charon` を設定する。未設定なら
`run.sh` は ana シナリオをスキップする(他シナリオは実行される)。

llbc キャッシュはプロジェクトの `.ac/cache/llbc` に置かれる。
`TTY_EVIDENCE_WORK` の既定はリポジトリ配下だが、プロジェクトルートは
`state-*/` であり cargo workspace ではない。過去の cargo workspace
混入問題は #254 の manifest 分離で解消済みのため、cache を外部へ
symlink する回避策は使わない。恒久的にリポジトリ外で回したい場合は
`TTY_EVIDENCE_WORK` をリポジトリ外(例 `/tmp/ac-tty-evidence`)に
向ける。

`RUST_MIN_STACK` は debug ビルドのデーモンのスタック
オーバーフロー既知問題(issue #232)への回避であり、ana スクリプトは
設定しない。リリースビルドでは不要(検証記録
`docs/verification/release-0-3-0-candidate-v2.md` 参照)。debug
バイナリで ana を回す場合は利用者側で
`RUST_MIN_STACK=67108864` を付けること。

## 実サイト匿名モード(TTY_REAL=1)

実 atcoder.jp に対する匿名エントリの証跡を取りたい場合(手動・
ネットワーク必須):

```sh
TTY_REAL=1 scripts/tty-evidence/run.sh anon
TTY_REAL=1 scripts/tty-evidence/run.sh realpractice
```

- fixture transport は一切使われず、実サイトへ GET/POST が飛ぶ。
- `anon`: 参加設定の巡回と join 試行まで(匿名では公式エントリに
  認証が必要なことの人間境界の証跡)。
- `realpractice`(Issue #276): 終了済みコンテスト `abc480` を
  slug 指定で開き、practice join(登録 POST を送らない)→
  全問題の公式サンプル永続化 → 問題文閲覧 → ローカル test
  までを TUI 内で完走する。認証・提出系は一切扱わない。
- 認証情報・提出は一切扱わない。送信系シナリオは TTY_REAL では
  実行できない(run.sh が拒否する)。

## コミット済みサンプル(scripts/tty-evidence/samples/)

`samples/` には代表シナリオの再構成画面を数点だけ収録している。
パスは `<repo>`/`<work>`/`<adopt-ws>` に正規化済み。全量の証跡は
実行毎に `<work>/out/` へ生成される(git-ignored)。

## 既知の制限・注意

- expect のキー送信は固定 wait ベースのため、マシンの速さで画面遷移が
  ずれ得る。再実行で一部スクリーンショットの内容が変わる可能性はある
  (記録ポイント名と大まかな遷移は安定)。
- `adopt`(長パス)は証跡当時に「adopt パスが確定画面に反映されない」
  既知問題を再現するためのバリアント。`adopt2`(短パス)が正常系。
  詳細は release-0-3-0-candidate.md §5.1。
- スクラッチ版の `ahc1.exp`〜`ahc3.exp` は、ハーネスでは
  `ahc-join.exp`(参加フロー)+ `ahc-flow.exp`(seeds/experiment 定義と
  detail)に再構成した。toolset prepare を CLI で挟む都合上、
  スクラッチの ahc2/ahc3 の境界とは厳密には一致しない。
  `ana.exp` の記録名はスクラッチ版の `ana2-*` を `ana-*` に修正した。
- CI には組み込まない(手動検証手順。Issue #255 の非目標)。

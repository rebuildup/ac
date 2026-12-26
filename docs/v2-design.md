# atc v2 設計正本

Issue: #590(親)/ #592 / #593 / #594 / #595 / #596 / #598
Status: 現行仕様(2026-12-20、#598 で M0 記録から実装済み契約へ同期)

本書は v2 の設計・運用の正本である。M0(2026-12-19 確定)の設計基盤を
保ちつつ、#592(TUI/デュアルパス基盤)、#594(コンテスト切替・
Watch-Join・Diff)、#593(Profile/レート/ブラウザ導線)、#595(配布・
Windows 対応)、#596(配布版識別)の決定と実コードを反映する。
正本間で矛盾が残る場合は、後の日付の決定記録(Issue)が優先し、
差分は具体的 finding として Issue に起票する。黙ってコード差を
追認しない。

## 1. 目的と非目標

目的は一つだけである: 競技者が `mise` 等でプロジェクトローカルに導入し、
macOS / Windows の双方で、迷わず「ログイン → 問題準備 → テスト → 提出」を
完走できる道具を、最小・単純・一貫した構造で作る。

非目標(少なくとも v2.0.0 安定版までは実装しない):

- Charon 静的解析、AHC 実験管理、対話リプレイ(§7)
- 旧 v0.5.0 とのデータ・コマンド・レイアウト互換
- ブラウザ拡張のストア公開、OAuth、パスワード/CAPTCHA の代理処理

TUI は非目標ではない。CLI と対等な操作経路として実装済みであり、
契約は §8 に定める。

## 2. v0.5.0 の敗因と構造的再発防止

| v0.5.0 の敗因(実測) | v2 での構造的排除 |
| --- | --- |
| `daemon.rs` 550 KB + UDS IPC + 常駐プロセス | 常駐デーモンを廃止。loopback bridge はコマンド実行中だけ存在する in-process サーバ(§6)。TUI の並列ジョブもプロセス内スレッド + `.atc/` ファイル契約で、daemon/IPC を持たない(§8) |
| `cli.rs` 7,520 行 / 18 enum、`tui/interaction.rs` 279 KB、TUI 計 778 KB | CLI は 9 コマンド・単一 enum。1 ファイル 500 行上限を CI で強制(§10)。TUI は責務ごとのモジュール分割(`tui/{layout,theme,input,worker,overlays,widgets,render,state}`)で同上限を守る(§8) |
| 旧階層 CLI と新 CLI、`PerProblem`/`SinglePackage` の二重レイアウト併存 | コマンド体系 1 系統・ワークスペース構造 1 種類のみ。旧経路・互換層・移行コードを持たない(§4, §5, §10) |
| Charon 8 クレート等の過剰インフラがコアを密結合 | 拡張はコアと完全分離し、別パッケージ/別リポジトリとしてのみ扱う(§7) |
| `docs/verification/` 565 ファイルの自動証跡、実機未検証 | 完了状態を独立に記録し、人間実機受入を合格扱いしない。自動証跡の量産を禁止(§10) |
| 内部 ID・UNIX 時刻・未設定機能警告・Chrome 決め打ちの UX 露出 | CLI 出力契約を「結果・失敗箇所・次の一手」に限定(§4)。ブラウザ未検出時は URL を明示し既定ブラウザ以外へ無断フォールバックしない(§6) |
| タブ切替型ランチャー / 読み取り専用 TUI への振り子 | Solve 1 画面の常駐ダッシュボード + オーバーレイ操作。CLI/TUI は同一 `commands::*` コアと `.atc/` 状態を共有する双方向対等経路(§8) |

これらは「気をつける」ではなく、存在しない構造(デーモン、互換層、
複数レイアウト、複数クレート、常駐監視プロセス)として排除する。

## 3. クレート・ワークスペース構成

- **single-package**: ルート `Cargo.toml` は `[workspace]` を持たない
  単一 `[package]`(crates.io package 名 `atcoder-cli`、bin 名 `atc`)。
  `members = ["crates/*"]` 型のマルチクレート構成は採用しない。
  crates.io package 名は v0.5.x の `atcoder-cli` を継続する
  (`cargo install atcoder-cli` が `atc` バイナリを入れる)。裸の
  `atc` crate 名は第三者所有であり、本プロジェクトの配布名では
  ない(§9、#785)。
- クレート数は **1**。機能は `src/` 配下のモジュール分割で表現する。
  現行のモジュール境界(実コード準拠):

  ```text
  src/
    main.rs            # エントリのみ(引数解釈・dispatch・exit code)
    cli.rs             # clap 定義(9 コマンド + global --json)
    commands/          # init/doctor/login/extension/logout/join/get/test/submit
    atcoder.rs         # AtCoder ページ取得・提出・結果 polling
    parse/             # problem/site/submit の HTML・JSON 解析
    http/              # ureq ラッパ・cookie jar・応答分類
    state/             # .atc/ 読み書き(credentials/lock/atomic)
    activity/          # activities/<pid>-<seq>.json + results/<contest>/<task>.json
    cache/             # .atc/cache/ TTL キャッシュ(contests/diffs/history/submissions)
    config.rs          # .atc/config.json スキーマ
    bridge.rs          # loopback bridge(コマンド寿命のみ)
    browser.rs         # 既定ブラウザ検出・起動
    rating/            # オフライン レート計算・history/json 型
    tui/               # 双方向 TUI(§8)
    ui.rs              # CLI 人間向け出力整形
    workspace/         # collection/contest/問題の scope・path 導出・
                       #   manifest 管理・問題 materialize(§5)
    resources/         # 同梱 Chrome MV3 拡張(include_str!/include_bytes!)
  ```

- 依存クレートは必要最小限とし、追加は「なぜ std/既存依存で不足か」を
  PR に明記する。現行依存: `clap`(derive)、`serde`/`serde_json`、
  `scraper`、`ureq`(同期 HTTP)、`getrandom`、`ratatui` + `crossterm`
  (TUI のみ)、dev-dependency に `tempfile`。
- HTTP は**同期クライアント(`ureq`)のみ**。`reqwest`+`tokio` のような
  非同期ランタイム、常駐 daemon、UDS/名前付きパイプ IPC は導入しない。
  bridge の loopback サーバも同期・最小実装とする(§6)。
- `unsafe_code` は crate レベルで forbid。clippy pedantic を warn で
  有効化している。
- 拡張(静的解析・AHC 等)を将来載せる場合も、まず**別リポジトリまたは
  別パッケージ**とし、single-package ワークスペースへのメンバー追加は
  オーナー承認を要する設計変更とする(§7)。

## 4. CLI コマンド仕様(単一系統)

人間向け既定出力は「結果・失敗箇所・次の一手」の 3 要素に限定する。
内部セッション ID・UNIX 時刻・未設定機能の警告を出さない。
全コマンドに global `--json` を用意する(人間既定はテキスト)。
サブコマンドなしの `atc` は TTY 上で TUI(§8)を起動し、非 TTY では
help を表示する。

| コマンド | 役割 | 主な出力/次の一手 |
| --- | --- | --- |
| `atc init [dir]` | collection/contest の atc 状態初期化 | `.atc/`(config/credentials/activities/results/cache/locks)のみ生成。`Cargo.toml`・`src/`・`cases/` は作らない。祖先に `.atc/` があれば拒否。次は `atc join` と案内 |
| `atc doctor` | 環境診断 | 実行中バイナリのフルパスと PATH 上の解決結果、同名 `atc*` 実行ファイルの競合(PATHEXT sibling を含む)、ブラウザ検出、`.atc/` 書込可否、拡張状態、競技用 Rust/Cargo の要求版・実測版を一覧 |
| `atc login [--show-pairing-url]` | AtCoder ログイン | ブラウザーを開いて操作を待つ。手動ペアリング URL は明示オプション時のみ表示し、活動記録には保存しない。完了時はアカウント名を表示 |
| `atc extension` | 拡張 export | 同梱 MV3 拡張を `.atc/browser-extension/` へ書き出しパスを表示。login・ネットワーク不要。`atc login` と同一の export 処理。`--json` は `{path, files}` |
| `atc logout` | 資格情報破棄 | 削除した credential の種別のみ表示 |
| `atc join <target>` | 問題準備 | target はコンテスト ID(`abc350`)・問題参照(`abc350_a`)・task URL・問題 URL。collection cwd で実行し `<root>/<contest>/` の独立パッケージを生成/更新(§5)。コンテスト指定で配下全問題を一括準備。終了済みコンテストは `/register` POST を投げず practice として扱う(§5)。次は `atc test` と案内 |
| `atc get [problem]` | 再取得 | `cases/` サンプルと `problem.json` 制約の更新。`src/<label>.rs`・ユーザーケースは保持。差分があれば変更ファイル一覧 |
| `atc test [problem] [--case N] [--timeout SEC] [--verbose\|--list]` | ローカルテスト | ファイル名つきの判定一覧と全失敗の入力・期待出力・stdout・stderr・再実行コマンド。単独ケースまたは `--verbose` は成功分も表示し、`--list` は実行・結果更新なしで入出力を表示。contest project 内で `cargo build --bin <label>`。既定 timeout 30 秒 |
| `atc test [problem] --prepare [--dependencies-only]` | 競技前のビルド準備 | 選択した 1 問題をテストと同じ Cargo 設定でビルド。依存のみを指定した collection では選択済み Rust 環境から生成した一時パッケージをビルド。問題指定時とコンテスト内では `cargo fetch` を実行 |
| `atc submit [problem] [--language PATTERN]` | 提出と結果確認 | `src/<label>.rs` を提出 → Turnstile が必要なら未送信で停止し公式フォームを案内 → 判定結果(AC/WA/…と実行時間)と結果ページ URL を表示。`--language` 省略時は `.atc/config.json` の `language`、既定 `rust` |

- `atc submit` の提出 ID 特定契約(#768): baseline 取得 → POST →
  新規行の特定を `(contest, task)` 単位の OS advisory lock
  (`.atc/submit/<contest>-<task>.lock`)で直列化し、CLI/TUI の
  同時実行でも baseline→POST→ID 確定が交錯しないようにする
  (判定ポーリングは lock 区間外)。baseline は
  POST 直前に取り、`submissions/me` の表欠落・行破損・未認証は
  「0 件」と区別して POST 前に fail closed する。ID は
  「baseline に無い ID かつ task リンク一致」の行のみを候補とし、
  task 不明行や一覧の並び順は証拠にしない。各候補は公式行
  メタデータ(言語・コードサイズ)と照合し、提示された値が
  矛盾する行は除外、一致する値を 1 つ以上持つ行のみを
  裏付けありとする。裏付けありの一貫候補がちょうど 1 件の
  ときだけ ID を確定する。複数の一貫候補やメタデータを
  持たない候補は ambiguous として即座に失敗し、全候補が
  矛盾する場合(自投稿の反映遅延の可能性)は poll を継続する。
  証明できない場合は公式 `submissions/me` URL を案内して
  成功報告・結果記録・再 POST を行わない。
  この特定は `submissions/me` の公式メタデータに基づく推定で
  あり因果証明ではない。公式一覧に「この POST が作った」直接
  ID は存在せず、同一 task・言語・サイズの外部提出(ブラウザ等、
  per-task lock の対象外)は区別できない。この限界を利用者向け
  エラーメッセージにも明示する。
- 提出前に公式フォームで対象タスクを照合し、版付きの Rust とその
  言語 ID を一意に確定する。CLI は対象・ソース・言語を表示して進み、
  TUI は確認した対象・ソース・言語に固定する。送信直前にソースを
  再確認し、確認済みのソースや言語 ID が変わった場合は未送信で停止する。
  公式フォームの言語とローカルの実効ツールチェーンの一致は別の確認事項。
- 提出前のローカルテスト判定は、現行ソースと全ケースの内容が
  実行前後で一致する全件 PASS の記録を使う。同一内容の一部再実行が
  PASS なら直前の全件 PASS の根拠を保持する。失敗、内容変更、部分検証、
  根拠の無い旧形式を区別し、`submit_require_pass` は既存どおり警告のみ。
- 設定ファイルは `.atc/config.json`(§5)。CLI フラグが常に優先。
  環境変数は診断用に限定し、通常経路の挙動を変えない。
- 終了コード: 0=成功、1=ユーザ修正可能な失敗、2=環境/内部エラー。
  エラーは「何が失敗したか・なぜ・次に何をすればよいか」を 1-3 行で出す。
- deprecated alias・旧コマンド体系・互換フラグは存在しない(§10-1)。

## 5. ワークスペース構造(collection + 独立 contest project)

ユーザーの競プロ作業は **collection root**(任意のユーザー所有
ディレクトリ)と、その配下の **contest project**(1 コンテスト =
1 独立 Rust パッケージ)で構成する。collection 自体に
`Cargo.toml`・Cargo workspace・`src/`・`cases/` を要求も生成もしない。
旧「全コンテストを 1 パッケージに集約する single-package
ワークスペース」は廃止した(#774。旧レイアウトの併存・読み込み・
移行コードは存在しない)。

```text
atcoder/                    # user-owned collection root
  mise.toml                 # optional: ユーザー任意の tool pin
  .atc/                      # optional: atc ローカル設定/セッション/
                            #   キャッシュ/ランタイム状態のみ
  abc350/                   # contest project(独立パッケージ)
    Cargo.toml              # [package] + 明示 [[bin]] + ユーザー依存
    Cargo.lock              # 通常の Cargo 生成 lock
    .gitignore              # /target 等
    src/
      a.rs                  # 問題 a の解答ソース([[bin]] path)
      b.rs
    cases/                  # 問題ケース + 公式メタデータの集合
      a/
        sample_1.in / .out   # + ユーザー追加ケース
        problem.json        # 公式 task 識別・制約の最小メタデータ
      b/
        ...
  abc351/
    Cargo.toml
    src/a.rs
    cases/a/
    ...
```

### 5.1 contest project の契約

- `<collection>/<contest>/` は**独自の `[package]` を持つ standalone
  Rust パッケージ**であり、祖先の Cargo workspace に所属しない。
  生成マニフェストはルートパッケージとして `[workspace]` テーブルを
  持ち、祖先 workspace への吸収・設定継承を防ぐ。`src/lib.rs` 等の
  ダミーは置かない。
- 問題の解答ソースは Cargo 標準の `src/<label>.rs` に置き、
  `Cargo.toml` に `[[bin]] name = "<label>", path = "src/<label>.rs"`
  を明示する。ケースと公式メタデータは `cases/<label>/`(`sample_N.*`
  + ユーザー追加ケース + `problem.json`)に集約する。問題 1 件が
  `src/` と `cases/` の 2 箇所に現れるのはこの対応だけであり、
  それ以外の atc 固有ディレクトリは作らない。
- `cargo build --bin a`・`cargo run --bin a`・rust-analyzer が
  atc なしでそのまま動く。atc 固有のビルド設定・依存・runner は
  生成しない。
- atc はマニフェストを**冪等に更新**する: 不足する `[[bin]]` のみ
  追加し、ユーザーの依存・コメント・設定・独自ターゲットを保持
  する。同名 bin の path 衝突・解釈不能な TOML・Cargo の予約名
  (`main`/`lib`)・`src/bin/<label>.rs` 等の autodiscovery 衝突は
  明確に失敗し、改名や推測で回避しない。ユーザーが bin を改名
  しても、`path = "src/<label>.rs"` からターゲットを逆引きして
  `atc test`/`atc submit` は動く。`path` を省略した name-only の
  `[[bin]]` も Cargo と同じ推論(`src/bin/<name>.rs`、
  `src/bin/<name>/main.rs`、package 名一致時の `src/main.rs` の
  うち一意に存在するもの)で実ソースを解決し、有効なユーザー
  ターゲットはそのまま保持する。推論不能・曖昧な場合は
  fail-closed とする(atc が生成する `[[bin]]` は常に `path` を
  持つ)。
- 問題ディレクトリ名(label)はコンテスト公式の問題識別子
  (tasks 表の問題列、例: `A`→`a`)を正規化したもの。task ID の
  末尾を機械的に切るのではなく、取得した公式識別子を使う。
  正規化は小文字化 + `[a-z0-9-]` 以外を `-` へ畳み込み、前後の
  `-` を除去する。空・過長・同一コンテスト内衝突はサイレントな
  別名化をせず join を失敗させる。
- `problem.json` は問題の移植可能な公式識別と制約のみを持つ:
  `{contest, task, url, time_limit, memory_limit, score, samples}`。
  文面スナップショット(`problem.md`)は持たない — 文面・editorial
  はブラウザが正本(§8.5)であり、atc はローカルに重複した問題文を
  要求しない。`src/<label>.rs`・ユーザーケース・マニフェストは atc の
  管理対象外であり、`atc get` は `cases/<label>/` のサンプルと
  `problem.json` の制約だけを更新し `src/<label>.rs` に触れない。
- 問題 identity は `(contest, task)` の複合であり、大域 slug では
  ない。`abc350/a` と `abc351/a` は別問題として共存し、`a-2`
  のような連番リネームは存在しない。
- `problem.json` の公式識別は検証済みでなければ `ProblemRef` に
  ならない: `contest`/`task` は安全な単一パス要素(ASCII 英数と
  `_`/`-`、長さ上限あり)で、`url` は `(contest, task)` から導かれる
  正規 URL と一致しなければならない。検証に落ちた metadata は
  derived state の走査では読み飛ばし(`atc join`/`atc get` が修復)、
  scope 解決では黙って上位 scope へ拡大せずエラーにする。
  symlink 化された contest/問題エントリはワークスペース内容と
  みなさず、読み書きの対象にしない。
- manifest の `[[bin]]` 管理は実 TOML パーサ(`toml_edit`)で行い、
  コメント・inline table・引用符・ユーザーの任意テーブルを
  保持する。パース不能な TOML は推測走査せず失敗とする。
  `path = "src/<label>.rs"` からの逆引きは一意一致のみ有効で、
  重複・不在は fail-closed(`atc test`/`atc submit` は label 名への
  フォールバックをしない)。
- `atc join` は書き込み前に全 item の衝突(ラベル重複・大小文字
  畳み込み・別 task を名乗る既存ケースディレクトリ・symlink・
  manifest 衝突)を検証し、いずれかが失敗すればワークスペースを
  一切変更しない。`src/<label>.rs` が実在するときだけ `[[bin]]` を
  登録し、statement-only 問題や削除済み解答に壊れたターゲットを
  残さない。
  join は `sample_N.*` を削除しない — 余剰サンプルの刈り込みは
  `atc get` のみが行う。

### 5.2 atc 非依存の保証

- 生成される Rust コードは atc を import しない。symlink・グローバル
  登録・collection への参照を含まない。
- contest ディレクトリは `.atc/`・collection・atc バイナリなしで
  そのままコピー/移動でき、編集・`cargo build`・`cargo run`・
  サンプル手動流し・ブラウザ submit が成立する。atc が再び使う
  場合は contest 内に独自の `.atc/` を持つ project-local 状態を
  明示操作(`atc init`)で初期化する(adoption は明示のみ、上書き
  しない)。collection の資格情報を contest コピーへ要求・複製
  しない。
- atc は利便であり前提ではない。ユーザーは atc なしで init・編集・
  手動実行・手動 submit ができる。エディタ固有の設定やグローバル
  install を強制しない。

### 5.3 scope と selector

cwd から操作対象を一意に解決する。境界は「`.atc/` を持つ最も近い
祖先」(atc root = collection または standalone contest)と、その
配下の contest package(Cargo.toml + `problem.json` を持つ問題
ディレクトリを 1 つ以上含むディレクトリ)で決まる。

- collection cwd: `atc join abc350` が `abc350/` を生成。
  `atc join abc351_a` はそのコンテストと選択問題のみ作成/更新。
  問題指定は `abc350/a`(contest/label)・`abc350/src/a.rs`
  (ソースパス)または公式 task ID(`abc350_a`)で一意に解決する。
- contest cwd(`abc350/` 内): `atc test a`・`atc submit a` はその
  コンテスト内でのみ解決する。裸の `atc test`/`atc get` はその
  コンテスト全問題、`atc submit` は問題が 1 つのときのみ自動解決。
  `src/a.rs` も同スコープ内の selector として解決する。
- problem cwd(`abc350/cases/a/` 内): `atc test`/`atc submit` はその
  問題。selector を付けた場合は属するコンテスト内で解決する。
- 一意に定まらない対象(複数コンテストに同名 label 等)は推測せず
  ambiguous エラーで候補を列挙する。submit は特に対象を推測しない。
  selector は `src/<label>.rs`・`<contest>/src/<label>.rs`(ソース
  パス、大小文字非区別)・`contest/label`(dir 形式)・`contest/task`
  (公式 identity key、改名済み standalone package も解決)・公式
  task ID・contest 名・裸 label の順で解決する。
- CLI と TUI は同一の scope resolver を共有し、TUI 独自の
  フォールバック・別名規則を持たない。TUI のジョブ selector と
  結果キーは `contest/task` の複合 identity を使い、裸 label や
  task ID 単体で別コンテストへ誤爆しない。TUI 起動時の初期選択は
  cwd の scope 解決結果に一致させる(problem/contest scope では
  その対象を pin、collection では auto-follow を維持)。

### 5.4 `.atc/`(atc root 直下のローカル状態)

collection root または standalone contest の `.atc/` にのみ存在し、
contest project・問題ディレクトリには置かない。中身は atc の
補助状態のみで、ソース・ケース・識別の正本ではない(正本は
contest project のファイル群から再構成できる)。

```text
.atc/
  config.json         # 設定(チーム共有のため gitignore しない)
  template.rs         # 新規解答の Rust 雛形(チーム共有のため gitignore しない)
  rust.toml           # 競技用 Rust の利用者設定
  bridge.json         # loopback bridge の port/service token(0600)
  credentials/
    session.json      # REVEL_SESSION 等(0600)
  activities/         # <pid>-<seq>.json: 実行中ジョブ 1 件 = 1 ファイル
  results/            # <contest>/<task>.json: test/submit 最新結果
  submit/             # <contest>-<task>.lock: submit 直列化ロック
  cache/              # contests/diffs/history_*/submissions_* (TTL、gitignore)
  workspace.lock      # contest project 更新の直列化ロック
  .gitignore          # 上記 runtime の除外
```

- `state.json`・グローバル問題 registry は**廃止**。join 済み問題・
  index は contest project と `problem.json` の走査から再構成する
  derived state であり、`.atc/` が欠損・破損してもソースとケースは
  ネイティブツールから常に利用できる。
- `.atc/.gitignore` は `credentials/` `bridge.json` `activities/`
  `results/` `cache/` `workspace.lock` `submit/` を除外する。
  `config.json`、`template.rs`、`rust.toml` は Git で共有できる。
- `activities/<pid>-<seq>.json`・`results/<contest>/<task>.json`・
  submit ロックは `(contest, task)` の複合 identity でキー付けし、
  同名 label を持つ別コンテストと衝突しない(ファイル名は公式
  ID 由来の安全な文字種のみ、危険文字は拒否)。
- `cache/` は外部データのローカルファースト TTL キャッシュ
  (stale-while-revalidate、全 fetch 5 秒 timeout、atomic write、
  失敗時は stale/空へ静かに退化):
  - `contests.json` — `atcoder.jp/contests/` 一覧(TTL 10 分)
  - `diffs.json` — `task_id -> difficulty` 圧縮マップ(TTL 7 日)
  - `history_<handle>.json` — `users/<handle>/history/json`(TTL 6 時間)
  - `submissions_<handle>.json` — 直近 30 日・最新 50 件(TTL 2 分)
- レイアウトはこの 1 種類のみ。旧 flat-slug 配置・単一パッケージ
  配置の切替、旧レイアウトの読み込み・移行コードは存在しない。

### 5.5 join / get の契約

- `atc init [dir]` は collection(または standalone contest)直下に
  `.atc/` を生成する。`Cargo.toml`・`src/`・`cases/` は生成しない。
  祖先に `.atc/` がある場合は既存 workspace 内とみなし拒否する。
  既定の `.atc/template.rs` は欠落時だけ配置するため、既存 workspace
  のルートでも `atc init` を再実行して追加できる。
- `atc join <target>` は contest package を `<root>/<contest>/` に
  生成/更新する。全問題 join は tasks 表の公式識別子で label を
  決め、問題ごとに `src/<label>.rs`(解答雛形)と
  `cases/<label>/`(`sample_N.*` + `problem.json`)と `[[bin]]` を
  作る。単一問題 join はそのコンテスト package と選択問題のみを
  作る/更新する。task はコンテスト公式 task 表に列挙されている
  ものに限り、表に無い task ID は推測で文面を取りに行かず明示的に
  失敗する。既存の `src/<label>.rs`・ユーザーケース・マニフェスト
  内容は上書きしない。
- CLI の全問題・単問 join と TUI の join・Watch-Join は同一経路で、
  書き込み前に workspace の `.atc/template.rs` を一度読み込む。
  新規解答にその UTF-8 の内容をそのまま複製する。欠落時は組込みの
  既定値を使い、読み取り不能・不正 UTF-8・非通常ファイル・リンクは
  コンテストの書き込み前にエラーにする。
  `nvim .atc/template.rs` → `atc join abc350` → `nvim abc350/src/a.rs`
  の順で新しい解答に反映できる。空ファイルを含む既存解答を保持し、
  生成後は contest 単体で Cargo を実行できる(§5.2)。
- 新規コンテストは [公式 Rust 環境](rust-environment.md) を解決し、
  `rust-toolchain.toml`、`Cargo.toml`、`Cargo.lock`、`.cargo/config.toml` を
  揃える。公式検証結果は `.atc/cache/rust-environment.json` に置き、
  明示設定は `.atc/rust.toml` に置く。既存コンテストの Rust 環境は、
  生成記録と一致する場合に限り、CLI・TUI 共通の差分確認と明示適用で更新できる。
  解答と `[[bin]]` は保持する。
- collection の明示的な依存準備は、選択済み依存と lock を持つ
  独立した一時 Cargo package を atc が生成してビルドする。Cargo の
  出力先が既定の場合、準備成功以降の `atc test` と準備は collection の
  `.atc/cache/dependency-target/` を共有する。明示的な Cargo 出力先を
  優先し、Cargo の artifact freshness をテスト結果に記録する。
  同じ collection 内で bin 名・プロファイルが一致する atc 実行は、
  ビルドから全ケースの終了まで排他する。各コンテストの Cargo 操作は
  独立したまま維持する。
- contest package は単一コンテストの容器である。既に他コンテスト
  の問題を保持する package への join、同一 `(contest, task)` を
  別 label ディレクトリが既に claim している状態での join は、
  曖昧な併存を作らず失敗する。package 内の問題ディレクトリは
  走査時に `(contest, task)` identity を再検証し、重複 claim は
  collection 全体で拒否する(`list_all_problems` は derived index
  であり、collision を directory 順で dedup しない)。
- identity index は 1 つだけ存在する: scope 解決・selector・join
  の claim 検査は全て同じ collection 全体の検証済み index
  (`list_all_problems`)を共有し、collection 内のいかなる 2 つの
  解答も `results/`・submit lock のキーを共有しない(コレクション
  外のコピーは対象外)。join の claim 照合はこの index に対して
  行い、ローカル走査で見落とす他 package の claimant を必ず検出
  する。
- コンテストが**終了済み**の場合、`atc join` は参加登録
  (`/register` への POST)を一切行わず、practice 相当として文面・
  ケース取得だけを行う。開いているコンテストに限り登録フローを
  実行し、登録済みかどうかは事前に確認する。
- `atc get [problem]` は `cases/<label>/` のサンプルと
  `problem.json` の制約・サンプル数を更新する。`src/<label>.rs` と
  ユーザー追加ケースは保持し、サンプル数が減った場合のみ余剰
  `sample_N.*` を除去する。
- 状態は JSON + atomic rename で保存する。SQLite は導入しない
  (現規模で必要性が証明されていない)。
- `bridge.json` の port は初回に乱数決定して永続化し、bind 失敗時のみ
  ephemeral port へ退避してファイルを更新する(§6)。

### 5.6 write boundary(リンク拒否)

atc が導出する全ての書き込み・削除パスは、リンク(symlink/junction)
を**解決せず拒否**する。対象は contest ディレクトリ・問題
ディレクトリ・`cases/`・`.atc/` 配下の runtime エントリ
(config/credentials/locks/results/cache/activities/extension
export)の全構成要素であり、`.atc/` への書き込みは atc root を
boundary として `check_state_path` が各構成要素を検査する。
検査対象パスが boundary の外にある場合は暗黙に通さず明示的に
失敗する(fail-closed)。Windows では junction を含む全ての
reparse point をリンクとして扱う。symlink 化された
`.atc/results` 等へ結果や資格情報を書き込むことはない。sweep 系の
削除(`activities/`・tmp orphan)もリンク先へ降りず、リンクされた
要素はスキップする。

この検査は atc が各書き込みパスを導出する時点で行われるため、
既存の仕込まれたリンクは必ず拒否される。一方で check と write の
間に同一ユーザの別プロセスが real directory を link へ差し替える
TOCTOU 窓は閉じない — atc は単一ユーザのローカルツールであり、
敵対的な同時実行プロセスは防御対象外とする(§5.1 の走査側と同じ
前提)。

読み取り・実行経路にも同じ境界を適用する。`ProblemRef::
verify_files` は package・manifest・`cases/`・`problem.json`・
case file・`src/`・`src/<label>.rs` の既存リンクを拒否し、
submit では `Client` 生成前、test では cargo 起動前、TUI の
詳細表示でも case file の preview 前に失敗する — 外部ファイルが
POST body や実行入力に紛れ込むことはない。`problem.json` が
リンク・破損・不正な problem scope は上位 scope へ拡大せず
エラーになる(§5.3)。

旧 flat レイアウト(`.atc/state.json` + root `Cargo.toml` +
`src/bin`/`cases` の痕跡)を持つ root は legacy として検出し、
join 等の新レイアウト生成コマンドは**移行も混在もせず拒否**する。
拒否は共有エントリ `join_target` の先頭で行い、activity 記録・
default config 生成・ネットワークアクセスのいずれの副作用よりも
先に失敗する(commit 側でも lock 下で再検査する)。既存バイトは
一切変更しない。ユーザーは新しい collection ディレクトリで
`atc init` からやり直す(§5.4)。

置き換えられた v2.0.0 の問題レイアウト(package 直下の
`<label>/main.rs` + `<label>/cases/` + `<label>/problem.json`)を
持つ contest package も同じく**検出のみで拒否**する。新旧
レイアウトの混在は認めず、一覧走査・selector 解決・join の
いずれの経路でも同じ拒否エラーになる。package を削除して
`atc join` をやり直す方法は解答・自作ケースを失うため推奨
しない。移行はバックアップを取った上で手動で行う:各問題に
ついて `<label>/main.rs` を `src/<label>.rs` へ、
`<label>/cases/` の内容を `cases/<label>/` へ、
`<label>/problem.json` を `cases/<label>/problem.json` へ移し、
manifest の `[[bin]]` `path` を `src/<label>.rs` に更新する。

## 6. macOS / Windows 共通設計

### 常駐デーモンの廃止

- UDS・名前付きパイプ・バックグラウンド常駐プロセスを一切使わない。
  すべてのコマンドは起動 → 処理 → 終了の stateless 実行。
### ログイン / Turnstile の最小境界

配送契約は ADR-0016/0018/0020 を継承し、配送経路は first-party
Manifest V3 拡張を通常経路、Tampermonkey userscript を上級 fallback
とする。atc は password・CAPTCHA・Turnstile token を受け取らず、
ブラウザ認証を代理しない。

- `atc login`: bridge を起動し、`.atc/bridge.json` に port と
  service token を保存。pairing fragment
  `atc-login=<port>.<token>.<expiresAt>` 付きの AtCoder ログイン URL を
  既定ブラウザで開く。URL の表示は `atc login --show-pairing-url` の
  テキスト出力時に限る。ブラウザが開かない場合はこのコマンドを再実行し、
  表示された URL を手動で開くよう案内する。拡張は `chrome.storage.session`
  の pairing で `REVEL_SESSION` を bridge(`/auth/import`)へ POST し、
  atc はそれを HTTP クライアントへ取り込んで AtCoder `/settings` で
  verify してから `.atc/credentials/` に保存する。
- `atc submit`: 公式フォームが Turnstile を要求する場合は POST 前に
  未送信として停止する。対象問題の公式ページで利用者が認証し、タスク、
  Rust の選択、ローカルソースとの一致を確認して明示提出する。
  復旧案内は秘密を含まない。POST 後に受付結果が判明しない場合は、
  公式の自分の提出一覧を案内し、再送しない。
- **表示してよい秘密と表示してはいけない秘密の境界**: 表示を許すのは
  loopback 限定・期限付きの pairing URL(fragment)だけである。
  一方、`REVEL_SESSION` 等の永続 credential、cookie 値、
  `.atc/bridge.json`・`.atc/credentials/` の内容は argv・stdout・
  stderr・ログ・TUI・リポジトリのいずれにも出さない。
  bridge は loopback bind・body size 上限・Host 検査・CORS origin
  制限を行う。
- **拡張機能側の視覚的ステータス**: 常時の状態面は toolbar
  badge と action popup(セッション連携・実行状態連携・
  module 有効数・設定への導線)に置く。bridge の認証操作
  (session import)の進行は操作を始めた
  counterpart タブの toolbar badge で示し、ページへ常設の
  待機表示は置かない。AtCoder ページ上の atc 実行状態は
  `run-status` module のコンパクト chip(タスクページは題名
  セル内、タスク一覧は問題行)として、bridge に live な
  project が存在する間だけ描画する。「待機」「未連携」を
  ページへ常設しない。atc 側の CLI/TUI 出力だけに状態を
  依存させない。
- **MV3 Service Worker スリープ対策**: `http://127.0.0.1:<port>` への
  `fetch` は `host_permissions` が効く **Service Worker
  (`background.js`)** が担う(content script からのクロスオリジン
  `fetch` は CORS / Mixed Content / Private Network Access 制約で
  ブロックされるため使わない)。スリープ中の Service Worker を
  即時起床させるため、`atcoder.jp` 上の content script が URL
  フラグメントまたはページイベントを受け取った瞬間に
  `chrome.runtime.sendMessage` を送る。

### ブラウザ向け状態 projection(#860)

拡張が CLI/TUI の実行状態を表示するための読み取り専用契約。
`.atc/activities/`・`.atc/results/` が唯一の SSOT であり、
ブラウザ側に独自の状態を書き込む経路は作らない。

- **提供経路**: 既存の loopback bridge に `GET /state` を追加する。
  認証は service token とは別の read-only `state_token`
  (`bridge.json` に併記、同じく bridge 再起動を跨いで再利用)
  で、`GET /state` は state token または service token を
  受け、`/auth/*` は service token のみを要求する
  (state-view credential 単独では auth route に届かない)。
  応答は whitelist 投影
  (`activity::projection`)で、`project.id`(workspace root の
  canonical path への FNV-1a/64、不透明・安定)、
  `generated_at_ms`、`activities[]`(kind/problem/phase/active/
  live/source/route/notice/error + 各 timestamp)、`results[]`
  (contest/task/test 集計/submits)のみを含む。自由記述フィールドは
  workspace root・home directory を `~` に redact する。
  `CaseResult` の `cmd`/`expected`/`actual`/`stderr`・cookie・
  credential・token・ローカル絶対パスは投影に含めない。
- **lifecycle/ownership**: `bridge::ensure` がプロセスごとに
  1 回だけ bridge slot を解決する。`bridge.json` が指す bridge が
  生きていれば `Remote` としてその座標を再利用し(他プロセスの
  bridge を奪わない)、無ければ自プロセスが `Owned` で起動して
  プロセス終了まで serve する。`test`/`get`/`join`/`submit`/
  TUI worker のコマンドコアは `ensure_state` を best-effort で
  呼び、bridge 起動失敗でコマンド自体を失敗させない。
  `login` は `ensure` の slot を使い、`Owned` ならプロセス内の
  セッショントライアル、`Remote` なら認証付き HTTP relay
  (`/auth/session`)でセッションを受け取る。
- **鮮度と帰属**: `live` は `activity_live`(active かつ heartbeat
  10s 以内)で計算する。bridge が落ちた後は拡張は最後に取得した
  projection を `generated_at_ms` 付きの最終既知として扱い、live
  と偽らない。`problem` は衝突しない `contest/task` キーで、
  ページの contest/task と確実に対応付けられる場合のみ表示し、
  対応不能時は unknown/選択提示に留める(推測で結合しない)。
  ローカル sample PASS は公式判定ではなく、公式 verdict は
  `submits[].submission_id` を持つ記録にのみ対応する。
- **consumer 側の scope**: content script は URL fragment の
  `#atc-state=<port>.<state_token>` で read-only pairing を
  登録する(SW が `/state` を poll して snapshot を保持)。
  `atc-state-query` への応答は sender の URL から導出した
  scope に限定する: `https://atcoder.jp/contests/<id>` 以降の
  ページのみ contest(+task)を指定でき、popup/options などの
  extension page は全 project の選択面として全件を受け取る。
  content script には `{projectId, account, reachable, dataAt,
  problems, activities}` の per-problem entries のみを返し、
  他 project の無関係な作業は SW の外に出さない。同一 problem
  を複数 reachable project が claim する場合は ambiguous とし
  chip を出さない(推測で結合しない)。`generated_at_ms` が
  許容鮮度(5 分)を外れる projection は live state として
  使わない。`run-status` module は live job・サンプル・
  公式判定を別セクションで表示し、`submission_id` を判定と
  混同しない。popup は開いている間 4 秒間隔で再 query し、
  明示的な project 選択を必須とする(自動推測しない)。
- **通知 identity**: `result-notifier` の確定通知は
  `(contest, submission_id, verdict)` を共通 event identity とし、
  `chrome.storage.local` ではなくページ `localStorage` の共有
  ledger(`atc.result-notifier-notified`)で claim する。claim の
  read-check-write は `navigator.locks` の critical section で
  serialize し(unavailable 環境では同期 fallback)、同一 origin
  の複数タブが同じ WJ→確定遷移を poll しても toast は 1 回だけ。
  ledger key は `results[].submits[]` が持つ公式判定 identity と
  同じ tuple であり、CLI/TUI 側の記録と拡張通知が同一イベントを
  指す。TTL 30 日・上限 500 件で prune する。
- **禁止事項**: 状態表示のための全タブ broadcast・任意パス読み・
  URL proxy・コマンド実行・自動 test/submit・自動 atc 起動は
  行わない。拡張側 consumer は #859 の UI 契約に従う。

### ページ補助モジュール(#37 / release-3.1.0)

同一の単一 MV3 拡張に、bridge とは独立した AtCoder ページ補助
機能をモジュールとして載せる。bridge(login/submit)の pairing・
認証・`chrome.storage.session` の契約は変更しない。

- 配布は `atc extension` が書き出す `.atc/browser-extension/`
  のみ。利用者は chrome://extensions で 1 回 load unpacked し、
  更新時は同じディレクトリを reload する。プロジェクトごとの
  個別拡張や Tampermonkey の併用を要求しない。
- 構成: `catalog.js`(モジュール metadata の唯一の一覧)、
  `settings.js`(`chrome.storage.local` の `atc.settings` への
  読み書きと既定値 merge)、`modules.js`(content script 内の
  registry/lifecycle)、`modules/<id>.js`(機能本体)、
  `pages/options.html`/`pages/options.js`(拡張の options ページ)、`pages/popup.html`/`pages/popup.js`(action popup の状態表示)。
- 各モジュールは catalog entry(id/title/description/
  defaultEnabled/requiresPermission/urlPrefixes/排他 modes)
  と behavior 登録の組で定義し、URL scope・初期化/解除・設定を
  独立に持つ。既存有効項目は基本 ON、権限同意が必要なものは
  明示 opt-in(既定 OFF)。設定は extension-local に保存され
  reload 後も保全され、別タブの options 変更は
  `storage.onChanged` 経由で実行中ページへ再適用される。
- モジュールは login/bridge/CLI 実行中でなくても独立稼働し、
  init/destroy の失敗はモジュール単位で隔離して bridge と他
  モジュールを阻害しない。
- remote JS の取得・eval・汎用 userscript 実行機構、広域な
  host permission、cookie/session/token のモジュールへの受け渡し、
  任意 URL/localhost 宛ての通信 proxy は導入しない。外部接続が
  必要な機能は catalog で接続先を明示し、公式ページが公開する
  情報の範囲に限定する(#37 安全契約)。
- `src/resources/` 配下の全ファイルは `browser.rs` の
  `EXTENSION_FILES` に含め、manifest/html からの参照と
  ファイル集合の一致をテストで強制する。manifest version は
  crate version と一致させる。
- release-3.1.0 時点の搭載モジュール(#826): `problem-nav`
  (#859 で `dropdown-tasks` + `all-open` を統合)、
  `language-buttons`、`user-colorizer`、
  `performance-colorizer`、`difficulty-display`、
  `all-editorials`(#826)。#827 で `ac-predictor`(full/minimal を
  1 モジュールの排他 mode として統合)、`result-notifier`、
  `standings-analysis`、`perf-graph` を追加。各モジュール冒頭
  コメントに upstream の出典(Greasy Fork ID・作者・版・
  ライセンス)と移植時の相違を記録し、機能対応表は Issue #37 の
  移行表が正本。`problem-nav` は公式 `/contests/<id>/tasks`
  文書からタスク一覧を init 時に1回取得し、dropdown 項目と
  `list-open` mode の一括オープン(最大20件・strict URL 検証・
  タブ生成は service worker の `chrome.tabs.create`、部分失敗は
  N/M 表示)を同一 UI に収める。旧 `dropdown-tasks`/`all-open`
  の保存済み設定は `settings.js` の normalize で `problem-nav`
  へ1回だけ移行する。
  `ac-predictor` の Estimator は閲覧中プロフィール
  `/users/<name>` の公開履歴のみを使い、それ以外のページや
  履歴取得失敗時は通知を出して入力を無効化する。
- 外部接続は catalog で接続先を明示した公開 GET のみ:
  `difficulty-display` は kenkoooo.com(AtCoder Problems)の
  公開 API/JSON を Cache API + ETag で再検証して読み、
  `ac-predictor` は data.ac-predictor.com の aperfs /
  contest-details JSON を allowlist 済みの read-only
  service-worker proxy 経由で読み、atcoder.jp 公式の
  standings/extended・results・standings・virtual JSON は
  same-origin fetch で読む。`standings-analysis` と
  `perf-graph` は外部送信なし。`all-editorials` は editorial
  数式描画のため KaTeX を `external/katex/` に
  ベンダー同梱し(AtCoder が自身の editorial で配信するのと同一
  リリースのファイル、MIT、web_accessible_resources +
  content script js のみで remote 取得なし)。prettify /
  timeago は同梱せず、コードブロックは整形済み表示だが
  シンタックス色なし・時刻は相対表記なしの既知の相違がある。
- ページの JS グローバル(Vue インスタンス・`rating_history`・
  easeljs の `createjs`・ページ jQuery)が必要なモジュールは
  catalog entry の `world: 'main'` で宣言し、`main/<id>.js`
  として同梱する。content script は isolate world のため
  これらに触れられず、代わりに modules.js が希望状態を
  service worker へ通知し、background.js が
  `chrome.scripting.executeScript`(`world: 'MAIN'`)で
  `web_accessible_resources` 済みのファイルを注入する。
  設定変更は serialize された `atcMainConfigure` func 経由で
  `window.__atcMainConfig` / `__atcMainModules[id].onConfig`
  に届き、MAIN 側モジュールは `onConfig({enabled, mode})` で
  boot/teardown を駆動する。
  MAIN world では chrome.* API と atcSettings が使えないため、
  永続化が必要な表示設定はページ origin の localStorage に
  閉じる(`perf-graph` の showPerformance)。

#### release-3.2.0 UX 再設計(#856–#860 / #858 監査)

現行 AtCoder への適合性を実測した採否表は
[extension-audit-3-2-0.md](extension-audit-3-2-0.md) が正本。
release-3.2.0 での契約変更:

- `#atc-status-pill` の全ページ常駐「待機」表示は廃止し、状態と
  設定は拡張アイコン(popup/options)とページ内の最小コンテキスト
  表示へ集約する(#857)。公式 nav・時計・フォームを隠す/覆う
  CSS/DOM 操作は行わない。
- `ac-predictor` と `result-notifier` は全 atcoder.jp ページへの
  広域注入を #859 で関連パス prefix へスコープ限定した
  (`urlPrefixes` 必須化は catalog contract test で強制)。
  無関係ページでは module DOM を一切注入しない。
- `dropdown-tasks` と `all-open` は「問題ナビゲーション」1 UI
  (`problem-nav`、#859 で実装済み)に統合した。native nav と
  公式リンクは維持し、複数タブを開くのは dropdown 内の明示
  クリックのみ、20 件上限と部分失敗の N/M 表示、取得失敗時の
  再試行項目の契約は継続する。
- `/contests/<id>/submissions`・`/standings`・`/standings/virtual`
  は過去コンテストでも `/login` へリダイレクトされる(2026-12-25
  実測)。これらに依存する機能の実サイト検証は #597 の実
  アカウント受入まで NOT_RUN とし、fixture 合格と区別する。
- ブラウザ表示状態は `.atc/activities/`・`.atc/results/` の
  読み取り専用 projection に限定し、ブラウザ独自の状態 SSOT・
  書き込み経路は作らない(#860)。

### プラットフォーム差分

- ファイルロック・atomic write はクロスプラットフォーム実装
  (`src/state/atomic.rs`)を使い、Unix 専用 API・シグナル・パス前提を
  コアに持ち込まない。状態は project-local の `.atc/` に統一し、
  ホームディレクトリ・`%LOCALAPPDATA%` 等のグローバル領域には
  書き込まない。
- テスト実行は `std::env::consts::EXE_SUFFIX` でプラットフォームの
  実行ファイル名(`.exe` 等)を解決する(#595 FR-303)。
- `atc doctor` は実行ファイルの解決パスを表示し、PATH 競合を検出して
  「どの `atc` が実行されるか」を明示する。atc は親 shell を変更
  できず、配布経路(mise/cargo/archive)に依存しない shell 統合
  機構は存在しない。名称は `atc` に統一する: 先行名 `ac` は
  Windows PowerShell 組込みの `Add-Content` alias と macOS の
  `/usr/sbin/ac` に標準環境で衝突し、配布経路非依存の install-only
  UX を成立させられなかった(#813)。`atc` は Windows PowerShell
  5.1/7・cmd・macOS zsh・Linux bash の標準環境で alias/function/
  cmdlet/executable 競合がないことを実測済みである。同名の任意導入
  ツール(Debian `bsdgames`、`DuGlaser/atc`)との PATH 競合は
  標準環境の問題ではなく、README のトラブルシュートで案内する。
- 製品名・実行ファイル名・GitHub repository・製品固有の
  名前空間は `atc` に全面統一する(3.0.0。repo rename で Issue/PR/
  tag/Release を継続)。workspace state は `.atc/` のみを新規作成・
  root 解決・読み書きの対象とし、旧 `.ac/` の解決・併用・fallback・
  自動移行・alias は存在しない。code namespace は `ATC_DIR_NAME` /
  `atc_dir` / `atc-*`、browser bridge/extension は `atc.*` storage
  key・`atc-*` runtime message・`#atc-login`/`#atc-service`
  fragment・`atc-*` DOM id/alarm/log/thread を使う。
  `#atc-turnstile` fragment は v3.3.0 の提出契約変更で廃止する(§6)。
  crates.io package `atcoder-cli` は旧製品名ではないため継続する。
  単一 `[[bin]]` の改名は one-binary 不変条件(単一 crate・単一
  バイナリ)を維持する。CLI 呼出・workspace state・拡張 protocol を
  破壊する SemVer major 変更であり、v2.1.x 以前の `ac` バイナリと
  `.ac/` 状態は利用者環境に残存し得るため自動削除・自動移行は
  行わず、一回限りの明示手順は Release Notes / Issue に隔離する。
  第 2 バイナリの同梱は行わない。
- ブラウザ起動は OS 標準機構(`open` / `cmd start` / PowerShell
  `Start-Process`)の薄いラッパに限定し、失敗時は URL 表示に留める。
  `#`・`&` を含む fragment/query が Windows で壊れないことを
  #595 で監査済み。

## 7. コアと拡張の分離

- Charon 静的解析・AHC・対話実行はコアから完全に切り離し、別
  パッケージ/別リポジトリとしてのみ扱う。single-package の
  ワークスペース構成を拡張のために崩さない(§3)。着手は安定版
  以降の別 Issue で判断する。
- TUI はコアの一部である。CLI と同一の `commands::*` コア・
  `.atc/` 状態・`.atc/config.json` 設定を共有し、別経路・別実装を
  持たない(§8)。

## 8. TUI 契約(デュアルパス・opencode-grade)

出典: #592(基盤)/ #594(コンテスト・Watch-Join・Diff)/ #593
(Profile・レート・ブラウザ導線)。旧来のタブ切替ランチャー型や
読み取り専用ビューアは**復活させない**。

### 8.1 デュアルパス原則

- CLI と TUI は同一プロジェクト状態・処理契約を共有する対等な
  入力経路である。TUI からの `test`/`submit`/`join`/`get`/`login`/
  `logout`/`doctor` は CLI と同じ `commands::*` コアを worker
  thread で実行し、進行は `.atc/activities/`・`.atc/results/` 経由で
  双方向に同期する。別ペインの CLI 実行も同じ契約で TUI に映る。
- 常駐状態はファイルのみ。TUI・ファイル監視は
  必要なプロセスの生存期間に限定し、daemon を持たない。

### 8.2 Solve 画面(唯一の静止画面)

- bare `atc`(TTY)が起動する常駐ダッシュボード。タブバー等の
  常設ナビゲーションは置かず、操作はオーバーレイとキー/マウスに
  集約する。
- 150ms tick で `.atc/activities/*.json`、`.atc/results/<contest>/
  <task>.json`、`config.json`、`credentials/session.json`、
  contest project / 問題ディレクトリの mtime、選択問題の
  `cases/` を再読し、`nvim` 保存・別プロセスの CLI/TUI 実行・
  judge 進行をキー入力なしで反映する。
- `auto_follow`(既定 on)で最新 save/activity の問題に追従する。
  パレットで今の TUI セッションの自動ビルドを許可すると、選択問題の
  保存を 400 ms まとめて先行ビルドする。`auto_test_on_save` が有効なら
  自動テストを実行する。セッション開始時は毎回未許可とする。
- 複数問題のテストでは問題単位で判定を表示・保存してから次の問題を
  ビルドする。ビルド・実行・全体の経過時間を表示し、JSON には
  ケースごとの入力読込・起動・終了待ち・出力回収時間も含める。
- ワークスペース内で Cargo の出力ディレクトリを共有する場合に備え、
  同名バイナリ・同一プロファイルの準備とテストはケース実行終了まで直列化する。
- 複数ジョブ(例: `submit a` 判定待ち + `test b` 実行中)を問題
  行・Active Jobs strip に並列表示する。

### 8.3 Top Bar / Footer / ヒットテスト

- Top Bar 左: ブランド + `[<contest> ▾]` チップ(クリックまたは
  `c` で Contests Overlay)。ライブ中は `⏱` カウントダウン、
  Watch-Join 武装中は `⏳` チップ。
- Top Bar 右: follow 状態、実行中ジョブ数、`● <handle> <rating>`
  アカウントチップ(AtCoder 色、クリックまたは `u` で Profile
  Overlay)。
- Footer は唯一の常設ショートカットバー。全 `[key] label` チップが
  描画 `Rect` を `Rects.footer_chips` に記録し、クリックは対応
  キーと同一動作を dispatch する。Inspector 等に操作ヒントの
  重複表示を置かない。
- マウスヒットテストは厳密な 2D `(x, y)`。`rail_row_at(x, y)` は
  rail rect 内のみ行を返し、Inspector・枠・余白のクリックで問題が
  切り替わらない。

### 8.4 オーバーレイ体系

- **Contests Overlay**(`c` / Top Bar チップ / Palette): Workspace
  (join 済み + `all`)・Active & Upcoming(`contests.json`、LIVE/
  UPCOMING バッジ)・Direct Join の 3 セクション。`w`/Enter で
  Watch-Join 武装 → 開始時刻に `Job::Join` を自動 spawn して
  `active_contest` を切替。
- **Profile Overlay**(`u` / アカウントチップ / Palette):
  3 タブ — Overview & History(`history_<handle>.json`、TTL 6h)、
  Recent Submissions(Overlay を開いた時のみ fetch、TTL 2 分)、
  Rate Calculator(オフライン純粋計算、`src/rating.rs`)。
- **Settings Overlay**(`,` / Palette): `config.json` へ atomic 保存、
  実行中 TUI と以後の CLI に即時反映。
- **Command Palette**(`Ctrl+P` / `:`): fuzzy 検索・カテゴリタグ・
  全操作へのジャンプ。
- Modal: Join、Submit Confirm(未 PASS 時は警告バッジ)、Doctor、
  Help。

### 8.5 コンテスト認識と問題メタデータ

- `active_contest` で Problem Rail をフィルタ。ライブ中は問題行に
  配点(`problem.json` の `score`)とローカル非 AC 提出数のペナルティ
  チップ、Top Bar に残時間カウントダウン(15 分未満 amber、5 分未満
  赤)。
- 非ライブ(practice/過去問)では問題行・Inspector に Diff バッジ
  (`diffs.json` の AtCoder Problems 難易度を公式色階層で着色、
  `NO_COLOR` 時は無色フォールバック)。
- ブラウザとの責務分離: 文面・editorial・standings・自分の提出・
  他者コードはブラウザで読む。`o`=問題ページ、`O`/Palette=
  standings、Palette=editorial / my submissions をワンアクションで
  開く。TUI 内に文面を描画しない。

### 8.6 レイアウト・品質不変条件

- 4 breakpoint: `Wide`(>=110 列、2 カラム)、`Medium`(75..110、
  縮約 2 カラム)、`Narrow`(44..75、縦積みサイドペイン)、
  `UltraCompact`(<44 列または <14 行、最小表示)。`density`
  設定で `auto`/`compact`/`wide` を上書き可。
- 全 `.rs` ファイル <= 500 行(CI 強制)。`ratatui` + `crossterm`
  のみで tokio/daemon なし。alternate screen / raw mode は
  終了・panic 時に必ず復元する。worker 出力は構造化レポートに
  capture し stdout/stderr を破壊しない。
- ネットワークは起動・描画を 0ms ブロックしない。失敗は stale
  キャッシュまたは非表示へ静かに退化し、error toast の連打を
  しない。

## 9. 配布・リリース(#595)

- CI(`.github/workflows/ci.yml`): aude-skills ADR-0038 の lane
  契約に従い、`quality-profile.yaml` の宣言と
  `scripts/ci-classify.sh` の差分分類で lane を決定する
  (`route` job → `check` matrix)。lane は `docs` / `fast` /
  `integration` / `release` / `skip`。検査本体は
  `scripts/validate-*.sh`(`mise run validate:*` と同一。integration
  lane の script は `validate-matrix.sh`)で、
  worker gate = `cargo fmt --check`、`clippy -D warnings`、
  `cargo test`、500 行上限、拡張 JS の `node --check`。
  `fast`/`docs` は ubuntu のみ、`integration`/`release` は
  `macos-latest`/`ubuntu-latest`/`windows-latest` の 3 OS、
  `release` はさらに `cargo build --release --locked` を加える。
  共通 CI ルーターが上流に実装されるまで lane 判定は repo 内
  classifier が暫定適用する(rebuildup/aude-skills#349、
  `quality-profile.yaml` の waiver 参照。期限 2027-01-10)。
  classifier は `quality-profile.yaml` の lanes/paths を唯一の
  正本として読み、trigger path は docs-only 判定より先に評価する
  (契約変更を docs 扱いしない)。未知 event・判定不能な PR base・
  profile の欠落/parse 失敗・空 diff は fail-closed(error または
  `integration` lane)とし、`fast`/`docs` へは退化しない。
- Release(`.github/workflows/release.yml`): `v*` タグ push と
  `workflow_dispatch`(既存タグ指定)で 4 target
  (`aarch64-apple-darwin`、`x86_64-apple-darwin`、
  `x86_64-unknown-linux-gnu`、`x86_64-pc-windows-msvc`)を
  `--release --locked` build し、mise (`github:`/`ubi:` backend)
  互換の `atc-<tag>-<target>.tar.gz` / `.zip` + `SHA256SUMS.txt`
  を GitHub Release へ公開する。タグに `-` を含む prerelease は
  自動で prerelease 扱い。
- 配布版の version/tag/README 契約の修復と alpha.2 公開・mise
  導入検証は #596 のスコープ。
- crates.io 配布(#785): canonical package は `atcoder-cli`
  (v0.5.x 系との継続性。`cargo install atcoder-cli --locked` が
  `atc` バイナリを入れる)。裸の `atc` という crate 名は無関係の
  第三者が保有しており、本プロジェクトの名前ではない。v2 は
  単一 package のみを publish し、旧 workspace の 18 個の
  `ac-*` library crate は全て retired として最終 notice release
  を crates.io 上で明示する(registry 上の description/README が
  唯一の告知面であり、GitHub README だけでは告知とみなさない)。
  `ac-eval` は `publish = false` で未公開。yank・削除は行わず、
  過去 version・tag・`legacy-v0-5` は保存する。
- crates.io への publish は `.github/workflows/publish.yml`
  の `workflow_dispatch` のみで行う(tag push では自動実行しない)。
  入力は stable semver tag(`vX.Y.Z`、prerelease 不可)に限定し、
  tag を commit SHA へ解決して verify / publish の全 job で同一
  SHA を checkout する。認証は `auth` input で明示選択する:
  `oidc` は rust-lang/crates-io-auth-action(commit SHA pin)が
  GitHub OIDC を crates.io token へ交換する Trusted Publishing
  経路、`token` は `CARGO_REGISTRY_TOKEN` secret の
  least-privilege token 経路。credential 欠落は fail closed。
  再実行は冪等: registry に同 version が既にある場合は公開済み
  .crate とローカル package の内容を比較し、一致なら publish を
  skip、不一致は fail closed とする(crates.io の version は不変
  であり二重 publish は起きない)。実 publish は §11.5 の明示承認
  後に限る。
- 旧 18 `ac-*` crate の retirement source は専用 repository
  `rebuildup/ac-legacy-retirement`(main `b647a0d`)を正本とする。
  `legacy-v0-5` (= `71ac313`) の `Cargo.toml`/`Cargo.lock`/`crates/`
  に notice patch(version 0.5.1、`[RETIRED]` description と
  `NOTICE.md`、`src/` 無変更)を適用したもので、凍結 branch は
  変更しない。`retirement-source.diff` が base→最終 tree の
  provenance patch。公開順序・dry-run・公開後確認手順は同 repo
  の `RETIREMENT.md` が正本。
- `atc` 自身はグローバル PATH/profile を改変しない。導入は
  `mise` 等のプロジェクトローカルツール管理に委ねる。

## 10. 開発・検証ゲートと完了状態

### 10.1 強制ルール

1. **併存禁止**: 仕様変更は旧コマンド・旧レイアウト・旧経路・旧
   TUI 画面を同一変更で削除する。非推奨期間・互換 alias・
   feature flag による旧経路温存を認めない。
2. **構造肥大のハード上限**: 1 ファイル 500 行超を CI チェックで
   禁止。超過時はモジュール分割で対応し、上限緩和は設計変更と
   して扱う。クレート数 1(single-package)を維持し、workspace 化・
   追加パッケージはオーナー承認を要する。
3. **自動証跡の量産禁止**: `docs/verification/` 的な証跡の
   蓄積を行わない。検証 evidence は PR 本文・Issue・CI 結果に
   残す。

### 10.2 検証ゲート(独立・リスク比例)

quality-gate スキルの worker / integration / release の責務分離に
従う。全変更に全検査を機械適用しない。

- **Worker gate(高速 feedback)**: `cargo fmt --all -- --check`、
  `cargo clippy --all-targets -- -D warnings`、`cargo test`、
  500 行上限。拡張 JS(`src/resources/` 配下)を触れた変更は
  `node --check` と `node --test tests/extension/` も対象。
- **Ticket integration gate**: clean candidate で上記に加え、
  変更 surface に応じた最小限の追加検証(ブラウザ/bridge/拡張・
  配布 packaging・プラットフォーム固有経路に触れる場合は該当
  OS での確認を Issue/PR に記録)。CI の lane 割当は
  `quality-profile.yaml` の `integration_triggers`
  (workflow/lockfile/manifest・platform-sensitive path)で決まり、
  通常の ticket PR は `fast` lane(ubuntu のみ)に留まる。
- **Release/freeze gate**: 凍結候補に対して full applicable
  matrix(CI 3 OS + 必要な実機・配布物検証)を実行する。
  `release-*` → `main` の PR と `workflow_dispatch` が CI の
  `release` lane(3 OS + locked release build)を起動する。
  platform/packaging risk のある変更は該当 platform gate を
  先行実行する。

### 10.3 完了状態の独立性

以下は互いに独立した状態として記録し、前段の未達を後段の
着手・統合のブロッカーにしない。**安定版昇格の前提は release
gate の成功と明示承認**であり、人間実機受入の扱い(実施済み
か例外承認か)は承認記録で明示する。

| 状態 | 意味 | ブロックするもの |
| --- | --- | --- |
| 実装完了 | acceptance criteria のコードが land 候補に存在 | なし(次状態へ進める) |
| ticket 統合 | ticket PR が active `release-*` ブランチへ merge commit で land | なし(他トラック並行可) |
| 人間実機受入 | 人間が実 AtCoder アカウントで実機フローを完走した記録 | 安定版昇格(未実施のまま昇格する場合は承認記録で例外を明示) |
| 安定版昇格 | §11 の昇格契約に基づく `main` への統合 | — |
| 公開バイナリ検証 | 昇格後の tag/GitHub Release/crates.io/mise 導入が期待 version/SHA で再取得できる | なし(公開工程の受入。§11 の順序上、昇格より後にしか存在しない) |

- 人間実機受入は重要な受入条件だが、他トラックの着手や ticket
  統合を直列ブロックしない(M0 時代の「人間 5 分実機ゲート合格
  まで次フェーズ禁止」は廃止)。
- 人間実機未実施を合格・完了として記録してはならない。未実施の
  まま昇格・公開する場合は、承認の記録にその事実と例外判断を
  明示する(v2.1.0 の §10.3 例外承認と同じ扱い)。
- 公開バイナリ検証は昇格の**後**に行う: 実際の release train
  は §11 の merge → tag push → GitHub Release → crates.io
  publish の順で進み、公開物は昇格前には存在しない。したがって
  昇格のゲートにせず、公開工程の完了条件として独立に記録する。
- 実機受入の対象フロー: 空ディレクトリ → `mise install` →
  `atc init` → `atc doctor` → `atc login` → `atc join` → `atc test` →
  `atc submit`(実 AtCoder で AC 確認)を人間が無解説で完走。
  macOS / Windows ネイティブの双方を対象とする。

## 11. 昇格契約(非破壊・履歴保存)

### 11.1 モデル

- `main` はリリース済み source state。active な `release-x-y-z`
  branch は `main` から分岐し、ticket PR を merge commit で
  統合する開発線である。
- 凍結候補は `release-x-y-z` の head SHA に固定し、
  `release-x-y-z -> main` の release PR を経て、明示承認後に
  merge commit で `main` へ統合する。`main` を更新するのは
  この release-class PR のみ。
- force-push・履歴置換・`main` への直接 push・無承認の release
  merge は禁止。

### 11.2 初回昇格の記録(履歴。現行手順ではない)

v2.0.0 の昇格は `v2` が `main` と共通祖先を持たなかったため、
parents = (`main` tip, 凍結 v2 SHA)・tree = 凍結 v2 tree の
synthetic merge commit を `release-2-0-0` に作り、そこから
`main` への release PR(#790)を merge した。この
`git commit-tree` 手順は初回固有の履歴であり、以降の release
では繰り返さない — `release-x-y-z` は常に `main` から分岐する
ため、通常の merge で祖先関係が保たれる。

### 11.3 手順

1. **release train 開始**: `main` から `release-x-y-z` を切る。
2. **ticket 統合**: ticket PR(number-only branch →
   `release-x-y-z`)を merge commit で統合する。
3. **凍結**: release decision で scope を確定し、head SHA を
   freeze SHA として記録する。凍結中は候補外 ticket の landing
   を保留し、修正が入れば applicable gate を再実行する。
4. **release gate**: 凍結 SHA に対して `validate:release` と CI
   `release` lane(3 OS + locked release build)を実行する。
5. **release PR**: `release-x-y-z -> main` を作成し、凍結 SHA・
   gate 結果・breaking changes・移行注意・公開後確認項目を
   記録する。
6. **昇格**: 現スレッドの明示承認後に限り merge commit で
   merge する。merge method は merge commit のみ。

### 11.4 検証不変条件(昇格前後に確認)

- release PR の head が freeze SHA と一致すること。
- release branch が `main` tip を祖先に持つこと
  (`git merge-base --is-ancestor <main-tip> release-x-y-z`)。
- merge 後の `main` tree が freeze SHA の tree と一致すること
  (`git diff <freeze-sha> main` が空 — `main` は release 経路で
  のみ更新されるため merge 結果は release tree を引き継ぐ)。
- 既存 tag・GitHub Release・registry publish 済み version を
  変更しないこと(昇格は source state のみを動かす)。
- 公開物(tag/GitHub Release/crates.io/mise 導入)は §10.3 の
  独立状態として別途検証する。

### 11.5 リリース単位の位置づけ

- 各 `release-x-y-z` は 1 version = 1 release branch。version
  は変更の意味に従い SemVer で選ぶ。
- ticket PR の base は active `release-x-y-z`。候補外の未完了
  ticket は次 release へ retarget する。
- tag push・GitHub Release・crates.io publish は昇格とは独立した
  publication 工程であり、§9 と `release.yml`/`publish.yml` の
  契約に従う。実 publish は明示承認後に限る。

## 12. 確定事項と残る未確定点

オーナー確定事項(2026-12-19 M0 + 2026-12-20 #590 監査決定):

- **v2 育成方針**: v0.5.0 は `legacy-v0-5` / `main` @ `71ac313`
  に凍結。v2 は `v2` ブランチで育て、v2.0.0 として §11(当時の
  初回昇格手順)で `main` へ統合済み。以降は `main` から分岐した
  `release-x-y-z` train で育て、§11 の現行契約で昇格する。
- **最小依存方針**: HTTP は同期クライアント(`ureq`)のみ。
  非同期ランタイム・daemon を導入しない。
- **TUI 契約**: #592/#594/#593 が現行契約(§8)。
- **配布**: #595 の CI/release workflow と mise 互換 archive
  (§9)。version/tag/README 契約は #596。

解決済み(M0 残件):

- bridge port: `bridge.json` へ永続化、bind 失敗時のみ ephemeral
  退避(§5, §6)。
- 拡張配布: `atc extension` / `atc login` による project-local
  export + load unpacked を通常経路とし、ストア公開は非目標
  (#37 の単一拡張モジュール統合を含む。§6)(§1, §6)。
- join のデータ源: `atcoder.jp/contests/` HTML、問題ページ、
  kenkoooo の problem-models / submissions API(§5, §8)。
- crate `version` = tag = GitHub Release version の一致契約と
  crates.io 単一配布 → #596/#785 で確定・v2.0.0 で実施済み
  (§9, `release.yml`/`publish.yml` の verify job が fail-closed
  で強制)。

残る未確定点・別 Issue 管理:

- 共通 CI ルーターの上流実装(rebuildup/aude-skills#349)。
  実装後、または waiver 期限(2027-01-10)到達時に
  `scripts/ci-classify.sh` を委譲へ置換し、
  `quality-profile.yaml` の waiver を削除する → #601。
- Charon/AHC 等の拡張着手判断 → 安定版以降の別 Issue。

# ac v2 設計正本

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
| `daemon.rs` 550 KB + UDS IPC + 常駐プロセス | 常駐デーモンを廃止。loopback bridge はコマンド実行中だけ存在する in-process サーバ(§6)。TUI の並列ジョブもプロセス内スレッド + `.ac/` ファイル契約で、daemon/IPC を持たない(§8) |
| `cli.rs` 7,520 行 / 18 enum、`tui/interaction.rs` 279 KB、TUI 計 778 KB | CLI は 8 コマンド・単一 enum。1 ファイル 500 行上限を CI で強制(§10)。TUI は責務ごとのモジュール分割(`tui/{layout,theme,input,worker,overlays,widgets,render,state}`)で同上限を守る(§8) |
| 旧階層 CLI と新 CLI、`PerProblem`/`SinglePackage` の二重レイアウト併存 | コマンド体系 1 系統・ワークスペース構造 1 種類のみ。旧経路・互換層・移行コードを持たない(§4, §5, §10) |
| Charon 8 クレート等の過剰インフラがコアを密結合 | 拡張はコアと完全分離し、別パッケージ/別リポジトリとしてのみ扱う(§7) |
| `docs/verification/` 565 ファイルの自動証跡、実機未検証 | 完了状態を独立に記録し、人間実機受入を合格扱いしない。自動証跡の量産を禁止(§10) |
| 内部 ID・UNIX 時刻・未設定機能警告・Chrome 決め打ちの UX 露出 | CLI 出力契約を「結果・失敗箇所・次の一手」に限定(§4)。ブラウザ未検出時は URL を明示し既定ブラウザ以外へ無断フォールバックしない(§6) |
| タブ切替型ランチャー / 読み取り専用 TUI への振り子 | Solve 1 画面の常駐ダッシュボード + オーバーレイ操作。CLI/TUI は同一 `commands::*` コアと `.ac/` 状態を共有する双方向対等経路(§8) |

これらは「気をつける」ではなく、存在しない構造(デーモン、互換層、
複数レイアウト、複数クレート、常駐監視プロセス)として排除する。

## 3. クレート・ワークスペース構成

- **single-package**: ルート `Cargo.toml` は `[workspace]` を持たない
  単一 `[package]`(`ac`、bin)。`members = ["crates/*"]` 型の
  マルチクレート構成は採用しない。
- クレート数は **1**。機能は `src/` 配下のモジュール分割で表現する。
  現行のモジュール境界(実コード準拠):

  ```text
  src/
    main.rs            # エントリのみ(引数解釈・dispatch・exit code)
    cli.rs             # clap 定義(8 コマンド + global --json)
    commands/          # init/doctor/login/logout/join/get/test/submit
    atcoder.rs         # AtCoder ページ取得・提出・結果 polling
    parse/             # problem/site/submit の HTML・JSON 解析
    http/              # ureq ラッパ・cookie jar・応答分類
    state/             # .ac/ 読み書き(state/bridge/config/atomic)
    activity/          # activities/<pid>-<seq>.json + results/<slug>.json
    cache/             # .ac/cache/ TTL キャッシュ(contests/diffs/history/submissions)
    config.rs          # .ac/config.json スキーマ
    bridge.rs          # loopback bridge(コマンド寿命のみ)
    browser.rs         # 既定ブラウザ検出・起動
    rating/            # オフライン レート計算・history/json 型
    tui/               # 双方向 TUI(§8)
    ui.rs              # CLI 人間向け出力整形
    workspace.rs       # init 足場・問題 materialize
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
サブコマンドなしの `ac` は TTY 上で TUI(§8)を起動し、非 TTY では
help を表示する。

| コマンド | 役割 | 主な出力/次の一手 |
| --- | --- | --- |
| `ac init [dir]` | ワークスペース初期化 | ルート `Cargo.toml`・`src/lib.rs`・`src/bin/`・`cases/`・`.ac/` を生成(既存 `Cargo.toml`/`.ac/` があれば拒否)。次は `ac join` と案内 |
| `ac doctor` | 環境診断 | 実行中バイナリのフルパス、PATH 上の競合(旧 `~/.cargo/bin/ac`、`/usr/sbin/ac`、Windows PowerShell `ac` alias を含む)、ブラウザ検出、`.ac/` 書込可否、拡張状態を一覧 |
| `ac login` | AtCoder ログイン | ペアリング URL を必ず表示。ブラウザを開けた場合も同 URL を表示。未検出時は URL のみ提示し待機。完了時はアカウント名を表示 |
| `ac logout` | 資格情報破棄 | 削除した credential の種別のみ表示 |
| `ac join <target>` | 問題準備 | target はコンテスト ID(`abc350`)・問題参照(`abc350_a`)・task URL・問題 URL。コンテスト指定で配下全問題を一括準備。終了済みコンテストは `/register` POST を投げず practice として扱う(§5)。次は `ac test` と案内 |
| `ac get [problem]` | 再取得 | 文面・ケースの更新。差分があれば変更ファイル一覧 |
| `ac test [problem] [--case N] [--timeout SEC]` | ローカルテスト | 各ケースの pass/fail と最初の失敗 diff、実行コマンドを表示。既定 timeout 30 秒 |
| `ac submit [problem] [--language PATTERN]` | 提出と結果確認 | 提出 → Turnstile 必要時は拡張 bridge 経由で token 取得 → 判定結果(AC/WA/…と実行時間)と結果ページ URL を表示。`--language` 省略時は `.ac/config.json` の `language`、既定 `rust` |

- `ac submit` の提出 ID 特定契約(#768): baseline 取得 → POST →
  新規行の特定を `(contest, task)` 単位の OS advisory lock
  (`.ac/submit/<contest>-<task>.lock`)で直列化し、CLI/TUI の
  同時実行でも baseline→POST→ID 確定が交錯しないようにする
  (Turnstile 待機と判定ポーリングは lock 区間外)。baseline は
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
- 設定ファイルは `.ac/config.json`(§5)。CLI フラグが常に優先。
  環境変数は診断用に限定し、通常経路の挙動を変えない。
- 終了コード: 0=成功、1=ユーザ修正可能な失敗、2=環境/内部エラー。
  エラーは「何が失敗したか・なぜ・次に何をすればよいか」を 1-3 行で出す。
- deprecated alias・旧コマンド体系・互換フラグは存在しない(§10-1)。

## 5. ワークスペース構造(single-package のみ)

ユーザープロジェクト配下に `ac` が触れるのは `.ac/` と、`ac` が
生成・管理する競技ファイル(`Cargo.toml`、`src/bin/`、`src/lib.rs`、
`cases/`)だけである。ホームディレクトリ・PATH・シェル設定・
グローバル領域には一切書き込まない。

ユーザーの競技プロジェクトは **単一 `Cargo.toml` を持つ標準的な
Rust パッケージ**であり、`ac init` が生成する(既存の `Cargo.toml`
または `.ac/` がある場合は上書きせず拒否する)。問題ごとに
`Cargo.toml` を作らない(旧 `PerProblem` レイアウトへの回帰を禁止)。
解答は Cargo 標準の自動バイナリ認識に従い `src/bin/<slug>.rs` に
置くため、`cargo build`・`rust-analyzer`・`cargo test` がそのまま
成立し、依存クレート(`proconio` 等)はルート `Cargo.toml` で共有する。

```text
<project>/
  Cargo.toml            # ac init が生成。依存はここで一元管理
  Cargo.lock
  src/
    lib.rs              # ac init が生成(ワークスペース宣言)
    bin/
      <slug>.rs         # 問題 1 つ = 1 バイナリ(Cargo 自動認識)
  cases/
    <slug>/             # 問題 1 つ = 1 ディレクトリ
      problem.md        # 文面(取得時スナップショット)
      meta.json         # TL/ML/サンプル数/配点(ダッシュボード表示用)
      sample_1.in / .out
      ...
  .ac/
    config.json         # 設定(チーム共有のため gitignore しない)
    state.json          # join 済み問題・最終結果などの小さな状態
    bridge.json         # loopback bridge の port/service token(0600)
    credentials/
      session.json      # REVEL_SESSION 等(0600)
    activities/         # <pid>-<seq>.json: 実行中ジョブ 1 件 = 1 ファイル
    results/            # <slug>.json: test/submit の最新結果
    submit/             # <contest>-<task>.lock: submit 直列化ロック
    cache/              # contests/diffs/history_*/submissions_* (TTL、gitignore)
```

- `.ac/.gitignore` は `credentials/` `bridge.json` `activities/`
  `results/` `cache/` `state.lock` `submit/` を除外する。`config.json` と
  `state.json` は除外しない。`submit/` が init テンプレートに
  加わる前に作成されたワークスペースでは、初回 submit 時に
  `lock_submit` が既存行を保持したまま `submit/` エントリを
  補完する(ファイル自体が無ければ正規セットを復元)。
- `activities/<pid>-<seq>.json` は 1 プロセスが複数ジョブを並行実行
  しても衝突しない命名で、atomic temp-file + rename、700ms
  heartbeat、10 秒で stale-active、1 時間で finished sweep。
  `results/<slug>.json` は CLI/TUI 共通の `commands::*` コアが書く
  最新 test レポートと submit 履歴である(§8)。
- `cache/` は外部データのローカルファースト TTL キャッシュ
  (stale-while-revalidate、全 fetch 5 秒 timeout、atomic write、
  失敗時は stale/空へ静かに退化):
  - `contests.json` — `atcoder.jp/contests/` 一覧(TTL 10 分)
  - `diffs.json` — `task_id -> difficulty` 圧縮マップ(TTL 7 日)
  - `history_<handle>.json` — `users/<handle>/history/json`(TTL 6 時間)
  - `submissions_<handle>.json` — 直近 30 日・最新 50 件(TTL 2 分)
- レイアウトはこの 1 種類のみ。問題ごとの分割配置・単一ファイル配置の
  切替、旧レイアウトの読み込み・移行コードは存在しない。
- `ac join <contest>` はコンテストの全問題を列挙し、各問題について
  `cases/<slug>/`(`problem.md` + `meta.json` + サンプル)と
  `src/bin/<slug>.rs` を一括生成する。既存の解答ファイルは
  上書きしない。
- コンテストが**終了済み**の場合、`ac join` は参加登録
  (`/register` への POST)を一切行わず、practice 相当として文面・
  ケース取得だけを行う。開いているコンテストに限り登録フローを
  実行し、登録済みかどうかは事前に確認する。
- 状態は JSON + atomic rename で保存する。SQLite は導入しない
  (現規模で必要性が証明されていない)。
- `bridge.json` の port は初回に乱数決定して永続化し、bind 失敗時のみ
  ephemeral port へ退避してファイルを更新する(§6)。

## 6. macOS / Windows 共通設計

### 常駐デーモンの廃止

- UDS・名前付きパイプ・バックグラウンド常駐プロセスを一切使わない。
  すべてのコマンドは起動 → 処理 → 終了の stateless 実行。
- `ac submit` が Turnstile token を必要とする間だけ、プロセス内に
  `127.0.0.1` の HTTP bridge を立てる(寿命 = コマンド寿命)。
  TUI が起動する submit ジョブも同じコマンドコアを worker thread で
  走らせるため、bridge の寿命はそのジョブに限定される。
  daemon の再起動耐性・port 永続化問題はこの設計では発生しない。

### ログイン / Turnstile の最小境界

配送契約は ADR-0016/0018/0020 を継承し、配送経路は first-party
Manifest V3 拡張を通常経路、Tampermonkey userscript を上級 fallback
とする。ac は password・CAPTCHA・Turnstile token を受け取らず、
ブラウザ認証を代理しない。

- `ac login`: bridge を起動し、`.ac/bridge.json` に port と
  service token を保存。pairing fragment
  `ac-login=<port>.<token>.<expiresAt>` 付きの AtCoder ログイン URL を
  **必ずテキスト表示**し、既定ブラウザが検出できた場合のみ開く。
  検出できない・失敗した場合は Chrome 等への無断フォールバックをせず、
  URL を提示して手動で開くよう案内する。拡張は `chrome.storage.session`
  の pairing で `REVEL_SESSION` を bridge(`/auth/import`)へ POST し、
  ac はそれを HTTP クライアントへ取り込んで AtCoder `/settings` で
  verify してから `.ac/credentials/` に保存する。
- `ac submit`: `.ac/bridge.json` の service pairing
  (`ac-service=<port>.<token>`)を拡張が `chrome.storage.local` に
  保持している前提で、Turnstile が必要なときだけ token を要求する。
  port が前回と同じなら再 pairing 不要。bind 失敗で port が変わった
  場合は service token も再生成し、`ac login` の再実行で再連携する。
- 拡張が未接続・browser が閉じている場合、submit は推測で進めず
  「拡張機能の接続が必要」という明確なエラーと次の一手を返す。
- **表示してよい秘密と表示してはいけない秘密の境界**: 表示を許すのは
  loopback 限定・期限付きの pairing URL(fragment)だけである。
  一方、`REVEL_SESSION` 等の永続 credential、cookie 値、
  `.ac/bridge.json`・`.ac/credentials/` の内容は argv・stdout・
  stderr・ログ・TUI・リポジトリのいずれにも出さない。
  bridge は loopback bind・body size 上限・Host 検査・CORS origin
  制限を行う。
- **拡張機能側の視覚的ステータス**: 拡張は badge / popup /
  AtCoder ページ上の最小ステータス表示で「待機・接続済み・完了・
  エラー」を常時確認できるようにする。ac 側の CLI/TUI 出力だけに
  状態を依存させない。
- **MV3 Service Worker スリープ対策**: `http://127.0.0.1:<port>` への
  `fetch` は `host_permissions` が効く **Service Worker
  (`background.js`)** が担う(content script からのクロスオリジン
  `fetch` は CORS / Mixed Content / Private Network Access 制約で
  ブロックされるため使わない)。スリープ中の Service Worker を
  即時起床させるため、`atcoder.jp` 上の content script が URL
  フラグメント(`#ac-turnstile=<port>.<token>`)またはページイベントを
  受け取った瞬間に `chrome.runtime.sendMessage` を送る。
  `ac submit` は Turnstile 要求時にまず数秒だけ拡張からの応答を
  待ち、応答がなければ `#ac-turnstile=` 付き URL を端末に表示して
  待機する。一定時間応答がない場合はハングせず明確なエラーを返す。

### プラットフォーム差分

- ファイルロック・atomic write はクロスプラットフォーム実装
  (`src/state/atomic.rs`)を使い、Unix 専用 API・シグナル・パス前提を
  コアに持ち込まない。状態は project-local の `.ac/` に統一し、
  ホームディレクトリ・`%LOCALAPPDATA%` 等のグローバル領域には
  書き込まない。
- テスト実行は `std::env::consts::EXE_SUFFIX` でプラットフォームの
  実行ファイル名(`.exe` 等)を解決する(#595 FR-303)。
- `ac doctor` は実行ファイルの解決パスを表示し、PATH 競合を検出して
  「どの `ac` が実行されるか」を明示する。Windows PowerShell では
  `ac` が `Add-Content` の alias であるため、検出時は ac 自身が
  profile を改変せず、利用者が取れる安全な解消案(フルパス指定、
  `mise exec -- ac` 等)を具体的に案内する。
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
  `.ac/` 状態・`.ac/config.json` 設定を共有し、別経路・別実装を
  持たない(§8)。

## 8. TUI 契約(デュアルパス・opencode-grade)

出典: #592(基盤)/ #594(コンテスト・Watch-Join・Diff)/ #593
(Profile・レート・ブラウザ導線)。旧来のタブ切替ランチャー型や
読み取り専用ビューアは**復活させない**。

### 8.1 デュアルパス原則

- CLI と TUI は同一プロジェクト状態・処理契約を共有する対等な
  入力経路である。TUI からの `test`/`submit`/`join`/`get`/`login`/
  `logout`/`doctor` は CLI と同じ `commands::*` コアを worker
  thread で実行し、進行は `.ac/activities/`・`.ac/results/` 経由で
  双方向に同期する。別ペインの CLI 実行も同じ契約で TUI に映る。
- 常駐状態はファイルのみ。TUI・ファイル監視・Turnstile 待機は
  必要なプロセスの生存期間に限定し、daemon を持たない。

### 8.2 Solve 画面(唯一の静止画面)

- bare `ac`(TTY)が起動する常駐ダッシュボード。タブバー等の
  常設ナビゲーションは置かず、操作はオーバーレイとキー/マウスに
  集約する。
- 150ms tick で `.ac/activities/*.json`、`.ac/results/<slug>.json`、
  `state.json`、`credentials/session.json`、`config.json`、
  `src/bin/*.rs` の
  mtime、選択問題の `cases/<slug>/` を再読し、`nvim` 保存・別
  プロセスの CLI/TUI 実行・judge 進行をキー入力なしで反映する。
- `auto_follow`(既定 on)で最新 save/activity の slug に追従、
  `auto_test_on_save` で保存を debounce(400ms)して自動 test。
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
  配点(`meta.json` の `points`)とローカル非 AC 提出数のペナルティ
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
  互換の `ac-<tag>-<target>.tar.gz` / `.zip` + `SHA256SUMS.txt`
  を GitHub Release へ公開する。タグに `-` を含む prerelease は
  自動で prerelease 扱い。
- 配布版の version/tag/README 契約の修復と alpha.2 公開・mise
  導入検証は #596 のスコープ。
- `ac` 自身はグローバル PATH/profile を改変しない。導入は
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
  500 行上限。拡張 JS(`src/resources/*.js`)を触れた変更は
  `node --check` も対象。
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
着手・統合のブロッカーにしない。ただし**安定版昇格には下記すべて**
を要求する。

| 状態 | 意味 | ブロックするもの |
| --- | --- | --- |
| 実装完了 | acceptance criteria のコードが land 候補に存在 | なし(次状態へ進める) |
| ticket 統合 | ticket PR が `v2` へ merge commit で land | なし(他トラック並行可) |
| 公開バイナリ検証 | GitHub Release 資産が期待 version/SHA で再取得できる | 安定版昇格のみ |
| 人間実機受入 | 人間が実 AtCoder アカウントで実機フローを完走した記録 | 安定版昇格のみ |
| 安定版昇格 | §11 の昇格契約に基づく `main` への統合 | — |

- 人間実機受入は重要な受入条件だが、他トラックの着手や ticket
  統合を直列ブロックしない(M0 時代の「人間 5 分実機ゲート合格
  まで次フェーズ禁止」は廃止)。
- 人間実機未実施を合格・完了として記録してはならない。
- 実機受入の対象フロー: 空ディレクトリ → `mise install` →
  `ac init` → `ac doctor` → `ac login` → `ac join` → `ac test` →
  `ac submit`(実 AtCoder で AC 確認)を人間が無解説で完走。
  macOS / Windows ネイティブの双方を対象とする。

## 11. 昇格契約(非破壊・履歴保存)

### 11.1 前提(実 ancestry)

- `main` / `legacy-v0-5` は `71ac313`(v0.5.0 系)。`v2` は独立した
  履歴を持ち、GitHub compare は「No common ancestor」(404)を返す。
- したがって `v2 -> main` の通常 PR は作成できず、`v2` をそのまま
  merge する経路は存在しない。
- force-push・履歴置換・旧コードとの併存・無承認の `main` 操作は
  禁止。`main` への更新は release-class PR(§11.4)のみ。

### 11.2 契約

安定版昇格は、`main` を祖先に持つ `release-2-0-0` 上に「親が
`main` tip と凍結 v2 candidate SHA の 2 つで、tree が凍結 v2
candidate と完全一致する merge commit」を作り、そこから
`main` への release PR を経る。これにより:

- `main` と `v2` 双方の全履歴が新 `main` の祖先として残る
  (非破壊)。
- 昇格後の tree は凍結 v2 candidate と一致し、v0.5.0 のコードは
  tree に一切残らない(履歴としては `legacy-v0-5`・タグ・旧
  merge 経由で到達可能)。
- `release-2-0-0 -> main` は共通祖先を持つ通常 PR となる。

### 11.3 手順(凍結時に実施。設計のみ確定済み)

1. **凍結**: v2 candidate SHA を記録する(凍結タグまたは release
   decision record に pin)。凍結中は v2 への候補外 ticket
   landing を保留する。tree 同一性の比較対象はこの SHA に固定する。
2. **統合 merge commit**: parents = (`main` tip, 凍結 v2 SHA)、
   tree = 凍結 v2 SHA の tree と一致する commit を作成する。
   決定的な作り方:

   ```sh
   new="$(git commit-tree "$(git rev-parse <v2-sha>^{tree})" \
     -p <main-tip> -p <v2-sha> \
     -m "release-2-0-0: integrate v2 candidate (tree = v2, history preserved)")"
   git branch release-2-0-0 "$new"
   git push -u origin release-2-0-0
   ```

   `git merge` + tree restore で同等の merge commit を作っても
   よいが、結果の tree・parents・検証(11.4)は同一でなければ
   ならない。いずれの方法でも既存 commit の書き換え・
   force-push は行わない。`release-2-0-0` が既に存在する場合は
   新しい名前で作り直すか、内容が main tip と同一であることを
   確認してから進める。
3. **release PR**: `release-2-0-0 -> main` を作成し、release
   decision record(Issue/PR 本文)に凍結 SHA・統合 commit・
   検証結果を記録する。

### 11.4 検証不変条件(昇格前にすべて確認)

```sh
# tree が凍結 v2 candidate と完全一致
git rev-parse release-2-0-0^{tree}   # == git rev-parse <v2-sha>^{tree}
git diff --stat release-2-0-0 <v2-sha>   # 空であること

# main と v2 の両方が祖先として残る
git merge-base --is-ancestor <main-tip> release-2-0-0
git merge-base --is-ancestor <v2-sha>   release-2-0-0

# 第 1 親が main tip、第 2 親が凍結 v2 SHA であること
git rev-list --parents -n 1 release-2-0-0
```

- いずれかが不成立なら昇格しない。tree 不一致は v0.5.0 由来
  ファイルの混入または v2 差分の欠落を意味し、昇格 blocker。
- release PR の merge は明示的なユーザー承認を要する
  (release-class)。merge method は merge commit のみ。
- merge 後は `main` の新 tip が両系統を含むこと、公開バージョン
  (tag/GitHub Release/配布物)が §10.3 の独立状態を満たすことを
  確認して完了とする。

### 11.5 v2 の位置づけ

- v2 は凍結までの統合線であり続ける。ticket PR は number-only
  branch → `v2`(本 Issue #598 の PR を含む)。
- 安定版の release PR・`main` merge・tag/公開は現スレッドの
  明示承認まで実行しない。凍結・昇格・公開の実施は本契約の
  範囲外の別作業である。

## 12. 確定事項と残る未確定点

オーナー確定事項(2026-12-19 M0 + 2026-12-20 #590 監査決定):

- **v2 育成方針**: v0.5.0 は `legacy-v0-5` / `main` @ `71ac313`
  に凍結。v2 は `v2` ブランチで育て、安定版は §11 の非破壊
  昇格契約で `main` へ統合する。
- **最小依存方針**: HTTP は同期クライアント(`ureq`)のみ。
  非同期ランタイム・daemon を導入しない。
- **TUI 契約**: #592/#594/#593 が現行契約(§8)。
- **配布**: #595 の CI/release workflow と mise 互換 archive
  (§9)。version/tag/README 契約は #596。

解決済み(M0 残件):

- bridge port: `bridge.json` へ永続化、bind 失敗時のみ ephemeral
  退避(§5, §6)。
- 拡張配布: project-local 自動 export + load unpacked を通常
  経路とし、ストア公開は非目標(§1, §6)。
- join のデータ源: `atcoder.jp/contests/` HTML、問題ページ、
  kenkoooo の problem-models / submissions API(§5, §8)。

残る未確定点・別 Issue 管理:

- crate `version` と tag/release の対応契約 → #596。
- 共通 CI ルーターの上流実装(rebuildup/aude-skills#349)。
  実装後、または waiver 期限(2027-01-10)到達時に
  `scripts/ci-classify.sh` を委譲へ置換し、
  `quality-profile.yaml` の waiver を削除する → #601。
- Charon/AHC 等の拡張着手判断 → 安定版以降の別 Issue。

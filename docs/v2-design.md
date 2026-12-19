# ac v2 設計正本(M0)

Issue: #590 / Status: 承認済み(M0 確定 — 2026-12-19)
対象: v0.5.0(`main` @ `71ac313`、`legacy-v0-5` ブランチへ退避・凍結)からのゼロベース再構築の設計基盤。
本書は M0 で確定した「最小クレート構成・単一 CLI コマンド仕様・
single-package ワークスペース仕様・macOS/Windows 共通設計・新開発ルール」
を一つの正本として定める。

## 1. 目的と非目標

目的は一つだけである: 競技者が `mise` 等でプロジェクトローカルに導入し、
macOS / Windows の双方で、迷わず「ログイン → 問題準備 → テスト → 提出」を
完走できる道具を、最小・単純・一貫した構造で作る。

非目標(少なくとも M1 合格までは実装しない):

- Charon 静的解析、AHC 実験管理、対話リプレイ、常時観測 TUI
- 旧 v0.5.0 とのデータ・コマンド・レイアウト互換
- ブラウザ拡張のストア公開、OAuth、パスワード/CAPTCHA の代理処理

## 2. v0.5.0 の敗因と構造的再発防止

| v0.5.0 の敗因(実測) | v2 での構造的排除 |
| --- | --- |
| `daemon.rs` 550 KB + UDS IPC + 常駐プロセス | 常駐デーモンを廃止。loopback bridge はコマンド実行中だけ存在する in-process サーバ(§6) |
| `cli.rs` 7,520 行 / 18 enum、`tui/interaction.rs` 279 KB、TUI 計 778 KB | CLI は 8 コマンド・単一 enum。1 ファイル 500 行上限を CI で強制(§8)。TUI は M3 まで着手禁止 |
| 旧階層 CLI と新 CLI、`PerProblem`/`SinglePackage` の二重レイアウト併存 | コマンド体系 1 系統・ワークスペース構造 1 種類のみ。旧経路・互換層・移行コードを持たない(§4, §5, §8) |
| Charon 8 クレート等の過剰インフラがコアを密結合 | 拡張はコアと完全分離し、コアの人間実機ゲート合格まで着手しない(§7) |
| `docs/verification/` 565 ファイルの自動証跡、実機未検証 | 完了ゲートは人間の 5 分実機フローのみ。自動証跡の量産を禁止(§8) |
| 内部 ID・UNIX 時刻・未設定機能警告・Chrome 決め打ちの UX 露出 | CLI 出力契約を「結果・失敗箇所・次の一手」に限定(§4)。ブラウザ未検出時は URL を明示し既定ブラウザ以外へ無断フォールバックしない(§6) |

これらは「気をつける」ではなく、存在しない構造(デーモン、互換層、
複数レイアウト、複数クレート)として排除する。

## 3. クレート・ワークスペース構成

- **single-package**: ルート `Cargo.toml` は `[workspace]` を持たない
  単一 `[package]`(`ac`、bin)。`members = ["crates/*"]` 型の
  マルチクレート構成は採用しない。
- クレート数は **1**。機能は `src/` 配下のモジュール分割で表現する。
  目安のモジュール境界:

  ```text
  src/
    main.rs            # エントリのみ
    cli/               # 引数解釈・出力整形(コマンドごとに分割)
    atcoder/           # 問題取得・ケース・提出・結果 polling
    browser/           # loopback bridge・拡張 export・ブラウザ起動
    state/             # .ac/ の読み書き(JSON + atomic rename)
    credentials/       # credential store(0600)
    doctor/            # 環境診断
    resources/         # 同梱拡張 JS(include_str!/include_bytes!)
  ```

- 拡張(静的解析・AHC 等)を将来載せる場合も、まず**別リポジトリまたは
  別パッケージ**とし、single-package ワークスペースへのメンバー追加は
  オーナー承認を要する設計変更とする。
- 依存クレートは必要最小限とし、追加は「なぜ std/既存依存で不足か」を
  PR に明記する。CLI 引数は `clap`(derive)を想定。HTTP は**同期
  クライアントを第一候補**(`ureq` 等)とし、`reqwest`+`tokio` のような
  非同期ランタイムは導入しない。bridge の loopback サーバも同期・
  最小実装とする(§6)。

## 4. CLI コマンド仕様(単一系統)

人間向け既定出力は「結果・失敗箇所・次の一手」の 3 要素に限定する。
内部セッション ID・UNIX 時刻・未設定機能の警告を出さない。
機械可読性のため全コマンドに `--json` を用意する(人間既定はテキスト)。

| コマンド | 役割 | 主な出力/次の一手 |
| --- | --- | --- |
| `ac init [dir]` | ワークスペース初期化 | ルート `Cargo.toml`(既存があれば上書きしない)・`src/bin/`・`cases/`・`.ac/` を生成し、次は `ac join` と案内 |
| `ac doctor` | 環境診断 | 実行中バイナリのフルパス、PATH 上の競合(`ac` 名を持つ別物・PowerShell `ac` alias を含む)、ブラウザ検出、`.ac/` 書込可否、拡張状態を一覧 |
| `ac login` | AtCoder ログイン | ペアリング URL を必ず表示。ブラウザを開けた場合も同 URL を表示。未検出時は URL のみ提示し待機。完了時はアカウント名を表示 |
| `ac logout` | 資格情報破棄 | 削除した credential の種別のみ表示 |
| `ac join <contest \| problem>` | 問題準備 | 問題 URL/ID で文面・ケースを取得し `cases/<slug>/` と `src/bin/<slug>.rs` を生成。コンテスト指定(例: `abc350`)で配下の全問題を一括準備。終了済みコンテストは `/register` POST を投げず practice として扱う(§5)。次は `ac test` と案内 |
| `ac get [problem]` | 再取得 | 文面・ケースの更新。差分があれば変更ファイル一覧 |
| `ac test [problem] [--case N]` | ローカルテスト | 各ケースの pass/fail と最初の失敗 diff、実行コマンドを表示 |
| `ac submit [problem]` | 提出と結果確認 | 提出 → Turnstile 必要時は拡張 bridge 経由で token 取得 → 判定結果(AC/WA/…と実行時間)と結果ページ URL を表示 |

- グローバルフラグは `--json` のみ。設定ファイルは `.ac/config.toml`
  (あれば)で、CLI フラグが常に優先。環境変数は診断用(`AC_DEBUG`)
  に限定し、通常経路の挙動を変えない。
- 終了コード: 0=成功、1=ユーザ修正可能な失敗、2=環境/内部エラー。
  エラーは「何が失敗したか・なぜ・次に何をすればよいか」を 1-3 行で出す。

## 5. ワークスペース構造(single-package のみ)

ユーザープロジェクト配下に `ac` が触れるのは `.ac/` と、`ac` が
生成・管理する競技ファイル(`Cargo.toml`、`src/bin/`、`cases/`)だけ
である。ホームディレクトリ・PATH・シェル設定・グローバル領域には
一切書き込まない。

ユーザーの競技プロジェクトは **単一 `Cargo.toml` を持つ標準的な
Rust パッケージ**であり、`ac init` が生成する(既存の `Cargo.toml`
がある場合は上書きせず保護する)。問題ごとに `Cargo.toml` を作らない
(旧 `PerProblem` レイアウトへの回帰を禁止)。
解答は Cargo 標準の自動バイナリ認識に従い `src/bin/<slug>.rs` に
置くため、`cargo build`・`rust-analyzer`・`cargo test` がそのまま
成立し、依存クレート(`proconio` 等)はルート `Cargo.toml` で共有する。

```text
<project>/
  Cargo.toml            # ac init が生成(既存は上書きしない)。依存はここで一元管理
  Cargo.lock
  src/
    bin/
      <slug>.rs         # 問題 1 つ = 1 バイナリ(Cargo 自動認識)
  cases/
    <slug>/             # 問題 1 つ = 1 ディレクトリ
      problem.md        # 文面(取得時スナップショット)
      sample_1.in / .out
      ...
  .ac/
    config.toml         # 任意。workspace 名・既定問題・言語設定など
    bridge.json         # loopback bridge の port/service token(0600)
    credentials/        # REVEL_SESSION 等(0600、project-local)
    state.json          # join 済み問題・最終結果などの小さな状態
```

- レイアウトはこの 1 種類のみ。問題ごとの分割配置・単一ファイル配置の
  切替、旧レイアウトの読み込み・移行コードは存在しない。
- `ac join <contest>` はコンテストの全問題(AtCoder の contest 問題一覧に
  従う)を列挙し、各問題について `cases/<slug>/` と `src/bin/<slug>.rs`
  を一括生成する。既存の解答ファイルは上書きしない。
- コンテストが**終了済み**の場合、`ac join` は参加登録
  (`/register` への POST)を一切行わず、practice 相当として文面・
  ケース取得だけを行う。開いているコンテストに限り登録フローを
  実行し、登録済みかどうかは事前に確認する(旧実装で終了済み
  コンテストへの register POST が 403 になった事故の再発防止)。
- 状態は JSON + atomic rename で保存する。SQLite は導入しない
  (現規模で必要性が証明されていない)。
- `.ac/bridge.json` の port は初回に乱数決定して永続化し、bind 失敗時のみ
  ephemeral port へ退避してファイルを更新する(§6)。

## 6. macOS / Windows 共通設計

### 常駐デーモンの廃止

- UDS・名前付きパイプ・バックグラウンド常駐プロセスを一切使わない。
  すべてのコマンドは起動 → 処理 → 終了の stateless 実行。
- `ac submit` が Turnstile token を必要とする間だけ、プロセス内に
  `127.0.0.1` の HTTP bridge を立てる(寿命 = コマンド寿命、上限 ~110 秒)。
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
  の pairing で `REVEL_SESSION` を bridge へ POST し、ac は
  `GET /settings` で verify してから `.ac/credentials/` に保存する。
- `ac submit`: `.ac/bridge.json` の service pairing
  (`ac-service=<port>.<token>`)を拡張が `chrome.storage.local` に
  保持している前提で、Turnstile が必要なときだけ token を要求する。
  port が前回と同じなら再 pairing 不要。bind 失敗で port が変わった
  場合は service token も再生成し、`ac login` の再実行(その際表示
  される pairing URL に service pairing が同梱される)で再連携する。
- 拡張が未接続・browser が閉じている場合、submit は推測で進めず
  「拡張機能の接続が必要」という明確なエラーと次の一手(拡張の load
  unpacked 手順は `ac login` が提示)を返す。
- **表示してよい秘密と表示してはいけない秘密の境界**: 表示を許すのは
  loopback 限定・期限付きの pairing URL(fragment)だけである。
  これには port・短命 login token・権限を Turnstile token 中継に
  限定した service token が含まれ、アカウント credential ではない。
  一方、`REVEL_SESSION` 等の永続 credential、cookie 値、
  `.ac/bridge.json`・`.ac/credentials/` の内容は argv・stdout・
  stderr・ログ・TUI・リポジトリのいずれにも出さない。
  bridge は loopback bind・body size 上限・Host 検査・CORS origin
  制限を行う。
- **拡張機能側の視覚的ステータス**: 拡張は badge / popup /
  AtCoder ページ上の最小ステータス表示で「待機・接続済み・完了・
  エラー」を常時確認できるようにする(#590 の UX 要件)。ac 側の
  CLI 出力だけに状態を依存させない。
- **MV3 Service Worker スリープ対策(Chrome MV3 準拠)**:
  `http://127.0.0.1:<port>` への `fetch` は `host_permissions` が効く
  **Service Worker(`background.js`)** が担う(content script からの
  クロスオリジン `fetch` はホストページの CORS / Mixed Content /
  Private Network Access 制約でブロックされるため使わない)。
  スリープ中の Service Worker を即時起床させるため、`atcoder.jp` 上の
  content script が URL フラグメント(`#ac-turnstile=<port>.<token>`)
  またはページイベントを受け取った瞬間に `chrome.runtime.sendMessage`
  を送り、MV3 の仕様で Service Worker を即座に起床させる。
  `ac submit` は Turnstile 要求時にまず数秒(例: 3 秒)だけ拡張からの
  応答を待ち、応答がなければ 1 クリック起床用の `#ac-turnstile=` 付き
  URL を端末に表示(既定ブラウザが検出できていれば開く)して待機する。
  一定時間応答がない場合はハングせず、「拡張機能の接続が必要」の
  明確なエラーと次の一手を返す。

### プラットフォーム差分

- ファイルロックは `fs4` 等のクロスプラットフォーム実装を使い、
  Unix 専用 API・シグナル・パス前提(`/tmp`、`~/.config` 直書き等)を
  コアに持ち込まない。パスは `dirs`/`etcetera` 系または自前で
  macOS(`~/Library/Application Support` は使わず project-local のみ)
  /Windows(`%LOCALAPPDATA%` も原則使わない)双方を project-local に統一。
- `ac doctor` は実行ファイルの解決パスを表示し、PATH 競合
  (旧 `~/.cargo/bin/ac`、`/usr/sbin/ac`、Windows PowerShell の `ac`
  alias/関数)を検出して「どの `ac` が実行されるか」を明示する。
  Windows PowerShell では `ac` が `Add-Content` の alias であるため、
  検出時は ac 自身が profile を改変せず、利用者が取れる安全な解消案
  (フルパス指定、`mise exec -- ac`、mise shim を PATH 優先にする等)
  を具体的に案内する。
- ブラウザ起動は OS 標準機構(`open` / `cmd start` / PowerShell
  `Start-Process`)の薄いラッパに限定し、失敗時は URL 表示に留める。

## 7. コアと拡張の分離

- M1 の完了ゲートは「空ディレクトリ → `mise install` → `ac login` →
  `ac join` → `ac test` → `ac submit`(実 AtCoder アカウントで AC 確認)」
  を人間が無解説で 5 分以内に完走することのみ。
- Charon 静的解析・AHC・対話実行・TUI はこのゲート合格まで着手しない。
  拡張は別パッケージ/別リポジトリとして追加し、single-package の
  ワークスペース構成を拡張のために崩さない(§3)。
- TUI は M3 で、CLI コア実戦合格後にのみ、意味単位・常時操作/終了案内
  (`q`/`Ctrl+C`)付きの極小 UI として別モジュールに実装する。

## 8. 新開発ルール(強制)

1. **併存禁止**: 仕様変更は旧コマンド・旧レイアウト・旧経路を同一変更で
   削除する。非推奨期間・互換 alias・feature flag による旧経路温存を
   認めない。
2. **人間 5 分実機ゲート**: 各マイルストーンの完了条件は人間の実機
   フロー完走のみ。`docs/verification/` への自動証跡の量産を禁止し、
   証跡は人間が実行した 1 回分の記録(コマンドと結果)に限定する。
   ゲート未合格のまま次フェーズ・周辺機能へ進まない。
3. **構造肥大のハード上限**:
   - 1 ファイル 500 行超を CI チェックで禁止(テスト・生成物を除く)。
     超過時はモジュール分割で対応し、上限緩和は設計変更として扱う。
   - クレート数 1(single-package)を維持。workspace 化・追加パッケージは
     オーナー承認を要する。
   - 1 コマンドの実装が別モジュールへ波及する場合、責務境界(§3)に
     従って分割し、単一ファイルへの集約を禁止する。

## 9. 確定事項と残る未確定点

オーナー確定事項(2026-12-19):

- **v2 育成方針**: 現行 `main`(`v0.5.0`)は `legacy-v0-5` ブランチへ
  退避・凍結し、v2 は旧 `crates/`・旧 `docs/verification/` を含まない
  クリーンツリーの `v2` ブランチで育てる。M1 合格後に `main` へ
  切り替える。リポジトリ・`mise`/`crates.io` の配布先は継続し、
  2,043 ファイルの負債を物理的に切り離す。
- **最小依存方針**: HTTP は同期クライアント(`ureq` 第一候補)とし、
  非同期ランタイムを導入しない(§3)。

M1 着手時に最小構成で確定する残件:

- bridge の既定 port 採番方式(§5 の永続化 port の具体値域・衝突時
  手順の詳細)。
- 拡張の正式配布経路(現行は project-local 自動 export + load
  unpacked の暫定導入。ストア公開等は別途判断)。
- `ac join` が利用する AtCoder の問題一覧・登録状態の取得方法の
  最終確認(M1 の実装詳細)。

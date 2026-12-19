# ac v2 設計正本(M0)

Issue: #590 / Status: 提案(オーナー承認待ち)
対象: v0.5.0(`main` @ `71ac313`)を凍結したゼロベース再構築の設計基盤。
本書は M0 で確定すべき「最小クレート構成・単一 CLI コマンド仕様・
single-package ワークスペース仕様・macOS/Windows 共通設計・新開発ルール」
を一つの正本として定める。コード実装は本書の承認後にのみ開始する。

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
| `cli.rs` 7,520 行 / 18 enum、`tui/interaction.rs` 279 KB、TUI 計 778 KB | CLI は 7 コマンド・単一 enum。1 ファイル 500 行上限を CI で強制(§8)。TUI は M3 まで着手禁止 |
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
  PR に明記する。CLI 引数は `clap`(derive)、HTTP は `reqwest`(rustls)
  程度を想定するが、M1 着手時に改めて最小構成を確定する。

## 4. CLI コマンド仕様(単一系統)

人間向け既定出力は「結果・失敗箇所・次の一手」の 3 要素に限定する。
内部セッション ID・UNIX 時刻・未設定機能の警告を出さない。
機械可読性のため全コマンドに `--json` を用意する(人間既定はテキスト)。

| コマンド | 役割 | 主な出力/次の一手 |
| --- | --- | --- |
| `ac init [dir]` | ワークスペース初期化 | `.ac/` と最初の問題ディレクトリを作成し、次は `ac join` と案内 |
| `ac doctor` | 環境診断 | 実行中バイナリのフルパス、PATH 上の競合(`ac` 名を持つ別物・PowerShell `ac` alias を含む)、ブラウザ検出、`.ac/` 書込可否、拡張状態を一覧 |
| `ac login` | AtCoder ログイン | ペアリング URL を必ず表示。ブラウザを開けた場合も同 URL を表示。未検出時は URL のみ提示し待機。完了時はアカウント名を表示 |
| `ac logout` | 資格情報破棄 | 削除した credential の種別のみ表示 |
| `ac join <problem>` | 問題準備 | AtCoder の問題 URL/ID から文面・サンプル/テストケースを取得し `problems/<slug>/` を生成。次は `ac test` と案内 |
| `ac get [problem]` | 再取得 | 文面・ケースの更新。差分があれば変更ファイル一覧 |
| `ac test [problem] [--case N]` | ローカルテスト | 各ケースの pass/fail と最初の失敗 diff、実行コマンドを表示 |
| `ac submit [problem]` | 提出と結果確認 | 提出 → Turnstile 必要時は拡張 bridge 経由で token 取得 → 判定結果(AC/WA/…と実行時間)と結果ページ URL を表示 |

- グローバルフラグは `--json` のみ。設定ファイルは `.ac/config.toml`
  (あれば)で、CLI フラグが常に優先。環境変数は診断用(`AC_DEBUG`)
  に限定し、通常経路の挙動を変えない。
- 終了コード: 0=成功、1=ユーザ修正可能な失敗、2=環境/内部エラー。
  エラーは「何が失敗したか・なぜ・次に何をすればよいか」を 1-3 行で出す。

## 5. ワークスペース構造(single-package のみ)

ユーザープロジェクト配下に `ac` が触れるのは `.ac/` と
`problems/`(成果物)だけである。ホームディレクトリ・PATH・
シェル設定・グローバル領域には一切書き込まない。

```text
<project>/
  .ac/
    config.toml          # 任意。workspace 名・既定問題など
    bridge.json          # loopback bridge の port/service token(0600)
    credentials/         # REVEL_SESSION 等(0600、project-local)
    state.json           # join 済み問題・最終結果などの小さな状態
  problems/
    <slug>/              # 問題 1 つ = 1 ディレクトリ
      problem.md         # 文面(取得時スナップショット)
      main.rs            # 解答ソース(言語は config で選択)
      cases/
        sample_1.in / .out
        ...
      submit.log         # 直近の提出メタ(結果・時刻は表示用最小限)
```

- レイアウトはこの 1 種類のみ。問題ごとの分割配置・単一ファイル配置の
  切替、旧レイアウトの読み込み・移行コードは存在しない。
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
  場合のみ pairing URL を表示して再連携を求める。
- 拡張が未接続・browser が閉じている場合、submit は推測で進めず
  「拡張機能の接続が必要」という明確なエラーと次の一手(拡張の load
  unpacked 手順は `ac login` が提示)を返す。
- cookie 値・token・pairing secret を argv・stdout・stderr・ログ・
  リポジトリへ出さない。bridge は loopback bind・body size 上限・
  Host 検査・CORS origin 制限を行う。

### プラットフォーム差分

- ファイルロックは `fs4` 等のクロスプラットフォーム実装を使い、
  Unix 専用 API・シグナル・パス前提(`/tmp`、`~/.config` 直書き等)を
  コアに持ち込まない。パスは `dirs`/`etcetera` 系または自前で
  macOS(`~/Library/Application Support` は使わず project-local のみ)
  /Windows(`%LOCALAPPDATA%` も原則使わない)双方を project-local に統一。
- `ac doctor` は実行ファイルの解決パスを表示し、PATH 競合
  (旧 `~/.cargo/bin/ac`、`/usr/sbin/ac`、Windows PowerShell の `ac`
  alias/関数)を検出して「どの `ac` が実行されるか」を明示する。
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

## 9. オーナー承認を求める点

- 本書の全体方針(デーモン廃止・single-package・7 コマンド・
  JSON 状態・人間ゲート)の承認。
- 未確定の実装詳細(HTTP/CLI ライブラリの最終選定、bridge の既定
  port 採番方式、拡張の正式配布経路)は M1 着手時に最小構成で確定する
  前提でよいか。
- v2 の成果物を本リポジトリの `main` 系で育てるか、別リポジトリ/別
  ブランチ系とするか(凍結 `main` との関係整理)。

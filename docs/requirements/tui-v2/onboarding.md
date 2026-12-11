# 初回利用・導入・Windows対応契約

適用: [TUI v2 spec](spec.md)、#464（起動/help/初回操作）、#465（Windows）、#52（OS境界）、#292（配布）。既存のAC-18・AC-19・性能契約を維持する。TUIの実画面が美しくても、配布物の導入・起動・基本競技操作が成立しなければ利用者受入はFAILとする。

## 1. 起動とCLI help

| ID | 条件・操作 | 必須の結果 |
|---|---|---|
| UX-01 | インストール後の新規shell、`ac --version` | 意図した配布バイナリの版を返す。daemon起動なし。 |
| UX-02 | `ac --help` / `ac help` / `ac <group> --help` / `ac <group> <command> --help` | exit 0、stdoutへhelp、オフライン・認証なし・daemon停止でも動く。 |
| UX-03 | 引数なし `ac`、stdin/stdoutともTTY、human mode | `ac tui` と同じHomeへ。終了時に端末復元。ログイン・セッション作成を強制しない。 |
| UX-04 | 引数なし `ac`、非TTY、human mode | 簡潔なhelpをstdout、exit 0。TUIを起動せず、待機しない。 |
| UX-05 | `ac --json` でsubcommand欠落、未知command、引数誤り | 既存の機械向けusage/exit契約を維持。対話画面やhuman案内をJSONのstdoutへ混入しない。 |
| UX-06 | `ac doctor` | 実行ファイルのパス/版、実行OS/backend、daemon到達性、通常競技に必要なツール、解析専用の任意ツール、認証/clipboard/editorを分類。問題ごとに具体的な修復方法を示す。未使用の解析ツール欠落を通常競技のブロッカーにしない。 |

root help は「何のツールか」「最短の使い方」「用途別コマンド」「環境の確認」「さらに詳しいhelp」の順。subcommandは既存clap treeを正本とする。help例は実際の引数仕様から契約テストで検証し、架空のコマンドを記載しない。root help の最小内容（英文UI。日本語READMEも同じ意味）:

```text
ac — AtCoder competitive programming workspace

Get started
  ac                        Open the interactive workspace
  ac tui                    Open the interactive workspace
  ac get <problem URL>      Prepare a single problem for practice
  ac join abc486            Prepare a contest
  ac test abc486 c          Test a problem from any directory
  ac submit abc486 c        Preview, confirm and track submission
  ac login                  Sign in via the official login page
  ac doctor                 Check your environment

Commands
  contest / problem / algorithm   Practice and compete
  heuristic                       AHC experiments
  submit                          Preview and track submissions
  analyze                         Optional static analysis
  auth / session / daemon         Account and environment

More: ac <command> --help
```

例は最終実装のtarget resolutionに合わせる。CLIで問題を選択する必要がある例には実際の問題識別引数を明記する。ディレクトリ移動やac editを必須手順にしない。公式登録をquickstartの既定にしない。未実装/非対応commandは利用可能と説明しない。help表示を通信・daemon handshakeに依存させない。

## 2. TUI 初回導線

Homeは画面上部に製品名と目的、主操作に「Find a contest」「Open contest URL or ID」、次に「Recent contests」、補助に「Help & getting started」「Status & sign-in」。初回（session 0）には Find a contest にfocus、Practice はログイン不要と1行で説明。既存sessionは最近の作業を最初に選択可能。status/診断は主作業から分離。内部ID、daemon管理、詳細設定を第一画面の主操作にしない。

常時表示のfooterに Help (? または F1) / Commands (Ctrl+P)。テキスト入力中の ? は文字として扱い、F1 は非送信のhelpを開く。Help は overlay として元routeを維持、Escで元focus/入力/scrollを復元。初回Helpの先頭に「Find contest / Get problem → Practice → Save solution in your editor → Run tests」の具体的な順序と実際のキーを表示。続いて現在画面の操作一覧（action名、キー、有効/無効理由）、全体操作、CLI help、診断。表示とdispatchは同じAction Registryから導く。help/palette検索にIPCやネットワーク不要。認証切れ、workspace未選択、編集対象なし、sample未取得、daemon停止は状態を区別し、エラーだけでなく復旧actionとキーを表示。未入力項目のため操作できない場合は入力欄へ移動できる。詳細な用語解説は必要に応じて展開し、初回画面を説明書で埋めない。

## 3. Windows コマンド解決と配布

CLI名は ac のまま。PowerShellの `ac` は組み込み Add-Content alias（[Microsoft Learn: Add-Content](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.management/add-content)、[command precedence](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_command_precedence)）。PATH追加だけでは解消しない。実行前診断は `Get-Command ac -All`、`Get-Command ac.exe -All`、`ac.exe --version`。alias経由の `ac --help` を診断の第一手順にしない。

- Windows用配布物に動作する `ac.exe` を含める。binary-firstの導入経路を既存mise/pc-setupと整合。バージョンとSHA256を検証し、ユーザーPATHに正しい実行ファイルを登録する明示的手段を提供する。追加のRust/Cargoはac本体の導入要件にしない。
- PowerShellでは `ac.exe` を起点に、ユーザーが明示選択するshell integrationでacの解決を設定する。既定 Add-Content alias だけを対象とし、既存ユーザー定義・他alias・他のprofile内容は保持。衝突が既定以外なら中止して理由を表示。現在のsessionと新規shellの双方でGet-Commandの結果を検証。変更の解除・復元手段を提供。無断でprofile、execution policy、システムPATHを変更しない。導入時に競合を通知し、利用者に別名の暗記を要求しない。
- Windows native と WSL を別モードとして扱う。native ac.exe は native daemon/競技実行/credential/stateを用いる。WSLは選択したdistro内のLinux ac、toolchain、stateを用いる。WindowsからのWSL起動経路を提供する場合は明示選択されたdistro・binary・workspaceを使用し、argv、cwd/path変換、exit code、TTY、Ctrl+Cを保持。勝手にデフォルトdistroへ送信しない。二つの環境で同じsessionやauthを暗黙共有しない。
- native未対応の既存版ではhelp/doctor/READMEに制限を明記し、WSL内の導入・起動手順と `ac.exe` の診断手順を示す。動作しないnativeバイナリを通常競技用と宣伝しない。

## 4. Windows native の実装境界

ADR-0006のPhase 2を#465/#52の対象として具体化する。既存Unixを維持し、nativeのIPCにローカルNamed Pipeを採用する方向とする。実装前に短いADRで安全性と実環境の成立性を確認し、Named Pipe採用不可の場合のみ根拠付きで変更。UIとIPCの上位message/handshake/job契約は変えない。

| 境界 | 必須の挙動 |
|---|---|
| IPC/daemon | ユーザー単位endpoint、現在のuser SIDを境界にアクセス制限、remote接続拒否、既存version handshake、spawn-on-demand、同一user/state rootで単一daemon、停止/再起動、stale endpoint回復。別userの接続拒否を負例で確認。 |
| Process | Job Object等のOSの子孫プロセス管理でtest/analysisのtimeout/cancel時に対象jobの全子孫を停止、無関係processをkillしない。daemon終了後の残留なし。 |
| Data/path | user-local state、既存SQLite/file所有権。空白・日本語・非ASCII・長いpath、CRLF、Windows絶対path、workspace adoptを検証。argvをshell文字列に連結しない。 |
| Credential | ac管理のsession credentialはproject-local owner-only file(ADR-0019)を使用し、OS credential storeにはアクセスしない。平文の不用意な公開・ログ漏洩は禁止、認証不要の練習を阻害しない。 |
| Terminal/editor/clipboard | Windows TerminalのConPTYを含む実TTYでresize、UTF-8、日本語、入力、Ctrl+C、外部editorへの移行/復帰、clipboardを検証。normal/exceptional exitで端末復元。 |
| Analysis/toolchain | 競技の通常機能にCharon必須としない。native解析の実行環境が未対応なら機能単位で明示、WSL解析との混在は明示選択と既存snapshot/provenance契約に従う。 |
| Release | Windows向け実行ファイルを配布前に同じバイト列で検証。Windows nativeの機能範囲はREADME・doctor・help・release notesで一致。CI compile成功のみをnative対応の証拠にしない。 |

## 5. 追加の受入

| ID | 証拠 |
|---|---|
| U01 | クリーンな配布物導入 → 新shell → ac --version / --help / doctor / bare ac。macOS、WSL2、Windows native。バイナリパスと版・shellを保存。nativeはPowerShell 5.1/7、cmdを含む。 |
| U02 | 既定alias競合、未導入、誤版/重複PATH、ユーザー定義aliasを含む負例。既定aliasのみ明示統合で解決、ユーザー定義保持、解除後復元。 |
| U03 | オフライン・daemon停止・認証なしでroot/subcommand help。TTY/pipe/JSON/invalid argsの終了コードと出力。 |
| U04 | 利用者に操作手順・内部用語を事前に教えず、配布物から起動し、画面/helpだけで匿名practice→問題選択→既存editorで保存→テスト→resume（ケース準備・解析は自動）を実行。画面/操作traceを残し、操作の発見不能による停止0件。失敗時に復旧できること。手順付き自動E2Eだけで発見性を合格にしない。 |
| U05 | native/WSLのmode、パス・state分離、job cancel、資格情報、端末復元、異常時の復旧、fixture提出。実Windows TTYと配布物からの証拠が必須。 |
| U06 | READMEの最上部にOS別導入、実行名、起動、help、匿名練習、Windows aliasの対処と対応範囲を掲載。コマンド例が実行可能であることを確認。 |

T02/T03/T06はUX-01〜06とHelp導線に従う。#464は横断契約、#465は独立したnative/配布workstream。T07はU01〜06を既存acceptanceに加え、Windows実用経路と初回利用を個別のblocking gateとして判定する。既存freezeは変更せず、v0.4.0をWindows対応済みと表示しない。低資源環境の安全性と既存性能契約は維持し、Windows固有の絶対性能目標は基準機で実測して正本化する。main統合は明示承認まで禁止。

## 6. 日常操作の優先順位

公式接続なしでも、ローカル作業単位の作成から手動ケースでのテストまでが同じ開始導線で成立する（#496 D1、[local-first.md](../local-first.md) §2/§3）。Find contest / Get problem は公式接続の入口の一つであり、唯一の入口ではない。部品が欠けた状態（specなし、ケースなし、提出先なし）の表示と回復は local-first.md §2.2 の部分成立表に従う。

[問題中心の操作契約](problem-first.md) が公開コマンドとquickstartの最終正本。v2のroot helpでは `ac get <problem>`、`ac join <contest>`、`ac test`、`ac submit` 等の短い経路を優先する。Homeには単独問題取得を一次操作に追加し、既知の問題cwdでは直接その問題を開く。

## 7. 認証の通常経路

利用者に開発者ツールを開かせたりREVEL_SESSIONの場所や値を調べさせたりしない。CLIの `ac login` とTUIの Sign in は同一の認証use caseに接続する。既存 auth import は明示的な高度な復旧・互換経路としてのみ残す。通常helpにcookieコピーを案内しない。

1. acが公式ログインページ https://atcoder.jp/login をユーザー操作可能なブラウザで開き、「AtCoderでログインしてください。完了するとacへ戻ります。キャンセル: Ctrl+C」と表示。既に有効なac認証があればアカウント名を表示し完了。
2. 公式ページで利用者が通常通り認証（必要ならCAPTCHA等）。acはパスワードを取得/保存/代理入力せず、CAPTCHAを迂回しない。公式OAuth等が実際に存在し使用可能ならその正式フローを優先する。存在を仮定しない。
3. 正式APIがない場合はユーザーが明示して開始したac専用の分離ブラウザコンテキストで公式ログインを実行し、成功後にそのコンテキストのAtCoder用セッションのみを公式ドメイン・期限等を照合して安全に引き継ぐ。実装は現行サービスの仕様・利用条件を調査して適法かつ実動するブラウザ連携をADRで決定。既存ブラウザの全cookie DB探索、秘密復号、他サイトのcookie取得、通常ブラウザへの無断拡張注入、全ブラウザプロファイルの保存は禁止。公式ログインが成立しない環境では理由と具体的な復旧経路を提示。架空のOAuth callbackやブラウザからのcookie自動取得を成功扱いしない。
4. 現行の公式認証確認経路でアカウントを検証、project-local credential store(ADR-0019)へ保存、成功したアカウント名を表示し一時ブラウザ資源を片付ける。失敗/キャンセル/timeout時は新規credentialを確定しない。cookie値、password、ブラウザsession dataをstdout/stderr、logs、履歴、capture、repoへ出さない。必要なsecret取扱いは既存daemon credential契約を維持。
5. 認証要求で停止した操作は元の対象に戻る。読み取り・準備は安全に再開できるものだけ再試行。提出は新preview・明示承認を保持し、ログイン完了から自動POSTしない。認証期限切れ時も同じsign-in flowへ。ログアウトは既存credentialとacの専用認証状態を破棄。ユーザーの通常ブラウザの他サイトやログイン状態は変更しない。

Windows/macOS/Linux/WSLのブラウザ起動・credential保存・戻り方を実機検証する。WSLでWindowsのブラウザを使う場合は明示した連携境界でacの認証コンテキストだけを安全に扱う。新規ブラウザ依存を導入する場合はその取得・セットアップも初回ログイン導線に含め、CLI本体の起動・匿名練習を重くしない。期限切れ、CAPTCHA、ユーザー取消、ネット断、credential file障害(権限不正・破損)、既存認証、複数アカウントの負例を持つ。ログイン機能の実サービス検証は利用者自身の公式ページ操作を必要とし、秘密の取得や自動入力による代替は禁止。

U07: 新規stateで `ac login` / TUI Sign in → 公式ページで通常ログイン → acでアカウント表示 → 次回起動でも認証有効。開発者ツール、cookieコピー・貼付、手動token設定各0回。実公式ログインの証跡とfixtureでの異常系を分離し、未実施なら未達。auth実装の技術成立は実機スパイクで証明し、通常利用の手動cookieへの回帰を認めない。

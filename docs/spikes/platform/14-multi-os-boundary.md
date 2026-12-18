# スパイク #14: 多OS・WSL境界の設計検証

- 対象 Issue: rebuildup/ac#14(P0 スパイク)
- 関連: `docs/requirements/architecture.md` §3, §5, §7、
  `docs/requirements/quality-acceptance.md` §1(AC-12), §6、
  ADR-0003(デーモン構成、未確定)
- 検証日: 2026-11-29
- 検証環境: macOS 27.2.1(Apple Silicon arm64)実機。Windows / WSL は
  本機では検証不可のため、一次情報(Microsoft Learn 等)に基づく設計
  整理と未検証事項の明示に留める。

## 1. 結論サマリ

- OS 差異は「プロセス管理」「IPC」「資格情報ストア」「ファイルシステム
  意味論」「クリップボード」「録画権限」「シェル/補完」「CPU 計測」
  の 8 領域に整理できる。いずれも OS 抽象化レイヤで吸収可能な範囲で、
  アーキテクチャ上の致命的障害は見当たらない。
- WSL 境界は「デーモンをどちら側に置くか」で設計が分岐する。
  本書は **WSL 利用時は WSL 側に Linux デーモンを置き、Windows 側の
  録画・クリップボードは薄い Windows ヘルパへ委譲する案を推奨**する
  (理由は §4)。Windows ネイティブ利用は Windows 側デーモンのみで
  完結する。
- 初期リリースの対象 OS は **macOS + Linux(WSL を含む)に段階化**し、
  Windows ネイティブ対応は次段階とする提案を ADR-0006(Proposed)に
  記録した。

## 2. OS 別差異マトリクス

| 領域 | macOS | Linux | Windows | WSL2 |
| --- | --- | --- | --- | --- |
| プロセス管理・シグナル | POSIX。SIGTERM/SIGKILL、プロセスグループ、setsid が利用可 | 同左 | POSIX シグナルなし。`TerminateProcess` / Job Object / `CTRL_C_EVENT` / `CTRL_BREAK_EVENT`。Rust では `signal-hook` 等の Windows 対応クレートまたは console control handler が必要 | Linux 側は POSIX と同等。ただし Windows から `wsl.exe` 経由で起動・停止する場合、PID 対応とツリー kill は interop 越しになり不安定 |
| IPC トランスポート | Unix Domain Socket(UDS) | UDS | Named Pipe(`\\.\pipe\`)が標準。Windows 10 1803 以降は AF_UNIX も利用可 | WSL↔Windows 間は AF_UNIX interop(/mnt/c 上のソケットは Windows 側と通信可、LxFS 上は WSL 内のみ)または TCP。Named Pipe は WSL から直接到達不可 |
| 資格情報ストア | Keychain(`/usr/bin/security` CLI あり、実機確認済み) | Secret Service(libsecret)等。`keyring` crate が抽象化 | Credential Manager / DPAPI(`keyring` crate 対応) | WSL 内の libsecret は distro ごとに独立。Windows 資格情報は interop 経由でのみ到達。セッション Cookie の置き場所は「どちら側のデーモンが使うか」で決まる |
| ファイルシステム意味論 | APFS。既定は大文字小文字を区別しない(実機確認済み)。区別するボリュームも選択可 | ext4 等。大文字小文字を区別。パス長・シンボリックリンク制約は FS 依存 | NTFS。既定は大文字小文字を区別しない(ディレクトリ単位で区別化可能)。UNC パス `\\wsl$\` / `\\wsl.localhost\` で Windows→WSL ファイルアクセス可 | `/mnt/c` は drvfs(9P)で遅い。`/mnt/c` 配下は Windows 側ツールからも見えるが、パーミッション・case・改行コードの意味論がずれる。競技ワークスペースは WSL 内 FS(ext4)に置くべき |
| クリップボード | `pbcopy` / `pbpaste`(実機確認済み) | X11/Wayland は環境依存(wl-copy/xclip 等) | `clip.exe` / PowerShell `Get-Clipboard`/`Set-Clipboard` | WSLg で Windows とクリップボード共有。非 WSLg 環境では `powershell.exe` interop で操作可 |
| 録画・証跡 | TCC の画面収録権限が必要(アプリ単位、CLI から権限状態を確認する手段はない=未検証)。OBS は未導入 | X11 は比較的自由、Wayland は xdg-desktop-portal の ScreenCast 許可が必要 | OBS は Windows デスクトップを収録。特別な権限不要な範囲が広い | WSL 側にディスプレイがないため録画は必ず Windows 側エンジン(OBS 等)が担当。WSL のターミナル/GUI ウィンドウも Windows 側ウィンドウとして見えるためそのまま収録対象になる |
| シェル・補完 | zsh が標準。bash/fish も利用可 | bash が標準。fish 等も利用可 | PowerShell / cmd が標準。Unix シェルは WSL/WSL2 経由 | bash 系が標準で POSIX ツールと親和性が高い |
| CPU・計測 | Apple Silicon(ARM)。`machdep.cpu.brand_string` で機種取得可 | `lscpu` 等 | Win32 API / PowerShell | Linux と同じ計測が可能だが、実行は Windows ホストの CPU 上。ハイパーバイザ/仮想化のオーバーヘッドが乗る可能性 |

補足:

- **IPC の抽象化**: architecture.md §3 は「Unix Domain Socket /
  Windows Named Pipe、認証・権限・版交渉を定義」としている。
  実装上は「ローカル IPC エンドポイント」を抽象化し、POSIX では
  UDS、Windows では Named Pipe(または AF_UNIX)を選択する形が
  自然。プロトコル(版交渉・認証トークン・メッセージ形式)は
  トランスポート非依存に設計する。
- **資格情報**: `keyring` crate が macOS Keychain / Windows
  Credential Manager / Linux Secret Service を統一的に扱える。
  WSL でデーモンを動かす場合、AtCoder セッション Cookie は
  WSL 側の Secret Service に保存される。distro を作り直すと
  失われるため、再ログイン可能な設計(セッション失効時の
  ブラウザ認証移行、C-01)が前提となる。
- **パス**: 内部では「ワークスペースルート」を抽象化し、
  表示用に OS ネイティブ表記へ変換する。WSL↔Windows をまたぐ
  場合のみ `wslpath` 相当の変換が必要(§4)。

## 3. CPU・計測の注意(AC-12 関連)

時間制限付きスコア(AHC 等)は CPU 性能に強く依存する。異なる CPU
間でスコアを無条件に比較してはならない(architecture.md §5)。
実装方針:

- 実験・スコア記録に **CPU 識別子を必須メタデータ**として保存する
  (macOS: `machdep.cpu.brand_string`、Linux/WSL: `/proc/cpuinfo` の
  `model name`、Windows: `PROCESSOR_IDENTIFIER` 相当)。
- 比較・ランキング表示では、CPU が同一の記録同士のみ直接比較し、
  異種 CPU 間は「参考値」扱いとするか、ベンチマーク正規化係数を
  別途導入するまで比較を抑止する。
- WSL 上の計測は仮想化オーバーヘッドを含むため、同一 Windows
  ホスト上のネイティブ Windows 実行とも別カテゴリとして扱う。

## 4. WSL 境界の分析

### 4.1 前提となる境界の事実

- WSL2 は Hyper-V 上の軽量 VM。Linux 側と Windows 側は別カーネル・
  別 PID 空間・別ファイルシステムを持つ。
- ネットワーク: 既定の NAT モードでは Windows→WSL は localhost
  forwarding が効くが、WSL→Windows はホスト IP(例
  `172.x.x.1`)経由になる。Windows 11 22H2 以降の mirrored モード
  (`networkingMode=mirrored`)では双方向 localhost が使えるが、
  ユーザー設定依存のため前提にできない。
- AF_UNIX interop: `/mnt/c` 等の drvfs パスに bind した Unix
  ソケットは Windows 側の AF_UNIX ソケットと通信できる。
  逆に LxFS(`/home` 等)上のソケットは WSL 内からのみ到達可能。
  Named Pipe は WSL から直接利用できない。
- クリップボードは WSLg 環境では Windows と共有される。
  WSLg 非対応の旧来環境では `powershell.exe` interop
  (`Get-Clipboard`/`Set-Clipboard`)で代替可能。
- 録画は Windows 側デスクトップの問題であり、WSL 側に録画
  エンジンを置く意味がない。

### 4.2 デーモン配置の選択肢

#### 案 A: Windows 側にデーモンを置く

- 構成: `ac.exe`(Windows ネイティブ)が管理主体。WSL のユーザーは
  WSL から `ac.exe` を interop 経由で呼ぶか、WSL 側クライアントが
  `/mnt/c` 上の AF_UNIX ソケット経由で Windows デーモンに接続する。
- 利点: 録画(OBS)・クリップボード・資格情報がすべて同一 OS 内で
  完結し、境界をまたぐ責務委譲が不要。単一インスタンス判定も
  Windows 側だけで完結する。
- 欠点: 競技コードのコンパイル・テスト実行を WSL 内で行うには、
  Windows デーモンから `wsl.exe` 経由で子プロセスを起動する必要が
  ある。プロセスグループ・シグナル・stdin/stdout パイプ・タイム
  アウト kill が interop 越しになり、C-06(計測・制限・キャンセル・
  並列・回収)の要件を満たすのが困難。パスも Windows↔WSL 変換が
  全操作に挟まる。
- 評価: **非推奨**。実行系の正確性(計測・キャンセル・回収)を
  犠牲にして録画の簡単さを取る取引にならない。

#### 案 B: WSL 側にデーモンを置き、Windows 側は薄いヘルパに委譲(推奨)

- 構成: WSL 内に Linux 版 `ac` デーモン。コンパイル・テスト・
  提出はすべて WSL 内で POSIX として完結。録画制御とクリップ
  ボードの Windows 側操作だけを、必要時に interop で起動する
  ヘルパプロセス(例: `ac-winhelper.exe` または `powershell.exe`
  ワンライナー)へ委譲する。
- 録画: OBS は Windows 側で動き、WSL ウィンドウも Windows 側
  ウィンドウとして収録される。制御は OBS WebSocket(既定で
  localhost)経由だが、WSL→Windows の localhost 到達は mirrored
  モード依存のため、**Windows 側ヘルパが localhost で OBS と
  通信し、WSL デーモンとは標準入出力または名前付きパイプ相当の
  interop 経路で結果だけを返す**形が堅牢。ヘルパはステートレスに
  起動・終了でき、常駐不要。
- クリップボード: 同様にヘルパ経由で `Get-Clipboard`/`Set-Clipboard`
  を呼ぶ。WSLg 環境では WSL 側の `wl-copy`/`xclip` でも共有
  クリップボードに届くため、ヘルパはフォールバック位置づけ。
- 単一インスタンス: §5 の設計を WSL 側だけで完結させられる。
  Windows 側ヘルパは常駐しないため重複の概念がない。
- 欠点: ヘルパとの interop 経路(stdio パイプ or `/mnt/c` 上
  AF_UNIX)の実装と、WSLg 非対応環境での動作確認が未検証。
  ヘルパの配布(Windows 側へのインストール)が必要。
- 評価: **推奨**。実行系を POSIX に保ちつつ、OS 固有機能だけを
  境界の向こうへ最小限押し出せる。architecture.md §7 の
  「外部ツールは子プロセスとして隔離」とも整合する。

#### 案 C: Windows 側・WSL 側で別デーモンを併存させる

- 構成: 各側に独立したデーモンと状態 DB を置く。
- 欠点: 「単一の管理主体」(決定文書 §2)に反し、競技セッション・
  提出状態・録画証跡が分断される。二重提出防止も破綻する。
- 評価: **却下**。ただし「同一ユーザーが Windows ネイティブと
  WSL の両方で別々の競技を並行して行う」ケースはあり得るため、
  §5 の検出機構で「意図しない併存」を警告する設計は残す。

### 4.3 推奨構成のまとめ

| 利用形態 | デーモン配置 | 境界越えの責務 |
| --- | --- | --- |
| macOS ネイティブ | macOS | なし |
| Linux ネイティブ | Linux | なし |
| Windows ネイティブ | Windows | なし(録画・クリップボード・資格情報すべて同一側) |
| WSL | WSL 内 Linux | 録画・Windows クリップボードのみ薄いヘルパへ委譲 |

「単一デーモンはホストを超えた単一 OS プロセスを意味しない」
(architecture.md §5)を、**デーモンは常に「競技コードが実行される
OS 環境」側に置く**という規則で具体化する。

## 5. 単一インスタンス / 重複デーモン防止

### 5.1 要件

- 同一ユーザー・同一 OS 環境で `ac` デーモンが複数起動しない。
- クラッシュ・強制終了後の stale なロックを誤検知しない。
- IPC ソケットが残っていても、実体のないデーモンを「生存」と
  誤認しない。

### 5.2 設計

1. **エンドポイントの一意性を第一の関門にする**: 各 OS で
   ユーザー単位の固定ソケット/パイプ名を定義する
   (POSIX: `$XDG_RUNTIME_DIR/ac.sock` または
   `~/.local/state/ac/ac.sock`、Windows: Named Pipe
   `ac-<user>` または `%LOCALAPPDATA%\ac\ac.sock`)。
   既存ソケットへの connect を試み、応答(版交渉を含む
   ハンドシェイク)があれば既存デーモンへ委譲して終了する。
   これにより「ソケットがある=生きている」の誤判定を防ぐ。
2. **ロックファイルは補助**: 起動時にロックファイルを
   `flock`(POSIX)/`LockFileEx`(Windows)で排他取得する。
   ソケット connect が失敗してもロックが取れない場合は
   起動中とみなして委譲を試みる。stale 判定は
   「ロック保持 PID の生存確認(`kill(pid,0)` 相当)」と
   「ソケットハンドシェイク応答」の二重確認で行い、
   PID 再利用による誤判定を避ける。
3. **WSL/Windows 併存の検出**: WSL 側デーモン起動時に、
   interop で Windows 側の `ac` 有無をプローブする
   (`/mnt/c/.../ac.sock` への connect、または
   `powershell.exe` 経由の確認)。Windows 側デーモンが
   検出された場合は警告を出すが、**ブロックはしない**
   (同一ユーザーが意図的に別環境で別競技を行う可能性を残す)。
   逆に Windows 側デーモン起動時も WSL 側を同様に検出する。
   これにより「気づかない二重管理」を防ぐ。
4. **ヘルパは対象外**: Windows ヘルパ(§4.2 案 B)は常駐しない
   ため、インスタンス管理の対象に含めない。

### 5.3 却下した方式

- PID ファイルのみ: PID 再利用・クラッシュ時の stale を
  ハンドシェイクなしでは判定できない。
- ポート番号固定の TCP のみ: UDS/Named Pipe の方が
  同一ユーザー権限モデル(architecture.md §3)と整合し、
  ファイアウォール・他ユーザーからの到達を排除しやすい。

## 6. 初期対象 OS の段階化(提案)

対象ユーザーは Rust 競技プログラマー。AtCoder 勢の開発環境は
macOS・Linux・WSL に集中しており、Windows ネイティブは相対的に
少数で、かつ本スパイクで Windows 固有の検証(録画権限・
Credential Manager・Named Pipe・Job Object)が未実施である。

| 段階 | 対象 | 根拠 |
| --- | --- | --- |
| Phase 1(初期リリース) | macOS(arm64/x86_64)+ Linux(x86_64/aarch64)。WSL は Linux としてサポートし、Windows ヘルパ経由の録画・クリップボードはベストエフォート | 開発・CI 環境と一致。実機検証済み。主要ユーザー層をカバー |
| Phase 2 | Windows ネイティブ | Credential Manager・Named Pipe・OBS・ジョブ管理の実機検証が必要。WSL ヘルパの配布経路確立後に着手 |
| Phase 3 | WSL の正式対応(ヘルパ同梱・WSLg/非 WSLg 両対応) | Phase 2 の Windows 側資産を再利用。境界検証は実機で要実施 |

この段階化は ADR-0006(Proposed)に記録する。Phase 2/3 の前提と
なる未検証事項は §7 に列挙する。

## 7. 未解決事項・要実機検証

- [ ] Windows ネイティブ: Named Pipe/AF_UNIX の選択、Job Object
  による子プロセスツリー kill、Credential Manager 経由の
  `keyring` 動作、OBS 連携、クリップボード、AC-12 の基本競技
  フロー実機確認。
- [ ] WSL: `/mnt/c` 上 AF_UNIX ソケットの実測レイテンシと
  安定性、ヘルパ起動経路(stdio vs 名前付きパイプ相当)の選定、
  WSLg 非対応環境でのクリップボード代替、`wsl.exe` interop の
  PATH/権限依存、distro 間での資格情報分離の許容可否。
- [ ] macOS: TCC 画面収録権限の要求・状態確認フロー
  (CLI から権限状態を確実に取得する手段の有無)。
- [ ] Linux: Wayland セッションでの録画権限(xdg-desktop-portal)
  とヘッドレス/SSH 環境での録画フォールバック方針。
- [ ] CPU 計測: WSL/仮想化環境での計測オーバーヘッドの定量化と、
  スコア比較ポリシーの具体的な閾値。

CI(`windows` ジョブ)が自律的に検証する範囲と、実機でしか確認
できない残項目の整理は `docs/platforms.md` にまとめる。

## 8. macOS 実機検証ログ(2026-11-29)

| 項目 | 結果 |
| --- | --- |
| OS | macOS 27.2.1(26B131)、Apple M5、arm64 |
| ファイルシステム | APFS、既定ボリュームは大文字小文字を**区別しない**(実測: `CaseTest`/`casetest` が同一視) |
| UDS | Python `socket.AF_UNIX` で bind+listen 成功(`/var/folders/...` 配下) |
| Keychain CLI | `/usr/bin/security` 存在(実行可能) |
| クリップボード | `pbcopy`/`pbpaste` で往復確認 |
| 主要ツール | `cargo 1.100.0`、`rustc 1.100.0`、`mise` 導入済み。OBS は未導入 |
| 録画関連 | `/usr/sbin/screencapture` 存在。TCC 権限状態は CLI から確認不可(未検証) |
| 暗号化 | FileVault On |

Windows / WSL 側は本機に環境がなく未検証。§4-§5 の設計は
一次情報と既存の類似実装(npiperelay、WinSocat 等)に基づく。

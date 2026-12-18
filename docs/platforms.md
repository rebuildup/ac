# プラットフォーム対応状況

`ac` の対象 OS と、各 OS で現在検証済み・未検証の範囲をまとめる。
段階化の決定は ADR-0006(Proposed)、境界設計の根拠は
`docs/spikes/platform/14-multi-os-boundary.md` を参照。

## 対象プラットフォーム(Phase 1)

| OS | 状態 | 備考 |
| --- | --- | --- |
| macOS(arm64 / x86_64) | 対象。実機検証済み | スパイク #14 §8 に検証ログあり。GitHub Release にバイナリアセットあり |
| Linux x86_64 | 対象。CI で検証 | `ubuntu-latest` の check ジョブ。GitHub Release にバイナリアセットあり |
| Linux aarch64 | 対象。CI で検証 | バイナリアセットなし。`cargo install` 等のソース導入経路 |
| WSL2 | Linux としてサポート | POSIX 側は Linux と同一。linux-x64 アセットを WSL 内で利用可能。ただし WSL 固有の差異(§WSL の注意)は実機検証が残る |
| Windows x64 ネイティブ | Phase 2(未サポート)。named pipe IPC 実装済み(#465)・CI コンパイル検証済み・GitHub Release にバイナリアセットあり | 実機未検証のため正式サポート対象外。実機検証完了までは WSL2 経路を推奨 |
| Windows ARM64 | 対象外 | アセットなし。WSL またはソース導入経路 |

## CI による Windows 検証

`.github/workflows/ci.yml` の `windows` ジョブは `windows-latest`
(Windows Server + MSVC)上で `cargo fmt --check`、
`cargo clippy --workspace --all-targets -- -D warnings`、
`cargo test --workspace` を実行する。既存の `check` ジョブ
(ubuntu-latest)とは独立しており、Windows 側の結果は Phase 1 の
リリースゲートに含めない。

このジョブが保証するのは「Windows でコンパイルでき、cfg で
fail-closed した unix 専用部分を除いてテストが通る」ことまで。
#465 以降、デーモン IPC は Windows Named Pipe として実装済みで、
publish workflow の `binaries-windows` ジョブが
`x86_64-pc-windows-msvc` のリリースアセット
(`ac-x86_64-pc-windows-msvc.zip` + `.sha256` sidecar)を
生成する。ただし実機での IPC・資格情報・録画連携は未検証で
あり、§実機検証チェックリスト の対象である。windows-arm64
(`aarch64-pc-windows-msvc`)は CI 検証済み toolchain がない
ためアセット対象外とする。

## 既知の Windows / WSL 制約

コード上の現状を列挙する。いずれも Phase 2 以降で解消する
予定の seam であり、fail-closed(コンパイルは通るが実行時に
明示的に失敗する)になっている。

### IPC / デーモン

- トランスポートは Unix Domain Socket(POSIX)と Windows Named
  Pipe(#465)の 2 系統で、`ac-ipc::transport` の
  `EndpointStream` / `EndpointListener` seam の後ろに実装される。
  プロトコル・サーバ・クライアント層は transport を区別しない。
  endpoint path(`<project>/.ac/ac.sock`)は Windows では
  パスのハッシュから導いた pipe 名(`\\.\pipe\ac-<hash>`)に
  対応付けられ、プロジェクトごとの private endpoint を維持する。
- `peer_uid` は Linux(`SO_PEERCRED`)と macOS/BSD
  (`LOCAL_PEERCRED`)、および Windows(ピアプロセスの token SID を
  ハッシュ化した同一ユーザ判定)を実装。他の unix では
  `Unsupported` を返す fail-closed。それ以外の OS では transport
  自体が存在しない。
- 単一インスタンスは POSIX では `fs4` の byte-range lock、
  Windows では名前付き mutex + PID ファイルの併用(#465)。
  stale 判定の `pid_alive` は unix の `kill(pid, 0)` 相当と
  Windows の `OpenProcess` + 終了コード照会の両方を持つ。
- Phase 1 の UDS endpoint は所有プロジェクトの `.ac/ac.sock`
  に固定される(#480)。`sun_path` 長を超える canonical path
  ではユーザー共通領域へ fallback せず失敗する。WSL では
  `/mnt/c` 配下のプロジェクトを使うと path 長・権限差で
  endpoint 作成に失敗し得るため、競技ワークスペースは WSL 内
  FS に置く前提を維持する。
- Windows では byte-range lock を使わない mutex 方式のため、
  POSIX で問題になる mandatory lock 下の holder PID 読み取り
  (`ERROR_LOCK_VIOLATION`)は発生しない設計になっている。

### ジョブ実行(C-06)

- unix では子プロセスをプロセスグループリーダーとして起動し、
  キャンセル・タイムアウト時に `killpg` でツリーごと kill する。
- Windows では `Child::kill` による直接の子のみの終了に留まる。
  孫プロセス以降は残る。Job Object によるツリー kill は
  Phase 2 の seam として `runner.rs` に明記済み。
- `wait4` クレートは Windows でも API を持つが、CPU 時間・
  最大 RSS の計測値はプラットフォーム依存で、Windows での
  計測精度は未検証。

### 資格情報・クリップボード・録画

- ac 管理の AtCoder session credential は project-local の
  owner-only file(`<project>/.ac/credentials/`)に保存し、OS の
  資格情報ストアは使わない(ADR-0019)。外部 credential service を
  呼ばないため、OS の認証ダイアログ・承認待ち・timeout は発生しない。
  Windows/WSL でも同じ契約が成立する。
- `ac problem copy` のクリップボードは macOS=`pbcopy`、
  その他=`wl-copy`/`xclip`/`xsel` を試し、`$AC_CLIPBOARD` で
  上書き可能。Windows では既定候補がいずれも存在しないため、
  `clip.exe` 等を `AC_CLIPBOARD` に指定する運用になる
  (未検証)。
- 録画(OBS 連携)・TCC/権限まわりはスパイク #14 §2 の通り
  OS 固有であり、Windows 側は OBS がそのまま WSL/ネイティブ
  ウィンドウを収録できる見込みだが実機未検証。

### ビルド依存

- `rusqlite` は `bundled` で SQLite を C コンパイルする。
  Windows では MSVC ビルドツールの C コンパイラが必要。
  `windows-latest` CI イメージには含まれるため CI では問題
  ないが、配布バイナリや素の Windows 環境でのビルドには
  別途ツールチェーンが要る。

## WSL2 での確認手順

CI の `ubuntu-latest` は WSL ではない。WSL 固有の差異は
実機でしか確認できないため、以下を WSL2 環境で実施する。

1. WSL2(Ubuntu)内に `mise` と Rust を導入し、
   `mise install` → `mise run check` が通ることを確認する。
   POSIX 前提のコードはそのまま動くはずだが、`/mnt/c` 上の
   パス・権限まわりで差異が出ないか見る。
2. `scripts/scenarios/run.sh` で fixture ベースの E2E を実行し、
   Algorithm フローが WSL 内で完結することを確認する。
3. `ac daemon` を WSL 内で起動し、UDS エンドポイント・
   lockfile・`connect_or_spawn` の spawn-on-demand が動く
   ことを確認する。WSL→Windows interop が有効な環境では、
   Windows 側に `ac` がないこと(重複デーモンの誤検知がない
   こと)も見る。
4. Windows 側から `/mnt/c` 経由で WSL 内ファイルに触れる
   操作(ワークスペース参照等)を試し、drvfs のパス・権限・
   改行コードの差異が実害になるか確認する。競技ワーク
   スペースは WSL 内 FS に置く前提(スパイク #14 §2)。
5. WSLg あり/なしの両環境でクリップボード動作を確認する。
   WSLg なしでは `powershell.exe` interop 経由の代替が
   必要になるかを記録する。

## 実機検証チェックリスト(#52 残項目)

自律実行可能な範囲(CI windows ジョブ・文書化)は本 Issue
(#78)で完了とし、以下は実機・人間の判断が必要な残項目。
Issue #52 で追跡する。

- [ ] Windows ネイティブ: Named Pipe vs AF_UNIX の選択、
  Job Object による子プロセスツリー kill、project-local
  credential file の ACL 相当の扱い、OBS 連携、クリップボード、
  AC-12 の基本競技フロー実機確認。
- [ ] WSL: `/mnt/c` 上 AF_UNIX ソケットの実測レイテンシと
  安定性、ヘルパ起動経路(stdio vs 名前付きパイプ相当)の
  選定、WSLg 非対応環境でのクリップボード代替、
  `wsl.exe` interop の PATH/権限依存、distro ごとの project
  境界による資格情報分離の許容可否。
- [ ] WSL/仮想化環境での CPU 計測オーバーヘッドの定量化と、
  スコア比較ポリシーの具体的な閾値(スパイク #14 §3)。
- [ ] macOS: TCC 画面収録権限の要求・状態確認フロー
  (CLI から権限状態を確実に取得する手段の有無)。
- [ ] Linux: Wayland セッションでの録画権限(xdg-desktop-
  portal)とヘッドレス/SSH 環境での録画フォールバック方針。

これらが解消されるまで ADR-0006 は Proposed のままとする。

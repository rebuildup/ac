# ADR-0019: AtCoderセッション資格情報のプロジェクトローカル化 — OS credential store依存の撤廃

- Status: Accepted
- Date: 2026-12-12
- Amends: ADR-0005 invariant 5, ADR-0003 の「外部 credential store は別所有領域」記述, ADR-0015/0016/0018 の保存先記述
- Issue: #485, #480, #457

## Context

Issue #485 の実利用検証で、macOS Keychain の承認ダイアログが反復し、
匿名利用・公開取得・TUI 操作が認証 UI に阻害されることが確認された。
旧実装は `OsCredentialStore`(Keyring/Secret Service/Credential Manager)
に service `ac` / account `atcoder` の user-global entry を保持し、
`BoundedCredentialStore` は timeout 後も backend operation が残って
後続要求を queue へ滞留させた。#480 の project-local 所有境界では
「外部 credential store は別所有領域」として OS store を境界外に
置いていたが、#485 は ac が管理する資格情報についてこの例外を
上書きする。

## Decision

### 所有と保存先

ac が管理する AtCoder セッション資格情報は、canonical project root の
`<project>/.ac/credentials/atcoder-session.json` に保存する
([`DataPaths::session_credential_file`])。Dropbox API token 等の
利用者管理 credential は従来どおり `<project>/.ac/tokens/` に残り、
本 ADR の対象は ac が verify-then-store で確定する session jar のみ。
project 未確定時に資格情報は作らず、他 project・他 account・既存の
global secret を自動読取・移行・削除しない。

### 永続化契約(脅威モデル)

`LocalCredentialStore`(ac-network)は、load・store・clear の各操作で
次を保証する:

- credential path が canonical project root 直下の
  `.ac/credentials/atcoder-session.json` と一致し、`.ac` と
  `credentials` が実 directory で project 内にあることを毎回検証する。
  symlink・非 directory・project 外への escape は拒否する。
- `.ac` と既存の `credentials` directory は現在の user が所有し、Unix
  では owner-only(`0700`)であることを要求する。`ac project init` が作る
  `.ac` の不正な mode は変更せず拒否する。新規 `credentials` directory
  だけを `0700` で作成し、既存 directory の mode は自動修復しない。
- credential file は通常 file で現在の user が所有し、Unix では
  owner-only(`0600`)であることを要求する。各操作で検証し、symlink や
  group/other に開かれた file は拒否する。
- load・store・clear の各操作で Git 追跡対象か検査し、追跡済み path を
  拒否する。`.gitignore` は未追跡 file にしか効かないため、追跡済み
  credential path への読み書き・削除は許可しない。
- 書込みは同一 directory 内に一意な一時 file(`create_new` + `0600`)を
  作り、同一 directory の atomic rename で公開して directory を同期する。
  store と clear は永続する `.lock` file に対する OS advisory lock で
  直列化する。process 終了時に OS が lock を解放するため、残った lock
  file 自体は stale lock とならず、内容も lock 所有状態を表さない。
  stale な一時 file は store/clear 時に掃除する。
- symlink 化した credential file / directory を load・store・clear で
  拒否し、資格情報が project 外へ escape しない。
- Unix 以外では owner-only mode を検証できないため fail-closed とし、
  `store` はエラー、`load`/`clear` は空として扱う。匿名利用は継続し、
  検証不能な permission の下で secret を永続化しない。
- エラーは path と理由のみを含み、cookie 値を含まない。

脅威モデルの範囲は「同一 user の悪意ある process は防がない」。
`.ac/` 全体が既に `0700` であり、同一 user は state.db や workspace を
読めるため、file 単位の保護は owner-only 境界の維持が目的である。
暗号化は採用しない — 同一場所に置く鍵による見せかけの保護になるため。
memory-only mode は設けず、通常ログインの再起動後永続性を失わない。

### OS credential store の撤廃

production code path から Keychain / Credential Manager / Secret
Service へのアクセスを完全に除去し、`keyring` 依存を削除した。
local file I/O は外部の承認 prompt で block しないため、旧
`BoundedCredentialStore` の timeout/worker 構造も不要となり撤去した
(issue #106 の「store が client を hang させない」保証は、blocking
backend が存在しないことで構造的に成立する)。匿名利用では credential
不在が正常状態であり、起動・doctor・公開取得・reconnect は対話的な
認証操作を一切要求しない。

### ログイン導線

`ac login` と TUI Sign in は同一 use case(ADR-0016/0018 の loopback
bridge + first-party extension)を維持する。通常フローで cookie
paste・DevTools・手動 token・OS 認証 dialog は 0 回。TUI の paste
mode は通常選択肢から削除した。

`auth.import` IPC と hidden `ac auth import` は、fixture 検証と
bridge 非導入環境向けの隔離された互換・復旧経路として残す
(ADR-0015 の先例に倣う)。通常 help・エラー・timeout のいずれからも
参照せず、TUI からは到達不能とする。廃止ではなく隔離を選んだ理由は、
tui-capture/bench/scenario の fixture credential 投入と、extension
未導入時の復旧経路を維持するためである。

### logout / expiry

`auth.logout` は対象 project の credential file のみを消去し、他
project・global 領域へは触れない。session expiry は `_TS` hint と
live `/settings` 判定で状態として扱い、無限 retry しない。

## Consequences

- ADR-0005 invariant 5 の「OS 資格情報ストア等で保護」を
  「project-local owner-only file で保護」へ改訂する。
- ADR-0003 の「外部 credential store は別所有領域」から ac 管理の
  session credential を除外する(Dropbox token 等の利用者管理
  credential は引き続き別管理)。
- ADR-0015/0016/0018 の「OS credential store へ保存」記述は本 ADR の
  project-local store を指すものとして読む。
- 既存 Keychain 項目は削除・移行しない(所有境界外のため)。
- 実ログイン(U07)の成立確認は引き続き外部ゲートとして未達である。

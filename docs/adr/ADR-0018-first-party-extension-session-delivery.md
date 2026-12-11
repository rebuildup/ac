# ADR-0018: セッション連携の配送経路 — first-party browser extensionを通常経路、userscriptを上級経路へ

- Status: Accepted
- Date: 2026-12-08
- Amends: ADR-0016 の配送経路選択(bridge契約は継続して有効)
- Related: Issue #37, Issue #449 onboarding §7/U07

## Context

ADR-0016 はTampermonkey userscriptを唯一の配送経路としたが、PR #467 のレビューで通常経路として未達と判定された。#449 onboarding §7 は通常経路でdevtools/cookieコピー/manual tokenを0回とし、browser拡張 + Native Messaging の再検討を Issue #37 へ委ねている。

検討した選択肢:

- ac専用browser context(CDP/専用profile): ADR-0015で実機検証済み。Cloudflare Turnstileが専用contextでは通らず、通常経路として不成立。同方式の再試行は行わない。
- 利用者の通常browserのcookie DB・秘密鍵の直接読取: #449が明示的に禁止。行わない。
- Tampermonkey userscript: 第三者script managerへの実行委託、beta版・cookie access設定・script貼り付けの手動導入が必要。上級・暫定経路として残す。
- first-party Manifest V3 browser extension: `chrome.cookies` でHttpOnlyを含む `REVEL_SESSION` だけを読み、one-time pairing token付きでloopback bridgeへPOSTする。利用者の明示的なinstall後は追加設定を要しない。Issue #37が想定するbrowser連携の第一候補。

## Decision

通常経路を first-party MV3 extensionとする。実装は `crates/ac/resources/extension/` に同梱し、`ac login` が毎回 project の `.ac/browser-extension/` へ load-unpacked 用の directory を自動 export する(`--export-extension <dir>` は export 先を明示する上書きとして残る)。検出した既定ブラウザの拡張ページと公式ログインページを開き、番号付きの導入手順を console / TUI overlay に表示する。extension は pairing 保存直後に cookie を含まない hello を bridge へ送り、ac は「extension 接続済み」を検出して公式ログインの完了だけを待てる。権限は `cookies`/`storage` と `https://atcoder.jp/*`・`http://127.0.0.1/*` のhost permissionに限定し、読むcookieは `REVEL_SESSION` のみ、送信先はpairingで指定されたloopback portのみとする。配送契約(bridge protocol、verify-then-store、dedupe、sanitized response)はADR-0016を継続する。

pairingの失効境界はbridge寿命に紐付ける。CLIはfragmentへ `ac-login=<port>.<token>.<expiresAtMs>` の形で、bridge deadline + 30秒のgraceを絶対時刻として刻印する。transportはその `expiresAt` を採用し(上限として受信から15分のTTLを併用)、さらにbridgeへのfetchがnetwork errorで失敗した時点でpairingを即時破棄する。これによりcancel・timeout・失敗でbridgeが先に終了しても、古いpairingがsecretを扱い続けることはない。fragmentのexpiry要素は省略可能で、未対応の旧transportは従来どおり受信TTLで失効する。extensionは `chrome.storage.session` を使うためbrowser再起動でもpairingは消え、userscriptは永続領域に残るが同じ `expiresAt` で失効する。

userscriptは同一bridge契約の上級fallbackとして維持し、同じ `expiresAt` 解釈と「応答なし=pairing破棄」の規則を持つ。manual `ac auth import` は明示的な復旧経路として残る。

配布は当面 project-local 自動 export + load unpacked の暫定導入とする。これはreviewerが認めた暫定経路であり、正式な利用者向け導入・更新経路(Chrome Web Store公開等)とU07実ログイン検証は別の外部ゲートとして未達のまま追跡する。load unpacked は Developer mode の有効化を伴うため完全なワンクリックではないが、extension の取得先・保存先・導入手順は `ac login` が自動提示し、userscript が要求した beta 版・cookie access 設定・script 貼り付けを通常経路からは除外できている。

`ac show` はhuman既定でbrowserを開く動作を維持し、canonical表記の `ac show --browser` を明示flagとして受理する。`--text`/`--json` は従来どおり非browser出力を選ぶ。

## Consequences

- 通常経路の手動設定は「表示された手順どおりの load unpacked」に限定され、extension ファイルの取得先探索・cookie access設定・script貼り付け・beta版依存は通常経路から除外される。
- pairing expiryはbridge deadline由来の絶対時刻 + unreachable-bridge時の即時破棄で構成され、cancel・timeout・失敗後に古い連携がsecretを保持・送信しないことを両transportで保証する。契約は `crates/ac/resources/extension/background.test.js`(`bun test`)と `browser_auth` の Rust testで負例を含めて固定する。
- load unpacked は暫定導入経路であり、ストア公開による正式導入・更新とU07実AtCoderログイン検証は外部ゲートとして未達である。
- 保存先は ADR-0019 の project-local credential store(`<project>/.ac/credentials/`)であり、OS credential store は使わない。

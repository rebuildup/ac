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

通常経路を `browser/` のfirst-party MV3 extensionとする。権限は `cookies`/`storage` と `https://atcoder.jp/*`・`http://127.0.0.1/*` のhost permissionに限定し、読むcookieは `REVEL_SESSION` のみ、送信先はpairingで指定されたloopback portのみとする。pairing stateは `chrome.storage.session` に15分TTLで保持し、browser再起動・期限切れ・bridge終了後は古い連携がsecretを扱わない。配送契約(bridge protocol、verify-then-store、dedupe、sanitized response)はADR-0016を継続する。

userscriptは同一bridge契約の上級fallbackとして維持し、pairingへ `expiresAt` TTLを追加して同じ失効境界を持たせる。manual `ac auth import` は明示的な復旧経路として残る。

配布はChrome Web Store等の公開手続きが前提であり、公開完了までは未公開の暫定状態とする。公開は通常経路成立の条件であり、未公開のまま通常経路達成とは扱わない。

`ac show` はhuman既定でbrowserを開く動作を維持し、canonical表記の `ac show --browser` を明示flagとして受理する。`--text`/`--json` は従来どおり非browser出力を選ぶ。

## Consequences

- 通常経路の手動設定は「拡張のinstall(ストア経由のワンクリック)」に限定され、cookie access設定・script貼り付け・beta版依存は通常経路から除外される。
- extension公開完了までは通常経路を実利用できないため、公開手続きを追跡対象とする。
- pairing TTLと `chrome.storage.session` により、終了・期限切れ・再起動後のstale連携がsecretを保持・送信しないことを両transportで保証する。
- 実AtCoderアカウントでのlogin検証とストア公開は引き続き人間・外部ゲートである。

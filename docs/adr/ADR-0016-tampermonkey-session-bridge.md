# ADR-0016: AtCoderセッション連携 — 通常browserとTampermonkey localhost bridge

- Status: Accepted
- Date: 2026-12-06
- Supersedes: ADR-0015 の通常経路部分
- Amended by: ADR-0018(配送経路の選択のみ。loopback bridge契約は有効)

## Context

ADR-0015 はac専用profileとDevTools Protocolで `REVEL_SESSION` を検出する方式を採用した。実機ではCloudflare Turnstileが表示され、専用profileでは利用者の日常browserが持つログイン状態・拡張・信頼済みコンテキストを使えないため、通常の認証経路として成立しなかった。

AtCoderのCAPTCHAや追加認証を回避することは要件で禁止されている。一方で、利用者が通常のbrowserで公式ログインを完了した後、そのbrowser contextからsession credentialをacへ渡すことは、正規のbrowser認証を補助する経路として許容できる。`REVEL_SESSION` はHttpOnlyであり、`document.cookie` では取得できない。

## Decision

通常経路は、利用者の通常browserでAtCoderへログインし、同梱するTampermonkey userscriptがsession credential候補をacへ渡す方式とする。acはCAPTCHA、password、 Turnstile tokenを受け取らず、ログイン操作も代理しない。

`ac login` は次の流れで動作する。

1. loopbackだけにbindした一時HTTP bridgeを起動し、推測困難なportとone-time pairing tokenを発行する。
2. 既定browserで `https://atcoder.jp/login` を開き、pairing情報をfragmentとして含むURLを表示する。fragmentはserverへ送信されない。
3. userscriptはAtCoderページでpairing情報を検出してscript storageへ保持し、`GM_cookie` で `REVEL_SESSION` だけを読む。
4. userscriptはcookie値とpairing tokenを `http://127.0.0.1:<port>/auth/import` へPOSTする。cookie値はURL、argv、log、clipboardへ出さない。
5. acは既存のdaemon `auth.import` verify-then-store経路で `GET /settings` を確認し、受理された場合だけcredential store(ADR-0019ではproject-local file)へ保存する。拒否された候補ではbridgeを閉じず、login timeoutまで次の候補を待つ。

同梱userscriptはbinaryへ埋め込み、`ac login --print-userscript` で出力する。source checkoutでは `crates/ac/resources/ac-login.user.js` を直接installできる。これにより、crates.io/install版でもCLI出力だけでscriptを取得できる。

pairing tokenはlogin試行を認可する短命capabilityであり、session credentialではない。bridgeはloopback限定・body size上限・CORS許可origin限定・candidate dedupeを行い、応答にはsanitizedなauth reportだけを返す。tokenとcookieをrepository、log、error、TUI表示へ残さない。

Tampermonkey `GM_cookie` のHttpOnly対応にはbeta版とbrowser側のcookie access設定が必要である。この依存を明示し、満たせない環境ではmanual `ac auth import` を復旧経路として残す。配送経路の選択はADR-0018で更新された:通常経路はfirst-party browser extension、userscriptは同一bridge契約の上級fallbackとする。

## Consequences

- 利用者は通常browserのログイン状態と拡張を使えるため、専用profile起因のCAPTCHA失敗を通常経路から除外できる。
- userscriptの手動install、Tampermonkey beta/設定、browserごとのloopback mixed-content差が導入条件になる。
- localhost bridgeは短時間だけ存在し、外部公開portを作らない。それでもtoken漏洩時のlocal POSTを完全には防げないため、verify-then-storeを必須にする。
- ADR-0015の専用profile/CDP方式は通常経路から外す。検証用または将来のfallbackとして残す場合も、CAPTCHA突破を目的にしない。

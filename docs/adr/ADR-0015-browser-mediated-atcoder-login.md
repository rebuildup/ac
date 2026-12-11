# ADR-0015: ブラウザ介在AtCoderログイン — 分離profileと専用DevTools端末

- Status: Superseded by ADR-0016
- Date: 2026-12-05

## Context

AtCoderの `/login` は2026-12-05時点の実ページでusername/password
formとCloudflare Turnstileを返し、公式のOAuth authorization
endpointやCLI向けtoken発行APIは公開されていない。passwordをCLIへ
入力させる経路は、Turnstileを迂回する実装か手動cookieコピーへ
依存しなければ成立しない。U07はこのどちらも通常経路にしないこと、
利用者が公式ページで通常どおり認証すること、完了後のアカウント
検証とcredential storeへの保存を要求する。

## Decision

`ac login` はChromium系ブラウザを、ac専用の永続profileと
`--remote-debugging-port=0` で起動し、`https://atcoder.jp/login`
を開く。利用者は表示された通常のブラウザ画面で認証する。acは
password、CAPTCHA answer、他account情報を受け取らず代理入力も
しない。

ブラウザ制御にはlocal loopbackのChrome DevTools Protocolだけを
使う。acは起動した専用profileのAtCoder targetへ接続し、
`Network.getCookies` でdomainがAtCoderの `REVEL_SESSION` だけを
読む。同じcookie名は匿名・期限切れsessionにも出現し得るため、
単なる存在を認証完了とみなさない。候補値が変わるたびに既存の
daemon `auth.import` verify-then-store経路へ渡し、
`/settings` で有効性とaccountを確認できた場合だけcredential
store(ADR-0019ではproject-local file)へ保存する。拒否された候補ではbrowserを閉じず、利用者が
loginを完了して生じる次の候補を待つ。失敗、取消、timeoutでは
新しいcredentialを確定しない。

専用profileは利用者の日常browser profileから分離し、owner-only
state directoryに置く。既存browserのcookie DB探索、秘密復号、他
サイトcookie取得、通常browserへの無断拡張注入を行わない。cookie
値をargv、stdout、stderr、log、capture、repositoryへ出さない。
profileを残すのは再ログイン時の入力負担を下げるためであり、acが
読むのはその分離context内のAtCoder session cookieだけである。

TUIのSign inとCLIの `ac login` は同じuse caseを使う。既存の
`auth import` は、自動browser連携が使えない環境向けの高度な互換・
復旧経路として残し、通常helpやTUIの第一選択にはしない。

実サービス検証は利用者本人が公式ページで認証するgateとする。
自動検証ではbrowser起動、専用profile、official login target、
cookie非出力、timeout/取消を確認できるが、account credentialを
agentが取得・入力してはいけない。CAPTCHA、network断、credential
store障害、期限切れ、複数accountも同じgateで確認する。

## Consequences

- Chromium系browserが必要になる。見つからない環境ではbrowser
  自動連携を成功扱いにせず、`AC_BROWSER` または高度な
  `auth import` を示す。
- DevTools endpointは起動中のloopbackだけに限定し、browser process
  はlogin終了時に閉じる。remote debuggingのportを固定しない。
- 公式ページ構成やTurnstileの挙動が変わった場合でも、acは認証を
  代理しないため利用者操作の意味は変わらない。cookie名やdomainが
  変わった場合はverifyが失敗し、credentialを保存しない。
- 実サービスのaccount検証はcredentialを持つ利用者の明示操作が
  必要なため、CIだけではU07を完了としない。

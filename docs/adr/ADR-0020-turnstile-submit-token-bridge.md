# ADR-0020: submit の Turnstile トークンを常駐 daemon bridge + 拡張永続 pairing で仲介する

- Status: Accepted
- Date: 2026-12-12
- Amends: ADR-0018 の pairing 記述(submit 用 service pairing を追加)
- Issue: #494

## Context

AtCoder はソース提出の POST に Cloudflare Turnstile を必須化した
(公式告知 atcoder.jp/posts/1457)。submit form は `.cf-challenge`
widget を埋め込み、ブラウザは hidden `cf-turnstile-response` を自動
付与する。ac-network の POST にこの field が無いと、サイトは提出を
作成せず HTTP 200 + `alert-danger` の汎用 `Error.` でフォームを
再描画する。#494 ではこの応答が `unclassified http 200` →
`unknown` → `reconciling` 滞留として観測された。

Turnstile token は sitekey と atcoder.jp の hostname に紐付き、単発・
短命で、実ブラウザの widget render でのみ生成できる。ac はブラウザを
代理操作しない(ADR-0015/0016/0018 と同じ境界)ため、token 取得も
利用者の通常ブラウザ内の拡張機能に委ねる必要がある。

## Decision

### daemon 常駐 bridge

`ac` daemon は起動時に `127.0.0.1` の loopback listener を 1 本
常駐させる(`browser::bridge`)。port と service token(24byte 乱数の
hex)は `<project>/.ac/bridge.json` に `0600` で永続化し、再起動後も
同じ port を優先 bind する。bind 失敗時は daemon 起動を止めず、
submit は「拡張接続が必要」という明確な error で degrade する。

bridge は 2 endpoint のみを持つ:

- `GET /auth/turnstile/poll?wait_ms=&token=` — extension の
  long-poll(最大 30 秒)。pending な token 要求があれば
  `{request_id, sitekey}` を返し、無ければ `204`。
- `POST /auth/turnstile/result` — `{token, request_id,
  turnstile_token|error}`。対応する pending 要求を完了させる。

すべての request で service token を検査し、`Host` が loopback で
ない request を拒否する。pending 要求は 130 秒で expire し、
submit 側の待機上限は 110 秒。

### service pairing(永続・cookie 非配送)

login 用 pairing(一回限り・`REVEL_SESSION` 配送)とは別に、submit
用の `ac-service=<port>.<token>` fragment を導入する。fragment は
`atcoder.jp` の page load で content script が拾い、extension が
`chrome.storage.local` に永続保存する。service token が許可するのは
Turnstile token 要求のみで、cookie 配送経路(`ac-login-*`)には
一切使えない。

`ac login` の pairing URL fragment に service pairing を同梱し、
`submit preview`/`submit send` は challenge 必須かつ poller 未検出の
とき pairing URL を対応ブラウザで自動で開く。pairing は一度保存
されれば daemon 再起動を跨いで有効で、再 pairing は port/token が
変わったときだけ必要。

### token の mint(拡張側)

extension の background worker が poll で job を受けると、
atcoder.jp の tab(無ければ非活性 tab を新規作成)の **main world**
へ `chrome.scripting.executeScript` で mint 関数を注入する。
content script の isolated world からは `window.turnstile` が見え
ず、page の CSP が inline `<script>` 挿入を拒否するため、拡張 API
経由の注入が唯一の確実な経路である。`executeScript` は返り値の
Promise を await しないため、mint は `window.__acTurnstileMints`
へ結果を書き、reader 注入が回収する方式を取る。widget は画面外
(`left:-10000px`)に render し、token・error・timeout を
`/auth/turnstile/result` へ返す。

service worker の sleep 対策として `chrome.alarms` の 1 分 keepalive
で poll loop を再開する。MV3 の制約上、browser 起動中でも poller
検出(`has_poller`、鮮度 150 秒)が切れることがあり、その場合は
submit が pairing URL を開き直して自己修復する。

### pipeline 側の扱い

`SubmitForm.turnstile_sitekey`(`data-sitekey` 由来)がある form に
限り、`SubmissionPipeline` は POST 試行ごとに新鮮な token を
`TurnstileTokenSource` から取得し `cf-turnstile-response` として
付ける。token 取得は `begin_send` より前に行い、browser 側の失敗は
attempt を消費せず `intent` に reason を残して `Rejected` を返す。
token source 未設定の challenged submit も POST せず `Rejected`。

HTTP 200 で `alert-danger` を含む再描画応答は `Rejected` に分類し、
`unknown`/`reconciling` へ流さない。

### 解決済み intent は再送を妨げない

`Rejected`/`NotSent`/challenge 失敗は「サイトが非受理を証明した」
状態であり、official submission を生み得ない。ところが従来は
`intent` state がそのまま in-flight 扱いで、同一 bytes の再送が
`DuplicateInFlight` と storage の partial unique index の両方で
永久に塞がれた。schema v8 で index の `intent` 適用条件を
`last_error IS NULL` に絞り、`find_duplicate` も `last_error` 付き
intent を除外する。fresh intent(`last_error` 無し)は従来どおり
重複を拒否し、create→send の競合による二重送信は防がれる。
`send()` の pre-send error も intent の `last_error` に記録し、
失敗が residue として残らないようにする。

## Consequences

- 実提出が `submissions/me` に作成され、status/json の判定完了まで
  `submit status`/`--watch` で追跡できる(実機検証済み)。
- 拡張未導入・未 pairing の場合、submit は対処手順(自動で開く
  pairing URL と案内文)を表示し、無言で滞留しない。
- service token は loopback + token + Host 検査で守られるが、
  同一 user の process は原理上 port を叩ける。token が漏れても
  できるのは Turnstile token 要求の発行のみで、cookie や提出操作は
  介在できない(最小権限)。
- `status/json` の `Html` が HTML fragment へ変化していたため、
  verdict 分類は fragment の `title`/内側 text を読む経路を追加した。
  公式 shape が再度変わった場合は `Unknown` に留まり、誤った
  `final` 判定は起きない。

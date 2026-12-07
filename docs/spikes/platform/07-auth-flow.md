# スパイク 07: AtCoder公式認証フローの実機検証

Issue #7 / C-01 の P0 スパイク記録。資格情報を使わずに検証できる範囲を
実測し、人間のログインが必要な残項目をチェックリストとして残す。

- 実施日: 2026-11-28〜29
- 検証環境: macOS (Darwin 27.2.0)、一般的なブラウザ User-Agent での
  公開ページ取得と、ローカルに存在した既存セッションの読み取り専用確認

## 結論

1. **パスワードによる CLI 直接ログインは実質的に使えない。**
   2025 年 3 月頃にログインページへ導入された Cloudflare Turnstile が、
   フォーム POST にブラウザ側で生成される `cf-turnstile-response`
   トークンを要求する。cargo-compete / oj / atcoder-cli のいずれも
   この変更以降ログインに失敗しており、コミュニティの標準的な回避策は
   「ブラウザでログインし `REVEL_SESSION` Cookie を手動でコピーして
   各ツールへ注入する」方式に移っている(認証回避ではなく、公式
   ブラウザ認証への移行そのもの)。
2. **本製品の認証経路は「セッション Cookie の取り込みと保管」に
   一本化すべき。** パスワードは保存しない。保管先は ADR-0005 の
   不変条件に従い OS 資格情報ストアとし、平文の Cookie ファイルを
   正本にしない。
3. **セッションの生存確認は `GET /settings` のステータスで判定できる。**
   ログイン中は 200、未ログインは `/login?continue=...` への 302。
   実測では、約 9 日前に発行された cargo-compete 保存の
   `REVEL_SESSION` が既にサーバー側で失効しており、Cookie の
   `Expires`(約 180 日)よりはるかに早く無効化され得ることが分かった。
   定期的な生存確認と再ログイン導線が必須。

## 実測したログインフロー(公開情報のみ)

`GET https://atcoder.jp/login` を 1 回取得した観測結果(2026-11-28)。

### レスポンスと Cookie

- `HTTP/2 200`、`content-type: text/html; charset=utf-8`。
- `Set-Cookie` で 2 件発行される:
  - `REVEL_FLASH=`(空。フラッシュメッセージ用)
  - `REVEL_SESSION=<不透明値>; Path=/; HttpOnly; Secure; Max-Age=15552000`
    (約 180 日)
- `REVEL_SESSION` の値は URL エンコードされた構造を持ち、内部に
  `csrf_token` と `_TS`(セッション期限の Unix 時刻)が埋め込まれている。
  例: `<session-id>%00csrf_token%3A<token>%00%00_TS%3A<unix>%00`。
  セッション本体と CSRF トークンが同一 Cookie に同居する設計。
- ローカルに保存されていた cargo-compete の `REVEL_SESSION` でも同じ
  構造を確認した(`_TS` は Cookie の `Expires` と一致)。
- `Domain` 属性がないためホスト限定(atcoder.jp のみ)。`SameSite`
  属性は観測されなかった。

### フォームと CSRF

- ログインフォームは `method="POST"`、`action=""`(= `/login` への POST)。
- フィールド: `username`、`password`、hidden の `csrf_token`。
- CSRF トークンは 2 箇所に同じ値で現れる: `<script>var csrfToken =
  "...";</script>` と `<input type="hidden" name="csrf_token">`。
  トークンはセッション Cookie と対で発行されるため、POST 時は
  GET /login で受け取った Cookie を保持したまま送る必要がある。
- さらに Cloudflare Turnstile ウィジェットが埋め込まれている:
  `<div class="cf-challenge" data-sitekey="0x4AAAAAAA6HJUmmLP7mLxx0">`
  と `challenges.cloudflare.com/turnstile/v0/api.js`。ブラウザで
  JS が実行されると hidden input `cf-turnstile-response` がフォームに
  注入され、POST 時に一緒に送信される。**JS を実行しない HTTP
  クライアントからの POST にはこのフィールドが存在しない。**

### 成功・失敗の判定

既存実装に共通する判定方法(後述の比較表を参照):

- POST /login の応答が `/login` 以外への 302 リダイレクトなら成功、
  `/login` への留まり・再表示なら失敗。
- 成功後は `/` 等へ遷移し、以後のリクエストに `REVEL_SESSION` を
  付ける。

### ログイン以外で必要になる CSRF

snowchains(snowchains_core/src/web/atcoder.rs)の実装から、認証後の
POST にもページごとの `csrf_token` が必要なことが分かる:

- コンテスト参加登録: `POST /contests/{contest}/register` に
  `csrf_token` のみ。
- 提出: `POST /contests/{contest}/submit` に
  `data.TaskScreenName`、`data.LanguageId`、`sourceCode`、
  `csrf_token`。CSRF トークンは問題ページ(`.../tasks/{problem}`)の
  HTML から抽出する。
- 失敗時の提出応答は 200 で再表示、成功時は 302 で
  `/contests/{contest}/submissions/me` 系へ遷移する。

## 既存ツールの認証方式

| ツール | 認証方式 | セッション保管 | セッション確認 | 出典 |
| --- | --- | --- | --- | --- |
| cargo-compete (snowchains_core) | GET /login で CSRF 抽出→POST /login に username/password/csrf_token | `dirs::data_local_dir()/cargo-compete/cookies.jsonl`(平文 JSON、reqwest_cookie_store) | `GET /settings` が 200 か 302 か | `.reference/snowchains`, `.reference/cargo-compete` |
| atcoder-cli (acc) | 同上。成功判定は `Location != "/login"` | `conf` パッケージ経由の `session.json`(平文 JSON、`{"cookies": ["REVEL_SESSION=..."]}`) | `GET /contests/abc001/submit` をリダイレクト禁止で取得し 302 の有無で判定 | `.reference/atcoder-cli/src/atcoder.ts`, `cookie.ts` |
| oj / online-judge-api-client | フォーム要素をパースしてそのまま POST | `LWPCookieJar` を `appdirs` の user_data_dir/cookie.jar に保存(chmod 600) | `GET /contests/agc001/submit` が 200 か | `.reference/api-client`, `.reference/oj` |
| aclogin(key-moon) | ログインは行わず、ブラウザで取得した `REVEL_SESSION` 値を対話入力で受け取り oj/acc の Cookie ファイルへ書き込む | 上記各ツールの既存ファイル形式に合わせる | なし(書き込みのみ) | `.reference/aclogin` |
| oj `--use-browser` | Selenium でブラウザを開きユーザーにログインしてもらい、`driver.get_cookies()` で取得 | oj の cookie.jar | 同上 | `.reference/oj/onlinejudge_command/subcommand/login.py` |

共通点は「セッション = Cookie のみを永続化し、パスワードは
保存しない」こと。差は保管形式(独自 JSON / Netscape cookie jar /
conf JSON)と、保管場所がすべて平文ファイルである点。

## Turnstile 導入による影響(証拠)

- 実測: 現在の `/login` には Turnstile ウィジェットが存在する
  (上記)。
- online-judge-tools/oj issue #934(2025-03-17): AtCoder が
  Cloudflare CAPTCHA を導入し、`oj login` の Selenium 経由
  ブラウザログインも Turnstile にブロックされる。2026-04 時点でも
  未解決として open。
- key-moon/aclogin: 上記を受けて作られたツール。`REVEL_SESSION` を
  DevTools から手動コピーし、oj/acc の Cookie ファイルへ注入する
  運用を前提とする(README に手順)。
- t-seki/acr README: 「AtCoder recently introduced Cloudflare
  Turnstile, which makes CLI-only login and submission infeasible.
  `acr` uses a pasted `REVEL_SESSION` cookie for reads and hands the
  final submit off to your browser.」と明記。Cookie 寿命は
  「around a month」との記述。
- zenn 記事・perogram 記事(2025-04 / 2026-01): cargo-compete でも
  パスワードログイン不可、`REVEL_SESSION` のコピペで復旧するが、
  `submit` は「Submission rejected」となる報告あり(原因未確定。
  コンテスト状態や追加チェックの可能性)。

## 資格情報ストレージ設計

### 方針

- **パスワードは保存しない。** Turnstile によりそもそも使えず、
  保存すれば漏洩時のリスクだけが残る。
- **保管対象は `REVEL_SESSION` の値(必要なら `REVEL_FLASH` を除く
  セッション Cookie 一式)。** ADR-0005 不変条件 4「認証情報は OS
  資格情報ストア等で保護し、ログ・証跡・リポジトリへ残さない」に
  従う。

### 第一候補: OS 資格情報ストア

- macOS Keychain / Windows Credential Manager / Linux Secret
  Service(libsecret)へ、サービス名を製品固有(例:
  `ac.atcoder.session`)として `REVEL_SESSION` 値を保管する。
  Rust では `keyring` クレートが主要 OS をカバーする。
- 保管するのは Cookie 値のみ。`HttpOnly`/`Secure`/`Path`/`Domain`
  の属性は自明(atcoder.jp, Path=/, Secure, HttpOnly)なのでメタ
  データとして別途持つ必要は薄いが、将来の複数 Cookie 対応のため
  JSON で `{name, value, domain, path, secure}` の配列を 1 エントリ
  としてシリアライズする形が拡張に耐える。
- 既存ツール(oj の cookie.jar、acc の session.json)との相互運用が
  必要な場合は、明示的なエクスポート操作としてのみ平文ファイルへ
  書き出し、`.gitignore` 済みの `.tmp/` 配下・パーミッション 0600・
  使用後削除を条件とする。正本は常に OS ストア側。

### セッションの更新と失効

- 認証済み応答の `Set-Cookie` で `REVEL_SESSION` がローテーション
  され得る。すべての応答で Cookie を更新し、OS ストアへ反映する
  (既存ツールも同様に Set-Cookie を逐次保存している)。
- 生存確認は `GET /settings` の 200/302 で行う(snowchains と同じ
  判定)。実測では発行から約 9 日で失効した例があり、Cookie の
  `Expires` を寿命の根拠にしない。「認証失効」は AC-08 の状態の
  一つとして扱い、検知時は再ログイン導線へ誘導する。

## CAPTCHA / 追加認証時のフォールバック設計

### 検知シグナル

- `GET /login` の HTML に `cf-challenge` 要素や
  `challenges.cloudflare.com` への参照がある(= Turnstile 稼働中)。
- `POST /login` の応答がチャレンジページ、403、または `/login`
  への差し戻しで Turnstile 系エラーを含む。
- 認証必須 API/ページが `/login?continue=` へ 302 を返す。
- いずれも「回避」ではなく「人間のブラウザで完結させる」合図と
  して扱う。

### 導線の設計

1. `ac auth login`(仮称)が既定ブラウザで `https://atcoder.jp/login`
   を開き、ユーザーに手動ログインを依頼する。
2. ログイン完了後、セッション Cookie を製品へ取り込む。方式の
   候補:
   - **A. 手動コピー**: ユーザーが DevTools → Application →
     Cookies から `REVEL_SESSION` の値をコピーして CLI に貼る
     (aclogin と同等の UX。最も確実で実装も小さい)。
   - **B. WebDriver 委譲**: oj の `--use-browser` 方式。ブラウザを
     開いてユーザーが操作し、`get_cookies()` で回収する。
     Turnstile は人間の操作を要求するため、ウィンドウ内でユーザーが
     手動で突破する運用は成立し得るが、自動化検知によるリスクと
     実装依存(Selenium 等)がある。
   - **C. ブラウザ連携**: Native Messaging 等の制限された経路で
     ブラウザ拡張から Cookie を受け取る。製品要件 §13 の IPC 制約
     と整合するが、実装コストが最も高い。将来のブラウザクライアント
     (C-12)の一部として位置づけるのが自然。
3. 取り込んだ Cookie で `GET /settings` が 200 を返すことを確認して
   から OS ストアへ保存する。
4. 保存後はパスワードを一切保持しない。再認証が必要になった場合は
   同じ導線を繰り返す。

**推奨**: P1 の初期実装は A(手動コピー + OS ストア)。B は
フォールバックの選択肢として保持し、C はブラウザ連携の設計時に
再検討する。

## 人間アクション・チェックリスト

以下は資格情報なしには検証できず、実アカウントでの確認が必要な
項目。チェックリストとして Issue #7 または後続 Issue の完了条件に
使う。

- [ ] 実アカウントでブラウザログインし、`REVEL_SESSION` を取得して
  CLI へ取り込み、`GET /settings` が 200 を返すことを確認する。
- [ ] 取り込んだセッションで、問題ページ・コンテストページ・
  提出履歴(`/contests/{c}/submissions/me`)が取得できることを確認
  する(未参加コンテストと開催中コンテストの両方)。
- [ ] 提出フローを検証する: `POST /contests/{c}/submit` が
  Turnstile なしで受理されるか、追加チャレンジが出るか。可能なら
  練習コンテスト等の許可された対象で実施する(実際の提出は別途
  承認を得る)。
- [ ] セッション寿命を実測する: 取り込み後に日を置いて生存確認を
  行い、サーバー側失効までの実際の期間を記録する。
- [ ] セッションローテーションを確認する: 認証済み応答の
  `Set-Cookie` で `REVEL_SESSION` が更新されるか、更新後も旧値が
  無効になるか。
- [ ] 失効条件を確認する: `/logout`、他端末でのログイン、パスワード
  変更等でセッションが失効するか。
- [ ] Turnstile の出現条件を観測する: ログイン試行回数・IP・時間帯
  による発動差があるか(検証は手動ログインの範囲で)。
- [ ] (任意)既存ツールとの相互運用: 取り込んだセッションを oj の
  cookie.jar 形式でエクスポートし、`oj download` が動くことを確認
  する。

## 未検証事項・既知の不明点

- Turnstile の実際の強制度。Managed モードでは通常のブラウザ操作
  なら無操作で通過する可能性がある一方、`cf-turnstile-response`
  欠落の POST がサーバー側でどう扱われるかは資格情報なしでは
  確定できない。チェックリストのログイン検証で判明する。
- 提出時の追加認証・Turnstile の有無。2025 年以降に「submit が
  rejected になる」報告が複数あるが、コンテスト状態・言語 ID・
  レート制限等の切り分けは未実施。
- `REVEL_SESSION` が失効した後の `/login?continue=` パラメータの
  完全な挙動(ログイン後に continue 先へ戻るか)。
- AtCoder 側のレート制限・アクセス頻度の許容範囲。本スパイクでは
  公開ページへの数回の GET に留めた。

## 参照

リポジトリは `.reference/`(git 管理外)に shallow clone したもの。

- `snowchains`(cargo-compete の認証実装):
  `snowchains_core/src/web/atcoder.rs` の `login()`(858 行目〜)、
  `check_logged_in()`(891 行目〜、`GET /settings` で判定)、
  提出フォーム(555〜565 行目)、`extract_csrf_token()`(1470 行目〜)。
  `snowchains_core/src/web/mod.rs` の `CookieStorage::with_jsonl()`。
- `cargo-compete`: `src/commands/login.rs`、
  `src/main.rs` の `cookies.jsonl` パス(`data_local_dir()/cargo-compete/`)。
- `atcoder-cli`: `src/atcoder.ts` の `login()`/`getCSRFToken()`/
  `check()`、`src/cookie.ts` の `conf` ベース保管、
  `src/session.ts` のトランザクション付き Cookie 管理。
- `online-judge-tools/oj` + `online-judge-api-client`:
  `onlinejudge/service/atcoder.py` の `login()`/`is_logged_in()`、
  `onlinejudge/utils.py` の `with_cookiejar()`、
  `onlinejudge_command/subcommand/login.py` の `--use-browser`。
- `key-moon/aclogin`: `aclogin/cli.py`(oj/acc の Cookie ファイルへの
  書き込み実装)、`AtCoderCookieDesign.md`、`README.md`。
- 外部証拠: online-judge-tools/oj issue #934、t-seki/acr README、
  key-moon/aclogin README、Zenn/perogram の対処記事。
- 実測データ: `GET https://atcoder.jp/login` のレスポンスヘッダと
  HTML(本書「実測したログインフロー」節)。ローカルの
  `~/Library/Application Support/cargo-compete/cookies.jsonl` の
  構造確認(値は非掲載)。`GET /settings` によるセッション生存確認
  1 回(読み取り専用)。

# P0スパイク: 公式データ取得の調査(Issue #9)

- Issue: rebuildup/ac#9
- 関連: product-requirements.md C-01 / C-02 / C-03 / C-08 / §5、
  quality-acceptance.md §6 スパイク4、
  atcoder-integrated-environment-plan.md §11・§13、
  work-units.md P1 #19(AtCoder通信クライアント)・P3 #34(競技情報基盤)

## 結論

AtCoder に公開の安定 API は存在しない。取得経路は **サーバーレンダ
HTML が主、`/json` 系エンドポイントが従** という構成で、いずれも
非公式・無保証である。2026-11-29 時点の実測で、**順位表・提出一覧は
ログイン必須に変わっている**(未ログインは `/login` へ 302)。問題文・
コンテスト情報・Clar・解説・レート履歴 JSON・ユーザープロフィールは
未ログインで取得できる。`robots.txt` は standings / submissions /
clarifications / users/*/history/ を `User-agent: *` に対して
Disallow しており、自動取得は利用条件上グレーである。

したがって設計入力としては次を推奨する。

- 公式データは **ログイン済みセッション前提** で設計し、公開ページは
  未ログインでも取れる範囲のフォールバックと位置づける。
- 順位・提出・(コンテスト中の)レート詳細はログイン後の HTML/内部
  JSON に依存するため、**パーサ契約テストと fixture 化を必須**とし、
  破損時は公式画面へのフォールバックを製品の標準動作にする。
- `kenkoooo.com`(AtCoder Problems)の非公式 API は補助情報源として
  位置づけ、公式値の正本にはしない(product-requirements.md §5 と整合)。

## 1. 調査方法

- 実測: 2026-11-29、`curl` で atcoder.jp の公開エンドポイントへ
  約20リクエスト(間隔4秒以上、未ログイン、ボット的UAなし)。
  robots.txt 遵守の範囲で、一覧・詳細・JSON 各1〜2種に限定。
- 実装参照: online-judge-tools/api-client(oj)の `atcoder.py`、
  acr-cli(Rust)、tamnd/atcoder-cli(Go)、kenkoooo/AtCoderProblems の
  API 文書を確認。
- 本スパイクでは提出・ログイン・CAPTCHA 関連の検証は行わない
  (スパイク #7・#8 の範囲)。

## 2. データ種別ごとの取得経路

凡例 — 認証列: 「公開」=未ログインで 200、「要ログイン」=未ログインで
`/login` へ 302。「形式」: HTML=サーバーレンダ HTML をパース、
JSON=内部 JSON エンドポイント。

| データ | 取得経路(実測) | 認証 | 形式 | 安定性リスク | キャッシュ方針 |
| --- | --- | --- | --- | --- | --- |
| コンテスト一覧 | `GET /contests/` `?page=N` | 公開 | HTML 表(開始時刻・名称・種別アイコン・時間・Rated Range) | 中。ページネーションと表構造に依存 | 長期キャッシュ可(過去分は不変)。開催予定分は当日再取得 |
| コンテスト詳細 | `GET /contests/{id}` | 公開 | HTML。Duration・Rated Range・Penalty・Can Participate を含む | 中 | 開催中は短TTL、終了後は長期 |
| ルール・用語 | `GET /contests/{id}/rules` `/glossary` | 公開 | HTML | 低〜中(版管理は別途必要) | 取得時に版(日付等)を記録し長期 |
| 問題一覧 | `GET /contests/{id}/tasks` | 公開 | HTML 表(Task Name・Time Limit・Memory Limit)。`/tasks_print` は印刷用 | 中 | 終了後は不変として長期 |
| 問題文・制約・サンプル | `GET /contests/{id}/tasks/{task}` | 公開 | HTML。`data-lang="ja|en"` で日英を分離、h3+pre でサンプル、Score(配点)・TL/ML を含む | 中〜高。HTML 構造・言語切替・数式(KaTeX)表現に依存 | **版付き取得の要**。訂正検知のため定期的にハッシュ比較 |
| Clar(質問と回答) | `GET /contests/{id}/clarifications` | 公開 | HTML 表(Task Name・Username・件名・回答・Public・作成/更新時刻) | 中。「Public」列があり非公開扱いの項目の扱いは未検証 | 開催中は数分〜数十分、終了後は長期 |
| 解説(公式) | `GET /contests/{id}/editorial` → `/editorial/{eid}` | 公開 | HTML 一覧 + 各記事ページ | 中。記事 ID は数値で外部(note 等)への移行可能性 | 長期。未公開期間は空 |
| 順位表 | `GET /contests/{id}/standings` `/standings/json` | **要ログイン** | HTML + 内部 JSON(TaskInfo・StandingsData。フィールドは後述) | 高。ログイン前提化で取得面が変化、JSON は無保証 | 開催中は短間隔(適応的)、終了後は準リアルタイム→長期 |
| 仮想順位・拡張順位(AHC) | `GET /contests/{id}/standings/virtual` `/standings/extended` | 要ログイン(実測は standings と同系) | HTML(仮想はローカル計算も可) | 高 | 仮想順位はローカル計算を第一候補 |
| 提出一覧(他人) | `GET /contests/{id}/submissions?f.*` | **要ログイン** | HTML 表。フィルタ `f.Task` `f.Status` `f.User` `f.Language` `order` `page` | 高。ログイン前提・ページング・ソート依存 | 開催中のみ短TTL。終了後は低頻度 |
| 自分の提出 | `GET /contests/{id}/submissions/me` | 要ログイン | 同上(自分のみ) | 高 | 提出直後のみ頻繁、その後は結果確定までポーリング |
| レート履歴 | `GET /users/{user}/history/json` | 公開 | JSON 配列 `{IsRated, Place, OldRating, NewRating, Performance, InnerPerformance, ContestScreenName, ContestName, ContestNameEn, StartTime, EndTime, Division}` | 低〜中(JSON だが非公式)。`history/` は robots Disallow | ユーザー単位で長期。新規コンテスト分のみ差分取得 |
| ユーザープロフィール | `GET /users/{user}` | 公開 | HTML(Rating・Highest Rating・Rank・Dan・Rated Matches・Last Competed) | 中。表示項目は改修で変わり得る | 中程度。history/json と併用で補完 |
| AHC公式ツール・サンプル | 問題ページ HTML 内の `img.atcoder.jp/{contest}/*.zip` 直リンク | 公開 | ZIP(直リンク) | 低〜中。URL はハッシュ名で不変だがページ改修でリンク喪失の可能性 | 取得後は不変として長期。版はURLとハッシュで固定 |
| 言語・ジャッジ一覧 | `/contests/{id}/...` の言語選択肢・提出ページ | 要ログイン側 | HTML | — | Issue #13(Judge Profile)の範囲で別途検証 |

補足:

- `/api/v1/*` は atcoder.jp 上で確認できず 404。公開の公式 REST API は
  現時点で存在しないと見なす。
- `/contests/{id}/submissions.json` は 404。提出一覧の JSON 版はない。
- 「Results」(自分の結果)・「All Submissions」は提出一覧と同じく
  ログイン必須側にある。

### standings/json の構造(ログイン後にのみ取得可能・要再検証)

過去の実装(oj, scrapbox まとめ)から既知のフィールド:
`TaskInfo[]`(Assignment, TaskName, TaskScreenName),
`StandingsData[]`(Rank, UserName, UserScreenName, UserIsDeleted,
Affiliation, Country, Rating, OldRating, IsRated, IsTeam,
Competitions, AtCoderRank, TaskResults{Count, Failure, Penalty,
Score(×100), Elapsed, Status, Pending, Frozen}, TotalResult)。
**ログイン必須化以降に同じ構造が返るかは未検証**であり、
Issue #7/#8 の認証スパイクと連携して再確認が必要。

## 3. 認証境界の整理

| 区分 | 対象 |
| --- | --- |
| 未ログインで取得可 | コンテスト一覧・詳細・ルール、問題一覧・問題文(サンプル・配点含む)、Clar、解説、プロフィール、レート履歴 JSON、`img.atcoder.jp` の配布物 |
| ログイン必須(302→/login 実測) | 順位表(HTML/JSON・virtual・extended)、提出一覧(全提出・自分の提出・フィルタ付き) |
| 未検証 | コンテスト中の Clar の参加者限定公開の有無、ログイン後の内部 JSON の現行構造、言語一覧の取得面 |

既知の周辺事情: oj api-client の PR#175 が報告するように、2025年
3月頃から Cloudflare Turnstile による CAPTCHA が導入されており、
自動ログインは実質不可能。製品方針どおり「公式ブラウザ認証へ移行」
する前提と整合する。ログイン必須ページの増加(順位・提出)は
スクレイピング対策の流れと見られ、今後さらに取得面が狭まる
可能性を織り込む。

## 4. robots.txt・レート制限・サーバーシグナル

`https://atcoder.jp/robots.txt`(2026-11-29 観測):

- `User-agent: *` に対し `/contests/*/standings/`、
  `/contests/*/submissions/`、`/contests/*/clarifications/`、
  `/submissions/`、`/servertime/`、`/users/*/history/` を Disallow。
- `bingbot` に Crawl-Delay: 30、`Google-Extended` /
  `Applebot-Extended` は全拒否。

示唆:

- 順位・提出・Clar・レート履歴は robots 上「クロール禁止」領域。
  個人利用のオンデマンド取得と一括収集の境界は利用条件の確認が必要
  (Issue 化して人間判断を仰ぐ候補)。
- レート制限ヘッダ(X-RateLimit 系)は観測されず。応答は CloudFront
  経由で `x-cache: Miss`、`cache-control: no-cache, no-store,
  must-revalidate, private`、全応答で匿名 `REVEL_SESSION` Cookie を
  発行。明示的な制限値は不明なため、**保守的な間隔(数秒)と
  指数バックオフを自前で設ける**のが安全。
- 一括・高頻度アクセスへの公式な許容量は公開されていない。
  「共有キャッシュ + リクエスト集約 + 適応的ポーリング」
  (基本文書 §13)は必須要件として扱う。

## 5. 既存実装からの参照

| 実装 | 利用経路 | 示唆 |
| --- | --- | --- |
| oj(api-client `atcoder.py`) | `standings/json`、`users/{u}/history/json`、`contests/{c}/submissions` の HTML + `f.*` クエリで提出一覧、`tasks` の HTML 表、問題ページは oj 側で statement をパース | 本スパイクの経路と一致。提出一覧は HTML パース前提 |
| acr-cli(Rust) | `standings/json` の `TaskInfo` で問題一覧を取得、失敗時 `/tasks` HTML にフォールバック | JSON が取れない場合の縮退経路が実在する |
| tamnd/atcoder-cli(Go) | `kenkoooo.com/atcoder` 非公式 API のみ使用 | 公式 HTML を避け非公式 API に寄せる設計例 |
| AtCoder Problems(kenkoooo) | `resources/{contests,problems,merged-problems,contest-problem}.json` + `atcoder-api/v3/user/submissions` 等。週次 submissions.csv.gz | 非公式ながら JSON で網羅的。公式値の正本にはしないが補助・差分検知に有用 |
| kenkoooo proxy | `kenkoooo.com/atcoder/proxy` が atcoder.jp を中継 | 非公式側が公式サイトのブロックを考慮した中継を持つ事実として記録 |

## 6. キャッシュ・鮮度・バックオフの設計入力

TTL は目安であり、実測に基づく保証値ではない。

| データ | 鮮度要求 | 提案 TTL / 方針 |
| --- | --- | --- |
| コンテスト一覧 | 開催予定の検知に必要 | 1時間。開催直前・当日は5分 |
| コンテスト詳細・ルール | 開催中のルール確認 | 開催中は10分、終了後は不変扱いで長期 |
| 問題文・サンプル | 訂正(Clar)の検知が目的 | 版付き保存 + 定期ハッシュ比較(例: 15〜30分)。変更時は新版として保持 |
| Clar | 開催中の必須情報 | 5〜10分。終了後は長期 |
| 解説 | 公開タイミング依存 | 1時間。空→公開の遷移を検知 |
| 順位表 | 競技中は準リアルタイム | 開催中は30〜60秒〜数分(負荷配慮で適応的)。終了後は1時間→長期 |
| 提出一覧(自分) | 結果確定待ち | 提出後は10〜30秒間隔で上限付き、確定後は長期 |
| レート履歴 | コンテスト後の反映 | ユーザー単位で長期キャッシュ。`history/json` は差分でなく全件返却のため容量に注意 |
| AHCツール zip | 不変 | 初回取得後は永続。URL+SHAで版固定 |

共通方針:

- **リクエスト集約**: 同一 URL・同一フィルタの同時要求は1本に
  集約する。順位・提出は「見る人が増えても取得は1系統」にする。
- **バックオフ**: 429・5xx・接続断・CAPTCHA/ログイン画面への
  誤誘導(200だが中身がlogin)を検知したら指数バックオフ
  (例: 1s→2s→4s…上限300s)し、連続失敗時はユーザーへ状態報告
  (AC-08 と整合)。
- **判定の曖昧さ対策**: ログイン必須ページは未ログインだと
  `/login` へ 302 するため、「200 だが login HTML」を
  パース失敗と誤認しないよう、レスポンスの最終URLと内容で
  認証状態を判定する。
- **robots 考慮**: Disallow 対象は個人のオンデマンド閲覧に留め、
  バックグラウンドでの網羅的収集・他人の提出の一括収集は
  行わない設計にする。

## 7. リスクと未解決事項

リスク:

- **取得面の縮小傾向**: 順位・提出のログイン必須化は確認済み。
  今後 Clar・問題文・プロフィールにも広がる可能性がある。
  公式画面フォールバック(ブラウザで開く)を各機能の退避路として
  設計に組み込む。
- **HTML 構造依存**: 問題文は `data-lang`・h3/pre 構造、
  Clar は表構造に依存。いずれも非契約。パーサ契約テストと
  fixture(既知コンテストの保存HTML)で早期検知する。
- **日英併記**: 問題文は ja/en 両セクションが同一 HTML に含まれる。
  言語選択をパース側で正しく行う必要がある。
- **スコア表現**: ABC系は「Score: N points」が問題ページにあるが、
  AHC等は連続スコアで配点表記が異なる可能性。問題タイプ別の
  パース分岐が必要。
- **robots/利用条件**: 順位・提出・Clar・history は Disallow。
  製品としての取得頻度・範囲の方針は人間の判断が必要。

未解決(要フォローアップ):

- ログイン後の `standings/json`・`submissions` が現行でも
  同一構造を返すか(要ログイン検証。Issue #7/#8 と連携)。
- Clar の「Public」列の意味と、非公開項目が未ログイン/参加者に
  どう見えるか。
- 仮想順位・拡張順位(AHC)のログイン後構造と、ローカル計算で
  代替可能な範囲。
- `/servertime` は robots Disallow だが時刻同期(C-02)に使えるか、
  代替として HTML 内の時刻表記や `Date` ヘッダで足りるか。
- コンテスト中のみ公開される情報(問題公開タイミング、
  部門選択状態)の取得面。
- 公式のレート反映タイミングと `history/json` の更新遅延。

## 8. 後続 Issue への引き継ぎ

- #19(AtCoder通信クライアント): 本書 §2 の経路表を入力に、
  公開側(fetcher)と要ログイン側(session 付き fetcher)を分離し、
  認証状態判定(302/login HTML 検知)とバックオフを共通化する。
- #34(競技情報基盤): 順位・提出・レートの鮮度要件は §6 の TTL
  表を初期値とし、共有キャッシュとリクエスト集約を前提に設計する。
- #7/#8(認証・提出スパイク): ログイン後ページの構造再検証を
  引き受ける。standings/json・submissions の現行 HTML/JSON を
  fixture 化する。

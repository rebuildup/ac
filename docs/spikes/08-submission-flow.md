# 提出フロー実機検証スパイク(Issue #8 / P0-3)

AtCoder への提出フローについて、既存ツールの実装解析と公開ページの
確認に基づき、リクエスト契約・言語 ID の出所・結果追跡・
結果不明時の照合方式を整理する。本スパイクでは実際の提出を
行っていない。ログインが必要な画面・エンドポイントは公開範囲で
確認できる範囲に留め、実測が必要な項目は §7 のチェックリストに
残す。

根拠となる要求は `docs/requirements/product-requirements.md` の
C-07・§4、`docs/adr/ADR-0005-correctness-invariants.md` の
不変条件 3・4、`docs/requirements/quality-acceptance.md` §6-3。

## 1. 参照実装

提出処理を持つ既存ツールを `.reference/` に shallow clone して
解析した(いずれも git-ignored の参照物であり、製品の依存には
しない)。

| リポジトリ | 版(HEAD) | 提出経路 |
| --- | --- | --- |
| `qryxip/cargo-compete` | `6d675a0` (2024-06-08) | snowchains 経由、または `oj-api` 経由 |
| `qryxip/snowchains` (`snowchains_core`) | `5496059` (2024-06-08) | AtCoder へ直接 POST(内蔵バックエンド) |
| `online-judge-tools/oj` + `online-judge-tools/api-client` | `d90b0a2` / `615c345` | `oj submit` → `problem.submit_code()` |
| `Tatamo/atcoder-cli` | `f385e71` (2021-10-17) | 自前実装はログイン等のみ。提出は `oj` へ委譲 |
| `kyuridenamida/atcoder-tools` | `b92bc21` (2026-11-24) | `submit_source_code()` が直接 POST(旧式フォーム前提) |

cargo-compete は提出を 2 系統持つ。問題 URL が AtCoder/Codeforces/
yukicoder に合致する場合は snowchains の内蔵バックエンドを使い、
それ以外は `oj-api submit-code` を外部コマンドとして呼ぶ
(`src/commands/submit.rs`)。atcoder-cli は TypeScript 製だが提出
自体は `oj` に委譲しており、独自の提出実装は持たない
(`src/facade/oj.ts`)。したがって実質的な提出実装は
snowchains・oj(api-client)・atcoder-tools の 3 系統である。

## 2. 提出リクエストの契約

### 2.1 送信先とメソッド

3 実装とも `POST https://atcoder.jp/contests/{contest_id}/submit`
に `application/x-www-form-urlencoded` で送る。問題ごとの URL では
なくコンテスト単位の submit エンドポイントであり、対象問題は
フォームフィールドで指定する。

### 2.2 フォームフィールド

| フィールド | 内容 | 出所 |
| --- | --- | --- |
| `csrf_token` | CSRF トークン | 事前 GET したページの hidden input `[name="csrf_token"]` の `value` |
| `data.TaskScreenName` | 問題の screen name(例 `abc430_a`) | URL `/contests/{c}/tasks/{screen_name}` の末尾、または提出フォームの task 選択肢 |
| `data.LanguageId` | 言語 ID(数字列) | 提出フォームの言語選択肢 `#select-lang` / `select[name="data.LanguageId"]` の `option[value]` |
| `sourceCode` | 提出ソース本文 | 送信バイト列をそのままフォーム値にする |

認証は AtCoder のセッション Cookie(`REVEL_SESSION` 系)による。
snowchains は問題ページを GET して `csrf_token` を抽出し、
POST はリダイレクトを追わず 302 の `Location` を検査する。
oj は `/contests/{contest}/submit` を GET してフォーム全体を
パースし、hidden input を `FormSender` が自動収集した上で
`data.TaskScreenName`・`data.LanguageId`・`sourceCode` を上書き
して POST する(requests の既定でリダイレクトを追跡する)。
atcoder-tools は同じ submit ページから先頭の hidden input を
`csrf_token` として拾い、`#select-task` と
`select[data-placeholder="-"]` の選択肢から問題・言語を引く
旧式の実装である。

### 2.3 成功・失敗の判定

- snowchains: `POST` が `302` を返し、`Location` が
  `/contests/{contest}/submissions/me` で始まることをもって受理と
  みなす。それ以外のステータス(200 を含む)は「Submission
  rejected」として失敗扱い。
- oj: リダイレクト追跡後の最終 URL に `/submissions/me` が
  含まれることをもって成功とし、到達した submissions/me ページの
  先頭行を今回の提出として返す。含まれない場合は
  `SubmissionError('it may be a rate limit')` とする。
- atcoder-tools: POST 応答 HTML から `/contests/{c}/submissions/{id}`
  へのリンクを正規表現で拾い、先頭を提出として返す。

共通する成功シグナルは「submit POST が submissions/me 系へ
リダイレクトされる」ことである。失敗時は AtCoder がエラーを
`div[role=alert]` で返すことがあり、oj はこれを警告ログに出す
(`_list_alert`)。

### 2.4 事前に必要な取得

- CSRF トークン: ページ共通の hidden input。問題ページ・
  submit ページ・ログインページのいずれからも取得できる
  (公開ページの GET で `name="csrf_token"` を確認済み)。
- ログイン状態の確認: snowchains は `GET /settings` が 200 か
  302 かで判定し、oj は `GET /contests/agc001/submit` が
  200(ログイン済み)か 302(未ログイン)かで判定する。
- ログイン自体: `GET /login` で CSRF を取り、
  `POST /login` に `username`/`password`/`csrf_token` を送ると
  302 で成功(snowchains・oj・atcoder-cli で一致)。

## 3. 言語 ID の出所

言語 ID は固定値ではなく、**提出時点の提出フォームが提示する
選択肢から取得する**のが正しい設計である。根拠:

- oj は提出前に `problem.get_available_languages()` で問題ページ
  由来の言語一覧を取り、`language_id` がその一覧に含まれることを
  assert してから送る。`guess-language-id` も同じ一覧を対象に
  ファイル名・拡張子・コード内容から候補を絞る。
- snowchains の `RetrieveLanguages` は問題ページ(問題未指定時は
  `/contests/{contest}/submit`)を GET し、`#select-lang option`
  から `value → 表示名` の対応を抽出する。
- cargo-compete は `ATCODER_RUST_LANG_ID = "4050"` という固定値を
  内蔵しつつ、`compete.toml` の `submit.language_id` で上書き
  できる。AtCoder 側の言語プロファイル更新で ID が変われば
  この固定値は陳腐化する。

フォームの DOM は 2 系統の記述が確認できる。問題ページ
(ログイン時)と `/contests/{contest}/submit` の双方に
`action="/contests/{contest}/submit"` のフォームがあり、
`#select-lang` 内の `select[name="data.LanguageId"]` が言語選択、
問題選択は `#select-task`(atcoder-tools)または同等の仕組みで
表される。oj のコメントに「AtCoder はタスクごとに言語が変わり
うるが、ここではその事実を無視している」とあり、**言語一覧は
(コンテスト, 問題)単位で取り直すのが安全**である。

公開ページでの実測(ログアウト状態): 問題ページ
`/contests/abc430/tasks/abc430_a` の HTML には `#select-lang`・
`data.LanguageId`・`data.TaskScreenName` が存在せず、
`csrf_token` の hidden input のみがある。つまり言語選択肢を含む
フォームはログイン時にのみ描画され、言語 ID の取得には
認証済みセッションが必須である。

結論として、C-05 の Judge Profile / 言語プロファイルは
「コンテスト・問題ごとに提出時点でフォームから言語一覧を取得し、
プロファイルが指定する言語名パターン(例: `Rust` を含む選択肢)に
一致する `value` を `data.LanguageId` として使う」方式が必要
である。Issue #13(公式言語一覧の解析)と接続する。

## 4. 結果の追跡

### 4.1 提出一覧ページ(HTML)

`GET /contests/{contest}/submissions/me?page={n}` が自分の提出
一覧を返す。snowchains・oj・atcoder-tools の 3 実装ともこの
ページをテーブルとしてパースしている。列の構成(パーサから復元):

| 列 | 内容 |
| --- | --- |
| 1 | 提出時刻(`%Y-%m-%d %H:%M:%S%z`) |
| 2 | 問題(表示名+URL) |
| 3 | ユーザー |
| 4 | 言語名(選択肢の表示名) |
| 5 | スコア(AHC 系では得点、通常は `-` 等) |
| 6 | コードサイズ(`N Byte`) |
| 7 | 状態(後述) |
| 8 | 実行時間(`N ms`) |
| 9 | メモリ(`N KB`) |
| 10 | 詳細リンク `/contests/{c}/submissions/{id}` |

`/contests/{contest}/submissions`(全ユーザー)にも
`f.Task`・`f.Language`・`f.Status`・`orderBy`・`page` の
クエリで絞り込める(oj `iterate_submission_data_where`)。
`orderBy=created&desc` で古い順に全件走査できる。

### 4.2 状態 JSON エンドポイント

snowchains の `watch_submissions` が使う
`GET /contests/{contest}/submissions/me/status/json?reload=true&sids[]={submission_id}`
は、AtCoder フロントエンド自身のポーリングに相当すると考えられる
内部 JSON である。レスポンスは概ね

```json
{ "Interval": 1000, "Result": { "{submission_id}": { "Html": "...", "Score": "..." } } }
```

の形で、`Interval` が非 null の間はジャッジ中(`Html` は
`N/M AC` のような進捗文字列)、`Interval` が null になると確定
(`Html` は `[verdict, "X ms Y KB"]` の 2 要素)。`sids[]` は
複数指定でき、提出ごとに別タスクでポーリングする構成になっている。

### 4.3 状態の種類

パーサが扱う状態文字列: `AC` `CE` `RE` `WA` `MLE` `TLE` `OLE`
`IE` `WJ` `WR`、および `N/M [verdict]` 形式のジャッジ中表示。
oj はさらに `QLE`/`CLE` 系の揺れを列挙に含める。AHC 系コンテスト
では AC/WA ではなくスコア列に得点が入るため、状態列の意味づけは
コンテスト種別(Algorithm/Heuristic)で分岐させる必要がある
(product-requirements §1「AHC を Algorithm のテストランナー
拡張として設計しない」と整合)。

### 4.4 待機ポリシーの実例

- cargo-compete: submit 成功後、`--no-watch` でなければ
  `WatchSubmissions` で submissions/me を取得し、未確定
  (`WJ`/`WR`/`Judging`)の提出について status/json を
  `Interval` 指定の間隔でポーリングして確定まで追う。
- oj: 結果ページをブラウザで開くだけで、CLI 側のポーリングは
  持たない。
- atcoder-tools: 提出後の追跡機能はない。

## 5. 結果不明時の照合設計

### 5.1 「不明」が起きる経路

POST 送信後に応答が確定しないケース: TCP 切断、タイムアウト、
5xx、プロキシ障害、ローカルプロセス死。AtCoder 側では既に
submission が作成されている可能性がある。逆に「応答が失敗を
示した」場合でも、サーバが受理してエラー画面を返した可能性を
排除できないため、**302 系の明確な受理以外は原則すべて
「不明」候補として扱う**のが安全である。

### 5.2 提出意図レコード

送信前に以下を永続化する(ADR-0005 不変条件 3「提出バイト列の
固定」とデータ所有権「提出意図はデーモン管理のローカルデータ」に
対応)。

- `contest_id`、`problem_screen_name`(=`data.TaskScreenName`)
- `language_id` とその表示名、言語一覧の取得時刻
- 送信バイト列の SHA-256、バイト長、文字コード
- `attempted_at`(POST 送信開始時刻、ローカル時計)+ 送信試行 ID
- 状態: `intent → sending → accepted / unknown → reconciling →
  matched / not_accepted → final`

### 5.3 照合手順

`unknown` に遷移したら再送せず、以下で公式履歴と照合する。

1. `GET /contests/{contest}/submissions/me?page=1..N` を
   `attempted_at` 前後の時間窓(目安 ±10 分、ページネーションは
   新しい順)で走査する。
2. 候補行のフィルタ: 問題 = 対象 screen name、言語名 = 選択した
   表示名、コードサイズ = 送信バイト長、提出時刻が送信試行と
   矛盾しない。
3. 候補が 1 件に絞れたら詳細ページ
   `/contests/{contest}/submissions/{id}` でソース表示を取得し、
   表示ソースのバイト列(HTML エスケープを復元したもの)の
   SHA-256 が意図レコードと一致するか確認する。これが最も強い
   照合である。ソース表示が取れない場合は (問題, 時刻, 言語名,
   サイズ) の 4 条件一致をもって受理とみなし、確度を記録に残す。
4. 照合できたら `submission_id` を記録して `matched` →
   結果追跡へ。公式履歴に一致がなく、かつ送信試行から十分な
   時間(目安 15 分)が経過したら `not_accepted` とし、
   **ユーザーの明示的な再送判断を経て**新しい intent として
   再送する(§6)。

照合キーにソースハッシュを直接使えないのは submissions/me の
一覧にソースが含まれないためであり、詳細ページのソース表示に
依存する。この表示形式(シンタックスハイライト・行番号・
エスケープ)は実機検証で確認が必要(§7)。

### 5.4 状態機械の整理

```
intent ──send──> sending ──302→submissions/me──> accepted(submission_id 確定)
                     │
                     ├── 応答欠落/不明瞭 ──> unknown ──> reconciling
                     │                              │
                     │                    ┌─────────┴──────────┐
                     │                 matched          not_accepted
                     │                    │            (時間窓経過+一致なし)
                     │                    ▼                  │
                     │                 accepted              ▼
                     │                                       intent
                     │                                  (再送は人間判断)
                     │
                     └── 送信前失敗(DNS/接続拒否等、未送信が確実)
                          └──> intent(自動再試行可)

accepted ──status 追跡──> final(AC/WA/.../スコア確定)
```

「送信前失敗」と「送信後不明」の境界は、TCP 接続確立前の失敗
(DNS 解決失敗・接続拒否)のみ自動再試行を許し、接続確立後の
あらゆる不明瞭さは `unknown` に倒す。

## 6. 重複防止

AtCoder の提出 API に冪等キー・重複排除の仕組みは存在しない。
同一内容の POST を 2 回送れば 2 件の submission が作られる。
したがって:

- POST の自動リトライは一切行わない。リトライは必ず
  `unknown → reconciling → not_accepted` を経て、人間または
  明示的なポリシーが新 intent を発行する形に限定する。
- `unknown` のまま放置された intent はデーモン再起動後も
  永続化されており、起動時に `reconciling` へ復帰して照合を
  再開できる(AC-08「不明な提出結果」の復旧に対応)。
- atcoder-tools の `--unlock-safety` が示すように「同一問題へ
  複数回提出したい」正当なユースケースは存在するため、
  重複防止は「拒否」ではなく「照合と記録」によって実現する
  (ADR-0005 不変条件 4「重複の可能性は通知するが意図した
  再提出は妨げない」)。
- レート制限: oj は失敗応答を「it may be a rate limit」と
  注記しており、連続 POST は制限されうる。照合ポーリングも
  `submissions/me` への GET 連打になるため、status/json の
  `Interval` を尊重した間隔制御が必要。

## 7. 実機検証チェックリスト(要人間作業)

以下はログイン済みセッションを用いた 1 回限りの実提出で確認
する項目である。対象はユーザーが指定する許可済みテスト対象
(例: practice コンテスト等)に限定し、提出は 1 件のみ行う。
実施前に #7(認証スパイク)の結果でセッション取得方式を確定
させる。

1. **フォーム HTML の実測**: ログイン状態で問題ページと
   `/contests/{contest}/submit` を GET し、`#select-lang`・
   `select[name="data.LanguageId"]`・`data.TaskScreenName` の
   実際の DOM、hidden input 一覧、`action`/`method` を記録する。
   snowchains が問題ページから `csrf_token` を取る経路と、
   oj が submit ページのフォームを丸ごと使う経路のどちらが
   安定かを判断する材料にする。
2. **言語一覧の実測**: `#select-lang option` の `value`/表示名を
   全件取得し、Rust の ID が cargo-compete の `4050` と一致するか、
   Judge Profile の言語名パターンで一意に選べるかを確認する。
   `(contest, problem)` ごとの差異も記録する。
3. **CSRF の有効範囲**: 取得した `csrf_token` が別ページの POST
   (submit)にそのまま使えるか、セッション Cookie との対応関係を
   確認する。
4. **POST 応答の実測**: `POST /contests/{contest}/submit` の
   実際のステータスコード・`Location` ヘッダ・失敗時の
   `div[role=alert]` 本文を記録する。リダイレクトを追うか
   追わないかで実装が変わるため、両方の見え方を押さえる。
5. **受理→追跡**: submissions/me 先頭行から `submission_id` を
   確定し、status/json の実際の JSON 形状(`Interval`/`Result`/
   `Html`/`Score`)と遷移を記録する。`N/M` 進捗表示の有無、
   AHC 系でのスコア表現も確認する。
6. **照合手順のドライラン**: 作成した提出について §5.3 の
   手順(一覧フィルタ→詳細ページのソース表示→ハッシュ照合)を
   実行し、ソース表示からバイト列を復元して SHA-256 が一致する
   かを確認する。一致しない場合のフォールバック(4 条件一致)の
   確度を評価する。
7. **結果不明の再現(可能な範囲で)**: 送信直後にクライアント側で
   接続を切る等で `unknown` を人工的に作り、照合が正しく
   `matched` に到達することを確認する。困難な場合は照合ロジックの
   単体検証(fixture ベース)で代替し、その旨を記録する。
8. **証跡**: 上記のリクエスト/レスポンス(認証情報・ソース本文を
   除く)を本ディレクトリの続報または ADR として記録する。

## 8. 未決事項

- status/json エンドポイントは非公式の内部 API であり、
  AtCoder のフロントエンド更新で変更されうる。submissions/me
  の HTML パースをフォールバックとして保持する設計が妥当。
- AHC 系コンテストでの status 文字列・スコア列の意味づけは
  #11(AHC 公式ツール形式)の結果と合わせて確定する。
- 提出ソースの文字コード: `sourceCode` フォーム値は UTF-8
  前提と考えられるが、Shift_JIS 等の送信可否は未検証。
  Judge Profile 側でエンコーディングを管理対象にする。

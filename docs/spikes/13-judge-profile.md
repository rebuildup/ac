# P0スパイク: Judge Profile の設計と公式言語一覧の解析検証

- Issue: rebuildup/ac#13
- 関連: `docs/requirements/product-requirements.md` C-05、
  `docs/requirements/architecture.md` §6、
  `docs/requirements/quality-acceptance.md` AC-03
- 検証日: 2026-11-29
- スキーマ案: `docs/spikes/13-judge-profile-schema.md`
- 機械可読ドラフト: `docs/spikes/13-judge-profile.schema.json`
- 例: `docs/spikes/examples/judge-profile.sample.json`

## 結論

公式の言語・実行環境情報は、公開 HTML と TOML インストールスクリプトから
CI で機械取得できる。正本は `language-update/2025-10/language-list.html`
と各言語の TOML とし、コンテストの rules ページは補助的な交差検証に使う。
数値の `atcoder_language_id` だけは未認証では確認できず、認証済み提出画面
または別の公式経路が必要である。

この結果から、版・取得元・ハッシュ・未知項目を持つ Judge Profile を
CI 生成の不変成果物として設計した。クライアントはプロファイルを検証して
使い、AtCoder の HTML/TOML を直接スクレイプしない。失敗時は最後に検証済みの
プロファイルを保持し、更新は検証完了後にだけ公開する。

## 1. 公式ソースの構造

### 1.1 告知と言語一覧ページ

新ジャッジは AtCoder Beginner Contest 428(2025-10-18)から運用開始と
告知されている。告知ページは使用可能な言語・ライブラリ一覧として
`https://img.atcoder.jp/file/language-update/2025-10/language-list.html`
を指す。この一覧ページは未認証で取得でき、静的 HTML で構成される。

確認した一覧ページの性質:

- ページ先頭に「この一覧の情報は 2026/06/16 11:00 時点のものです」とある。
- `<details>` 要素が 117 件あり、各言語が 1 ブロックになる。
- 各ブロックの `<summary>` に表示名(例: `Rust (rustc 1.89.0)`)がある。
- 内側の表は `ファイル名`、`コンパイルコマンド`、`実行時環境変数`、
  `実行コマンド`、`ライブラリ`、`インストールスクリプト` の行を持つ。
- `ファイル名`、`実行コマンド`、`インストールスクリプト` は 117 件すべてに
  存在する。`コンパイルコマンド` は 98 件、`実行時環境変数` は 20 件、
  `ライブラリ` は 63 件に存在し、残りは行自体がない。
- `{memory:b}`、`{memory:kb}`、`{memory:mb}` は問題のメモリ制限で
  実行直前に置換されるプレースホルダとして説明されている。
- インストールスクリプトは 117 件すべて `language-update/2025-10/*.toml`
  へのリンクになっている。

このページは表示用 HTML だが、構造が単純で機械解析しやすい。
ただしクラス名や表構造は将来変わり得るため、パーサは「117 件の
`<details>`」「必須行の存在」「TOML リンクが 117 件」を契約として検証し、
崩れた場合は fail closed にする。

### 1.2 コンテスト rules ページ

`/contests/{contest_id}/rules` にも `Language | Compile / Interpreter |
Execution Command` の表がある。`language-test-202505`、`abc430`、
`abc483` の 3 コンテストで確認したところ、言語名の集合は 117 件で
言語一覧ページと一致した。一方で順序は一致せず、rules ページ側は
一覧ページより新しい言語が末尾寄りに並ぶ。

rules ページは次の点で一覧ページより情報量が少ない。

- 提出ファイル名を持たない。
- 実行時環境変数を持たない。
- ライブラリ一覧を持たない。
- インストールスクリプトやライセンス情報を持たない。
- 表示名・コンパイル/インタプリタ・実行コマンドだけを持つ。

したがって rules ページは正本ではなく、一覧ページと TOML から生成した
プロファイルの交差検証に使う。特に `display_name`、compile/interpreter、
execution command の一致確認に有効である。

### 1.3 TOML インストールスクリプト

各言語の TOML は一覧ページより構造化されており、プロファイル生成の
主入力として最も有望である。代表例として Rust、C++23、Python、Go の
TOML を確認した。

共通して確認できたキー:

- `language`: 提出検索で使う言語ファミリー名。
- `display`: 提出画面の言語選択肢に表示される文字列。一覧ページの
  `<summary>` と一致する。
- `license`: 言語本体のライセンス。
- `library`: ライブラリ名ごとの `version`、`indirect`、`license`。
- `filename`: 提出ソースのファイル名。
- `install`: インストール手順のシェルスクリプト。
- `compile`: bash へ渡すコンパイル/構文チェック用スクリプト。
- `object`: コンパイル成否を判定する `/judge` からの相対パス。
- `environment`: 実行時だけ追加する環境変数。
- `execution`: shell を介さず直接起動する argv 配列。

TOML コメントには実行環境も明記されている。少なくとも Rust の
`088-1-82-0_rustc.toml` では、OS が Ubuntu 24.04.1、カレントディレクトリが
`/judge`、既定環境変数が `HOME=/home/runner`、`LANG=C.UTF-8`、
`PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`、
`ATCODER=1` と記載されている。

実行契約として重要な点:

- `compile` は bash スクリプトとして実行される。
- コンパイル成否は終了コードではなく `object` のファイル存在で判定する。
- `execution` は argv 配列であり、shell 構文を使えない。
- `environment` と `execution` の値では `{memory:b|kb|mb}` が実行直前に
  問題のメモリ制限で置換される。
- `environment` は実行時だけ有効で、install/compile スクリプトには
  影響しない。

Rust の TOML は `install` 内に Cargo.toml を生成しており、
`edition = "2024"` と複数 crate の `version`/`features` を確認できた。
一方、`library` テーブルは解決済みライブラリとライセンスを持つが、
features は持たない。したがって dependencies は「manifest の制約・
features」と「library テーブルの解決版・indirect・license」を
必要に応じて結合する設計にした。

注意点として、TOML ファイル名は版を安定して表さない。例として
`C++23 (GCC 15.2.0)` に対応するファイル名は `017-23_gcc_14-2-0.toml`、
`Go (go 1.25.1)` は `051-1-23-2_gc.toml` であり、表示版とファイル名の
数字が一致しない。版の正本は TOML の `display`、`install`、
`library` の内容であり、ファイル名は provenance としてだけ扱う。

### 1.4 提出画面と言語 ID

未認証で `/contests/language-test-202505/submit` と
`/submissions` を取得すると、いずれもログイン画面へリダイレクトされる。
したがって今回の調査では数値の `atcoder_language_id` を公式経路で
確認できなかった。

公開情報から分かる言語 ID の所在:

- 提出フォームには `select[name="data.LanguageId"]` があり、
  `<option value="...">` が言語 ID と表示名を持つ。
- online-judge-tools の AtCoder クライアントも同じ selector を使い、
  `value` を持たない先頭 option を除外して言語一覧を取得している。
- TOML の `display` は「提出画面における言語選択で表示される文字列」
  と明記されており、`display_name` から `atcoder_language_id` への
  結合キーとして使える。
- 新ジャッジの ID が 60xx 番台であるという第三者情報はあるが、
  公式契約ではないためプロファイルへ固定値として埋め込まない。

以上から、言語 ID は「公開一覧では未知、認証済み提出画面で確認可能」
として扱う。C-05 の完全な提出対応には、認証済みページを CI で一度だけ
取得する経路、または AtCoder 公式の別経路が必要になる。

## 2. Judge Profile スキーマ

スキーマ案は `13-judge-profile-schema.md` と
`13-judge-profile.schema.json` に記録した。要点は次の通り。

- トップレベルは `schema_version`、`profile`、`sources`、`environment`、
  `languages`、`unknowns`。
- `profile.id` は `judge_update` と `language_list` の SHA-256 prefix を
  含む不変 ID とし、`sources` は取得 URL・取得時刻・SHA-256 を持つ。
- `environment` は Ubuntu 24.04.1 / x86_64 / `/judge` / 既定環境変数 /
  compile=bash、run=direct_exec、memory placeholder、limits は問題依存、
  という実行契約を保持する。
- `languages[]` は `key`、`display_name`、`language`、
  `implementation`、`edition`、`atcoder_language_id`、`filename`、
  `compile`、`run`、`install`、`dependencies` を持つ。
- 未知項目は `null` と `unknowns[]` の組で表し、`severity` を
  `info` / `warning` / `error` に分ける。

`docs/spikes/examples/judge-profile.sample.json` では Rust 1 件を例示し、
`atcoder_language_id=null` と `coverage.complete=false` で
「ID 未確認」「部分サンプル」を明示した。サンプルはドラフト schema に対して
JSON Schema validation を通過している。

## 3. 生成・検証・配布パイプライン

推奨パイプラインは次の通り。CI が正本生成を担い、クライアントは
検証済み成果物だけを消費する。

```text
schedule / announcement watch / manual trigger
  -> fetch official sources
  -> parse language-list HTML + install TOML (+ rules pages for cross-check)
  -> validate source coverage and schema contract
  -> generate canonical candidate profile
  -> diff against current published profile
  -> run contract and smoke verification
  -> publish immutable artifact + update pointer atomically
  -> clients fetch manifest/profile, verify hash, keep last good on failure
```

### 3.1 Fetch

- 対象は告知ページ、`language-list.html`、117 個の TOML、必要に応じて
  rules/task ページ、認証済み submit ページ。
- 取得は CI のみが行う。条件付き GET(ETag/Last-Modified)とキャッシュを使い、
  クライアントや複数開発者の端末から公式サイトへ分散アクセスしない。
- 取得物は生バイト列のまま CI artifact または一時ストレージへ保存し、
  SHA-256 を記録する。解析失敗時に再解析できるようにする。
- 初回の全 TOML 取得は 117 request 程度になるため、週次または告知検知時に
  限定し、レート制限・リトライ・指数バックオフを入れる。通常の差分監視は
  `language-list.html` と告知ページのハッシュ確認を先に行う。

### 3.2 Parse

- `language-list.html` から 117 件の `display_name`、filename、compile、
  env、run、library、install script URL を抽出する。
- 各 TOML を parse し、`language`、`display`、`filename`、`compile`、
  `object`、`environment`、`execution`、`library` を取得する。
- `display_name` は一覧ページと TOML `display` の一致を必須とする。
  rules ページとも照合するが、rules ページを正本にはしない。
- TOML の `install` スクリプト自体はプロファイルへ全文埋め込まない。
  ジャッジ環境再現には `compile`/`object`/`environment`/`execution` と
  `library` が本質であり、install 手順は provenance として URL/ハッシュを
  残す。ローカル環境構築が必要になった場合だけ別 artifact として扱う。

### 3.3 Validate contract

公開前に次を fail closed で検証する。

- JSON Schema validation。
- `languages` が期待件数(現行 117)と一致し、`display_name`/`key` が一意。
- 全言語に `filename`、`run.argv`、`install.url`、`install.sha256` がある。
- `compile.required=true` の言語は `compile.object` を持つ。
- `environment.execution_contract` が公式コメントと一致する。
- `atcoder_language_id` が null の言語は `unknowns` に warning 以上で記録。
- dependencies の `version`/`constraint`/`features`/`indirect`/`license` は
  確認できた範囲だけを入れ、未確認は null/unknown とする。
- rules ページの compile/interpreter・execution command とプロファイルの
  `compile.script`・`run.argv` が矛盾しない。rules ページの compile 欄は
  表示用に正規化されている可能性があるため、完全一致ではなく
  TOML を正本として差分レポートに出す。

### 3.4 Diff and candidate generation

- canonical JSON へ正規化し、前回公開プロファイルと機械 diff を取る。
- diff は言語単位で `added` / `removed` / `changed` を分類し、
  version、compile、run、env、dependencies の変更を要約する。
- `language_count` の急減、全言語の command 一括変更、未知フィールドの
  大量発生は自動公開せず、人間レビューまたは追加検証へ回す。
- 候補プロファイルは `profile.id`、`generated_at`、全ソースハッシュを持つ
  不変 artifact として保存する。`latest` を直接上書きしない。

### 3.5 Verify

- 契約テスト: 既知の Rust/C++/Python/Go について、compile script、
  object path、run argv、env、主要 dependency version が fixture と一致。
- 実行互換 smoke: 対応を宣言した言語 subset だけを、Ubuntu 24.04 x86_64
  相当の CI runner/container で compile→run する。117 言語全部を毎回
  実行する必要はなく、P1 では主要言語から始める。
- 言語 ID 検証: 認証済み submit ページ取得が利用可能になったら、
  `display_name` と option 表示の一致、ID の一意性、ID null 言語の残数を
  検証する。未認証のままなら `atcoder_language_id` は null を許容し、
  submission 機能だけを制限する。
- 依存検証: `library` テーブルの license 欠落、version 欠落、
  indirect フラグ欠落を検出する。features が manifest にある生態系では
  manifest 側も parse する。

### 3.6 Publish and rollback

- 公開単位は immutable profile JSON と、現在有効な profile を指す
  小さな manifest(`latest` pointer)に分ける。
- manifest 更新は検証成功後にだけ行い、可能な限り atomic にする。
  具体的な保管先(GitHub Release asset、リポジトリ内 versioned path、
  別ストレージ)は配布設計で決めるが、スキーマ上は URL + SHA-256 で
  参照できる。
- クライアントは起動時または明示的 sync 時に manifest を取得し、
  profile JSON の SHA-256 を検証してから schema validation を行う。
- クライアント側検証または smoke に失敗した場合、そのプロファイルを
  `rejected` として記録し、最後に検証済みの profile を使い続ける。
- 公開済みプロファイルが後から問題を起こした場合は、manifest の pointer を
  直前の profile ID へ戻す rollback を行う。profile artifact 自体は削除せず、
  `yanked`/`superseded` の状態だけを manifest 側で表現する。
- 「最新を取得できない」「検証に失敗した」「hash が一致しない」場合は
  常に last-known-good へフォールバックし、オンライン必須にしない。

## 4. ジャッジ互換実行の選択肢

公式実行環境は Ubuntu 24.04.1 / x86_64 / `/judge` / direct exec /
bash compile である。ローカル実行の互換性はこの環境へどれだけ近いかで
評価する。

| 方式 | 互換性 | 評価 |
| --- | --- | --- |
| Linux x86_64 ネイティブ | 最も高い | 第一候補。OS・arch・パス・exec semantics が最も近い |
| WSL2 | 高いが計測差あり | Linux userland を動かせるが、仮想化・CPU 計測・ファイルシステム差を capability として明示する必要がある |
| OCI コンテナ(Ubuntu 24.04 x86_64) | 高い | イメージで OS/arch を固定できるが、cwd/env/argv/direct exec を変えないこと、`/judge` マウント、デバイス・権限差を契約化する必要がある。今回は基盤を作らない |
| macOS ネイティブ | 低い | OS/arch が異なり、ジャッジ互換実行の根拠にはならない。開発用実行としては別 capability に分ける |
| リモート Linux CI/VM | 高い | ローカル資源を使わない検証経路として有効。提出可否や秘密情報の扱いは別途設計が必要 |

推奨する実行契約は「x86_64 Ubuntu 24.04 userland を目標に、runner が
native Linux / WSL2 / container / remote のどれで実現したかを capability
として報告する」ことである。完全互換を名乗れるのは OS・arch・主要
ツールチェーン・exec semantics を検証できた環境だけとし、WSL2 や
container では CPU 時間・メモリ挙動・ファイルシステム性能を
「近似」として扱う。

## 5. リスクと既知の不明点

### リスク

- 公式 HTML/TOML の構造変更で parser が壊れる。契約検証と fail closed で
  緩和するが、変更検知の監視が必要。
- rules ページは言語集合の交差検証には使えるが、順序や表示が一覧と
  異なるため正本にしない。
- TOML ファイル名は版を表さないため、ファイル名から版を推測する
  実装は誤る。
- `atcoder_language_id` は認証が必要で、公開情報だけでは完全な
  submission 対応を検証できない。
- dependencies は言語により構造が異なり、Rust のように manifest の
  features と library テーブルの解決版を結合する必要がある。
- `{memory:*}` placeholder、direct exec、object 存在判定を誤ると
  ローカル実行が公式とずれる。
- install スクリプトは実行環境構築用であり、外部 download を含む。
  プロファイルは再現情報を持つが、ローカル環境の自動再構築は別課題。

### 既知の不明点

- 全 117 TOML が同じキー構成・コメント規約を持つかは未検証。
  今回は代表 4 言語だけを確認した。
- `atcoder_language_id` の現在値と、submit ページ HTML の現行構造は
  認証済み取得が必要。
- OS の kernel/glibc/CPU microarchitecture、ディスク・ネットワーク制限は
  公式一覧からは確認できない。
- 時間・メモリ制限のグローバル既定値は問題ページ側にあり、
  Judge Profile には問題依存値として残す設計にした。
- 公開プロファイルの配布先(GitHub Release、リポジトリ versioned path、
  別ストレージ)は未決定。

## 6. 次の検証・実装への引き継ぎ

- `language-list.html` と TOML を parse する CI ジョブの最小実装。
- 117 TOML 全件の schema/キー網羅性チェック。今回の代表確認を全件へ広げる。
- 認証済み submit ページから `display_name`→`atcoder_language_id` を
  解決する別スパイクまたは C-01 認証基盤との接続。
- 主要言語の judge-compatible smoke を x86_64 Ubuntu 24.04 runner で実行し、
  compile/object/run/env の契約を実測する。
- 配布 manifest と last-known-good rollback を実装する際に、artifact の
  保管先と署名/ハッシュ検証方式を ADR で決める。

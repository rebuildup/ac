# Judge Profile スキーマ案

- Issue: rebuildup/ac#13
- 関連: `docs/requirements/product-requirements.md` C-05、
  `docs/requirements/architecture.md` §6、
  `docs/requirements/quality-acceptance.md` AC-03
- 機械可読ドラフト: `docs/spikes/13-judge-profile.schema.json`
- 例: `docs/spikes/examples/judge-profile.sample.json`

## 1. 目的

Judge Profile は、AtCoder が公開する言語・実行環境の公式情報を、
クライアントがそのまま消費できる版管理済み成果物へ変換したものである。
公式言語 ID、コンパイラ版、ライブラリ版、コンパイル/実行条件を
アプリケーションコードへ定数として埋め込まず、CI が生成・検証・公開した
プロファイルを正本として参照する。

この文書は P0 スパイクの設計案であり、実装済みスキーマではない。
フィールド名と構造は `judge-profile/v1` として扱い、後続の実装で
変更する場合は schema version を更新する。

## 2. 設計原則

1. **CI 生成・不変成果物**: プロファイルは CI が公式ソースから生成し、
   `profile.id`、`generated_at`、ソースハッシュを持つ不変スナップショットとする。
   クライアントは取得・解析・再生成を行わず、検証済みプロファイルだけを読む。
2. **公式事実と派生情報の分離**: 公式ページ/TOML に存在する値はそのまま記録し、
   内部キーや正規化名は `key` のような派生フィールドとして分ける。
   派生値を公式値として扱わない。
3. **未知は未知のまま残す**: 公式ソースから確認できない値は `null` とし、
   `unknowns` に path・理由・severity を記録する。推測値、既定値、
   他言語からの類推を公式値として補完しない。
4. **実行契約を構造化する**: コンパイルは bash スクリプト、実行は shell を
   介さない argv 配列、実行時環境変数は map として保持する。
   `{memory:b|kb|mb}` のような問題依存プレースホルダを展開せず、
   実行時契約の一部として保持する。
5. **言語 ID を表示名から分離する**: `display_name` は提出画面の言語選択肢と
   TOML `display` の結合キーとして使い、`atcoder_language_id` は認証済み
   提出画面などで確認できた場合だけ数値を入れる。公開一覧だけでは ID を
   確定できないため、未確認時は `null` + `unknowns` とする。

## 3. トップレベル構造

| フィールド | 型 | 必須 | 意味 |
| --- | --- | --- | --- |
| `schema_version` | string | yes | スキーマ版。現行案は `judge-profile/v1` |
| `profile` | object | yes | プロファイル識別・生成情報・対象言語数 |
| `sources` | array | yes | 取得した公式ソースの URL・取得時刻・SHA-256 |
| `environment` | object | yes | OS/arch、作業ディレクトリ、既定環境変数、実行契約 |
| `languages` | array | yes | 言語ごとの公式実行条件 |
| `unknowns` | array | yes | 未確認・非公開・サンプル省略などの明示記録 |

`profile` の主なフィールド:

| フィールド | 意味 |
| --- | --- |
| `id` | `judge_update`、公式一覧のスナップショット、ソースハッシュ prefix を組み合わせた不変 ID。例: `atcoder-2025-10/2026-06-16/781c93a73c58` |
| `judge_update` | 公式告知上のジャッジ更新識別子。例: `2025-10` |
| `generated_at` | CI がプロファイルを生成した時刻。ソース取得時刻とは分ける |
| `generator` | 生成ツール名と版。再現・監査用 |
| `coverage` | サンプル/部分生成を明示するための言語数・期待数・完了フラグ。省略時は完全プロファイルを意味しないため、公開物では必須にする |

`sources` の各要素は `role`、`url`、`fetched_at`、`sha256` を持つ。
`role` は `announcement`、`language_list`、`contest_rules`、
`install_script`、`task_page`、`submit_page`、`other` のいずれか。
公式一覧・告知・ルール・問題ページ・インストールスクリプトを
同じ provenance 契約で記録する。

## 4. `environment`

ジャッジ共通の実行環境を表す。言語ごとの差分ではなく、公式インストール
スクリプトのコメントと実行契約から確認できる共通部分だけを入れる。

| フィールド | 現行案の値/規則 |
| --- | --- |
| `os.name` / `os.version` | `Ubuntu` / `24.04.1`。インストールスクリプトの実行環境コメントに基づく |
| `arch` | `x86_64`。Linux 向けバイナリ配布と Rust host triple から確認 |
| `working_directory` | `/judge` |
| `default_env` | `HOME=/home/runner`、`LANG=C.UTF-8`、`PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`、`ATCODER=1` |
| `execution_contract.compile_shell` | `bash`。コンパイルスクリプトは bash へ渡される |
| `execution_contract.run_mode` | `direct_exec`。実行コマンドは shell を介さず直接起動される |
| `execution_contract.cwd` | `/judge` |
| `execution_contract.memory_placeholders` | `{memory:b}`、`{memory:kb}`、`{memory:mb}` を実行直前に問題のメモリ制限で置換 |
| `execution_contract.limits_source` | `per_problem`。時間・メモリ制限の具体値は問題ページ側にあり、Judge Profile へ固定値として埋め込まない |

カーネル、glibc、CPU microarchitecture、ディスク容量、ネットワーク制限は
今回の公式ソースでは確認できないため `unknowns` に記録し、
ローカル互換実行の保証範囲へ含めない。

## 5. `languages[]`

各言語は公式一覧の 1 エントリに対応する。表示名は提出画面の言語選択肢と
TOML `display` の結合キーとして扱い、順序は公式一覧順を保持する。

| フィールド | 型 | 意味・規則 |
| --- | --- | --- |
| `key` | string | プロファイル内部の安定キー。公式値ではない。例: `rust-rustc-1.89.0` |
| `display_name` | string | 公式表示名。例: `Rust (rustc 1.89.0)` |
| `language` | string | TOML `language` の言語ファミリー名。例: `Rust` |
| `implementation.name` / `version` | string / string\|null | コンパイラ・インタプリタ名と版。例: `rustc` / `1.89.0` |
| `edition` | string\|null | 言語エディション/標準を公式情報から確認できる場合だけ入れる。例: Rust の `2024`。確認できなければ `null` |
| `atcoder_language_id` | integer\|null | 提出 API が要求する数値言語 ID。公開情報だけでは確定しないため、未確認時は `null` |
| `filename` | string | 提出ソースを置くファイル名。例: `src/main.rs` |
| `compile.script` | string\|null | bash へ渡すコンパイルスクリプト。コンパイル不要なら `null` |
| `compile.object` | string\|null | コンパイル成否判定に使う `/judge` からの相対パス。公式仕様上、終了コードや出力ではなくこのファイルの存在で判定する |
| `compile.required` | boolean | コンパイル/構文チェック工程が必須か。`object` がある場合は通常 `true` |
| `run.argv` | string[] | shell を介さず直接起動する実行 argv。1 要素以上必須 |
| `run.env` | object | 実行時だけ追加・上書きする環境変数。値は文字列。プレースホルダを含めてよい |
| `install.script_name` | string | 公式 TOML ファイル名。例: `088-1-82-0_rustc.toml` |
| `install.url` | string | インストールスクリプトの公式 URL |
| `install.media_type` | string | 現行案では `application/toml` |
| `install.sha256` | string | 取得した TOML バイト列の SHA-256 |
| `dependencies[]` | array | ライブラリ/依存の名前・版・制約・features・間接性・ライセンス・出所 |

`dependencies[]` の各要素:

| フィールド | 意味 |
| --- | --- |
| `name` | 依存名。Cargo の場合は manifest 上の crate 名を優先する |
| `version` | 解決済み版。公式 TOML `library.<name>.version` などから確認できる場合だけ入れる |
| `constraint` | manifest 上の版制約。例: `=0.2.0`。確認できなければ `null` |
| `features` | manifest 上の feature 一覧。features を持たない生態系では `null`、持つが未確認なら `null` + `unknowns` |
| `indirect` | 直接依存か、他依存経由の間接依存か。TOML `library.*.indirect` を優先する |
| `licenses` | 公式 TOML が示すライセンス名と URL。SPDX Identifier を優先する |
| `source` | `install_script`、`contest_rules`、`submit_page`、`unknown` のいずれか |

依存の重複は許可する。Rust のように同名 crate の複数版が解決される場合が
あるため、一意性は `name` ではなく `(name, version, constraint)` で判断する。
`dependencies` が direct manifest の要約なのか resolved library table の
全件なのかは、生成器の契約で固定し、プロファイル利用側が件数だけで
完全性を推測しないようにする。

## 6. 未知項目の扱い

未知項目は次の 2 段階で表す。

1. 値そのものは `null` にする。`0`、空文字、仮の版番号、他言語の値で埋めない。
2. `unknowns[]` に `{ path, reason, severity }` を追加する。
   `path` はプロファイル内の JSON Pointer 風パス、`severity` は
   `info` / `warning` / `error` とする。

severity の目安:

- `info`: 公式が公開していないが、ローカル実行や診断には必須ではない
  （カーネル詳細、glibc patch、サンプルの省略など）。
- `warning`: 公式値は存在するが今回の取得経路では確認できない
  （認証が必要な提出画面の言語 ID など）。利用側は機能制限を表示する。
- `error`: 必須契約を構成できない、またはソース間で矛盾し解消できない。
  プロファイルは検証失敗として公開しない。

「フィールドがない」と「値が未知である」を混同しない。スキーマで必須の
フィールドは常に存在させ、値が不明なら `null` と `unknowns` を使う。
任意フィールドを省略して未知を表現してはいけない。

## 7. バージョン・ハッシュ・差分

- `schema_version` はスキーマ構造の版、`profile.id` は公式情報の
  スナップショット版を表す。両者を混ぜない。
- `sources[].sha256` は取得した各公式成果物のバイト列ハッシュ。
  `profile.id` には `language_list` の SHA-256 prefix を含め、
  同じ `judge_update` 名でも内容が変われば別プロファイルとして扱う。
- `generated_at` は生成時刻、`sources[].fetched_at` は取得時刻。
  再取得で内容が同じでも時刻は変わるため、差分判定はハッシュと
  正規化済み内容で行い、時刻だけで更新扱いしない。
- 公開物の完全性は、配布マニフェストまたは release artifact が
  プロファイル JSON 全体の SHA-256 を持つ方式を推奨する。
  プロファイル自身へ自己参照ハッシュを埋め込まない。
- 差分は canonical JSON（キー順固定・数値表現固定）へ正規化してから
  行い、人間向け diff とは別に機械可読 diff を生成する。
  追加・削除・変更された `display_name`、`implementation.version`、
  `compile`、`run`、`dependencies` を language 単位で報告する。

## 8. 検証契約

公開前に最低限、次を検証する。

1. `13-judge-profile.schema.json` に対する JSON Schema validation。
2. `languages[].key` と `display_name` の一意性。`display_name` の
   重複は提出画面の選択肢として曖昧になるため原則拒否する。
3. `compile.required == true` なら `compile.object` が非 null、
   `compile.required == false` なら実用上 `script`/`object` は null または
   構文チェック用途として明示されていること。
4. `run.argv` が空でないこと。`run.env` の値は文字列のみ。
5. `install.sha256` と `sources[].sha256` が小文字 hex 64 桁であること。
6. `atcoder_language_id` が null の言語は、対応する `unknowns` エントリを
   持つこと。数値がある場合は `submit_page` ソースまたは同等の検証済み
   出所を `sources` に含めること。
7. `dependencies[].source` が `unknown` の場合、少なくとも 1 件の
   `unknowns` エントリで範囲を説明すること。
8. `environment.execution_contract.limits_source` が `per_problem` の
   場合、時間・メモリ制限の具体値をプロファイルへ埋め込まないこと。

## 9. サンプルの読み方

`examples/judge-profile.sample.json` は Rust 1 件だけを含む抜粋であり、
`coverage.complete=false` と `expected_language_count=117` で部分サンプルで
あることを明示している。`atcoder_language_id=null` は、公開一覧とルール
ページだけでは数値 ID を確定できないことを示すための例である。

# ワークスペースレイアウト

`contest join` / `session prepare` が生成するコンテストワークスペースの
設計を定める(#23、C-04)。生成物は通常のファイルとして Git・エディタが
そのまま扱える Cargo ワークスペースであり、cargo-compete の既存
ワークスペースは adopt(取り込み)できる。

## レイアウト

contest workspaceには2つのfilesystem layoutがある(#522)。
`workspace.json` の `layout` 欄が正本で、未記載の既存workspaceは
`per_problem` として扱う。

### single_package(Algorithm contestの既定)

```text
<workspace>/                  # ルート自体が1つのCargo package
├── Cargo.toml                # [package] + [workspace] + [[bin]] × 問題数
├── Cargo.lock
├── src/<unit>.rs             # 単位の解答source(src/bin/<unit>.rs も可)
├── testcases/<unit>/         # 単位のcase root
│   ├── samples/  system/  generated/  interactive/  *.in / *.out
└── .ac/
    ├── workspace.json        # layout="single_package" + 問題対応表
    └── units/<unit>/         # 単位record dir
        ├── unit.json         # binding記録
        ├── problem.toml      # 単位設定
        ├── spec.toml         # 手動spec
        └── analysis/         # 静的解析の成果物
```

- ワークスペース全体が1つのCargo packageで、各単位は `[[bin]]`
  ターゲット(`name = <unit>`)として登録される。`cargo build
  --bin <unit>` / `cargo test --bin <unit>` がそのまま使える。
- 依存は共有manifestの `[dependencies]` に集約され、単位ごとの
  manifestは持たない。

### per_problem(Heuristic contest・既存workspace)

```text
<workspace>/
├── Cargo.toml     # [workspace] members = 問題ディレクトリ
├── .gitignore     # /target
├── .ac/
│   └── workspace.json
└── <task>/        # 問題ごとのディレクトリ(例: a/, b/, ex/)
    ├── Cargo.toml # bin パッケージ
    ├── src/main.rs
    ├── problem.toml / spec.toml / analysis/ / testcases/
    └── .ac/unit.json
```

- ワークスペースルートが Cargo ワークスペースで、各問題ディレクトリが
  `[[bin]]` パッケージになる。`cargo build --workspace` / `cargo test` が
  そのまま使える。

共通規則:

- 問題ディレクトリ名・単位名はタスク screen name の末尾ラベルから導出する
  (`abc351_a` → `a`、`abc351_ex` → `ex`)。`_` を持たない名前はサニタイズ
  した screen name を使い、衝突時は `-2` 以降を付ける。
- 既定のルートは Algorithm コンテストが `<project>/<slug>/`、
  Heuristic(AHC)が `<project>/.ac/workspaces/<slug>`(#525)。
  `--workspace PATH` で変更できるが、canonical 化後のパスは必ず
  プロジェクトルート
  (`<root>/.ac/project.json` を持つディレクトリ)の内側でなければ
  ならない。`..`・symlink・絶対パスによる root 外への escape は
  daemon 側で拒否される。既存ディレクトリが cargo-compete 互換
  レイアウト(`compete.toml` または問題パッケージ群)を持つ場合は
  adopt され、ソースは一切上書きしない(per_problem layout のまま)。
- 既定パスの解決は再利用を優先する: 同一 slug・participation・kind の
  open session があればその workspace root をそのまま使い(旧配置・
  カスタム `--workspace` 由来を含む)、session がなくても
  `.ac/workspaces/<slug>` の既存ツリーがあればそれを再利用する。
  同一 contest の資産を既定パス変更で二重生成しない。可視既定
  `<project>/<slug>/` が ac 非認識の非空ディレクトリで占められて
  いる場合は書き込み前に拒否し、`--workspace` 指定か退避を促す。

## レイアウト移行(#522)

per_problem layout の Algorithm ワークスペースは
`ac project migrate-layout` で single_package layout へ明示的に
移行できる。Heuristic(AHC)ワークスペースは per_problem が正本の
ため対象外。実行は常に利用者の明示操作であり、自動では行われない。

```sh
ac project migrate-layout            # 計画 preview(書き込みなし)
ac project migrate-layout --apply    # 実行
ac project migrate-layout --apply --backup-dir /path/to/backup
```

移行の契約:

- ソースは `<unit>/src/main.*`(または `<unit>/main.*`)から
  `src/<unit>.<ext>` へ、`<unit>/src/` の残りは `src/<unit>/` の
  module tree として移動する。cargo-compete adopt 由来の
  `src/bin/<unit>.rs` はその綴りのまま単位のソースとして記録される。
- `<unit>/testcases/` は `testcases/<unit>/` へ provenance
  (`samples/`/`system/`/`generated/`/`interactive/` と手動ケース)を
  保ったままマージする。
- `<unit>/analysis/`・`problem.toml`・`spec.toml` は
  `.ac/units/<unit>/` へ移動し、`unit.json` は新しい record dir で
  再書き込みされる。`unit_id`・official 付加・template pin は保持
  される。
- ルート `Cargo.toml` は ac 生成または不在なら single-package
  manifest へ書き換える。依存宣言は各問題 manifest・プロジェクト
  template・旧ルート manifest をマージして保持し(#526)、
  `[profile.*]`/`[patch.*]`/`[replace]` も引き継ぐ。ユーザ管理の
  `[package]` manifest なら不足する `[[bin]]` と依存エントリだけを
  追記し、問題 dir を指す古い `[[bin]]` path は新しいソース位置へ
  書き換える。単一 package で保持できない宣言(ビルドスクリプト・
  lib target・問題ごとの features・追加 cargo ターゲット・
  非互換な依存 spec など)は conflict として `--apply` 前に拒否する。
- `.ac/workspace.json` の `layout` が `"single_package"` になる。
  `.ac/automation.json`・test history など workspace 直下の `.ac`
  記録は問題キー単位でそのまま残る。
- 宛先が異なる内容で既に存在する場合は conflict として一覧し、
  `--apply` は一切の書き込み前に拒否する。同一内容の宛先は
  スキップされる。
- 移動しきれなかった unit dir(manifest・`target/`・その他の残存
  ファイル)はまるごと backup dir の `units/<unit>/` へ移動する。
  backup dir には `journal.json`(移動一覧・unit_id・ソース
  SHA-256)と `Cargo.toml.before`/`workspace.json.before` が残る。
- 実行後に一度だけ source digest が変わり、各単位の自動準備
  (generation)が再計算される。パスが変わるための意図的な再計算で
  あり、履歴の喪失ではない。`unit_id` と binding は不変なので
  session・test history・提出 provenance は維持される。
- rollback は git が推奨。非 git 環境では backup dir の
  before-image と `units/` を手で戻す(journal に手順を記録)。

## プロジェクト所有境界(#480)

ac が管理する状態はすべて利用者プロジェクトルート配下の `.ac/` に
閉じる。プロジェクトルートは `<root>/.ac/project.json` を持つ
ディレクトリだけが正本であり、Git root・cwd・`$HOME` からの暗黙
推定はしない。root 内の任意 cwd からは祖先方向に marker を探し、
root 外からは `--project PATH` の明示指定だけを受け付ける。
プロジェクト未確定の操作は永続状態・デーモンを生成しない。

`.ac/` には `project.json`、`state.db`(+WAL)、`files/`、`jobs/`、
`workspaces/`、`cache/`、`tmp/`(一時作業領域)、`tokens/`、
`analyze-reports/`、`tui-theme`、`ac.sock`、`ac.lock` が入る。
ワークスペース自身の
`.ac/workspace.json` は生成先
ワークスペース配下の別 `.ac` であり、プロジェクトルートの `.ac`
とは階層が異なる(プロジェクトルート自身をワークスペースにする
場合だけ同じ `.ac` を共有し、`project.json` と `workspace.json`
は別ファイルとして共存する)。

既存のユーザー共通状態(`~/.local/state/ac` や `$XDG_*` 配下)は
自動削除・移動・共有しない。移行は `ac project init` で新しい
境界を明示的に作り、必要な workspace/session を再作成するか、
プロジェクト内へ置いた既存ディレクトリを `--workspace` で adopt
する非破壊契約とする。

## `.ac/workspace.json`

ac 側の正本メタデータ。`format_version` で互換性を管理し、コンテスト
slug・問題対応表・テンプレートピン(名前/版/SHA-256)を保持する。
cargo-compete の `compete.toml` はスキーマが外部管理のため生成しない。
代わりに `compete.toml` の存在を adopt 判定に使う。

## `.ac/template/` と依存定義(#119、#499)

templateと依存定義の正本は project root の `.ac/template/` である。
既定の workspace が `<project>/.ac/workspaces/<slug>` にある場合も、
親のproject markerからこの正本を解決する。単独テストでmarkerのない
workspaceを扱う場合は、そのworkspaceの `.ac/template/` を使う。

`template.toml` は `applies_to` に適用する作業単位種別を明示する。
許される値は `algorithm` と `heuristic` である。未宣言・空配列は
不正なmanifestとして扱う。生成/adopt対象の種別と一致しない場合は
組み込み `rust-std` templateを使う。各 `source` は `.ac/template/`
からの相対path、`target` は各問題dirからの相対pathである。パスに
絶対path、`..`、symlinkは使えず、`.ac/` と `.git/` をtargetにできない。
Rust workspace生成では `src/main.rs` を宣言する。

```toml
format_version = 1
name = "my-rust"
version = "1"
applies_to = ["algorithm"]

[[files]]
source = "src/main.rs"
target = "src/main.rs"

[[files]]
source = "README.md"
target = "README.md"
```

manifestを置かず `.ac/template/src/main.rs` だけを置いた場合は、両種別に
適用する同じpathへの単一file templateとして扱う。templateがない場合、
または `applies_to` が生成対象種別を含まない場合はbuiltinの `rust-std`
templateを使う。生成時は既存sourceがある単位へtemplateを
適用しない。adopt時は宣言対象の欠けたfileだけを補い、既存fileを
保持する。実際にfileを適用した単位の `unit.json` に、template名・版・
適用file集合のSHA-256・適用時刻を記録する。

single_package workspace(#522)では `src/main.rs` 宛の宣言は単位の
`src/<unit>.rs` へ remap して適用する。`dependencies.toml` の内容は
共有 `Cargo.toml` の `[dependencies]` に集約され、新規単位の追加時に
不足分だけが追記される(既存の依存宣言は書き換えない)。

`dependencies.toml` は Cargo `[dependencies]` tableの本体を記述する。
既存 `.ac/dependencies.toml` は新しいpathが未作成の場合だけ
`.ac/template/dependencies.toml` へコピーされ、旧fileも保持される。
新旧が両方ある場合は新pathを優先する。adopt時の
`compete.toml` `[template.new].dependencies` importも新pathがない場合
だけ行う。

ユーザが編集する依存定義ファイルは
`.ac/template/dependencies.toml` で、Cargo `[dependencies]` tableの
**本体**(ヘッダ行は省略可)を記述する。

```toml
proconio = { version = "=0.3.6", features = ["derive"] }
itertools = "=0.9.0"
rustc-hash = "=1.1.0"
```

- `contest join` / `session prepare` の生成処理が**新規に作成する**
  問題 `Cargo.toml` の `[dependencies]` にこの内容がそのまま挿入
  される。宣言がない場合は依存セクションを出力しない(既定は依存
  なしの最小構成)。
- 既存の `Cargo.toml` は一切書き換えない。ユーザが依存を足した
  問題ディレクトリはそのまま保持され、宣言の変更は以後に生成
  される問題にのみ効く。
- 内容が TOML として不正、または `[dependencies]` テーブル本体と
  して解釈できない場合は警告を出し、依存なしで生成を続ける。

## 生成規則

- 既存ファイルは上書きしない(ユーザ編集・adopt 済みソースを保護)。
  `.ac/workspace.json` と `.ac/template/dependencies.toml` は
  それぞれの契約に従って更新される。
- 生成した `src/main.rs`・`Cargo.toml` は `file_refs` に
  `kind="template"` で登録され、テンプレートドリフトを検出できる。
- `git init` は未初期化のディレクトリに対してのみ best-effort で行う
  (git 不在・既存リポジトリ内では何もしない。コミットは作らない)。
- ルート `Cargo.toml` が既に存在する場合は上書きせず、`warnings` に
  記録する。

## testcases レイアウト

case root は per_problem では `<task>/testcases/`、single_package
では `<workspace>/testcases/<unit>/`(#522)。case root 配下は
`algorithm test` のケース発見ルートで、直下の
ディレクトリ名がケース種別を決める(#25/#26/#99/#100):

- `generated/` — `algorithm cases` が書く決定論的生成ケース
  (`CaseKind::Generated`、期待出力なし)。
- `samples/` — `ac problem samples` が問題文から永続化する公式
  サンプル(`sample-N.in`/`.out`、`CaseKind::Sample`)。出典 URL・
  取得時刻・言語・本文ハッシュは `samples/.meta.json` に記録。
  永続化済みサンプルがあると live fetch のサンプルは併用しない。
- `system/` — `ac problem system-cases` が公開 Dropbox 共有リンク
  からダウンロードするシステムテストケース(`CaseKind::System`)。
  リモートの `in/`/`out/` 構成や `.in`/`.out`/`.ans` 拡張子、zip を
  `.in`/`.out` ペアへ正規化して置く。出典リンク・リモートパス・
  取得時刻・コンテンツハッシュ・管理ファイル一覧は
  `system/.meta.json` に記録され、再取得時に管理ファイルだけが
  置き換えられる。
- その他 — ユーザの手動ケース(`CaseKind::Manual`)。`*.in` /
  `in.txt` + 対応する `.out`/`out.txt` があれば比較ケースになる。

`generated/`・`samples/`・`system/` 以外の置き方(cargo-compete 形式の
`<name>.in`/`<name>.out` 直下配置)もそのまま手動ケースとして
発見される。`system/` は本コマンドの管理領域なので、ユーザファイルは
他のディレクトリに置くこと。

## analysis レイアウト

`analysis/` は `ac analyze`(#157)が管理する静的リソース解析の成果物。
per_problem では `<task>/analysis/`、single_package では
`.ac/units/<unit>/analysis/` に置く(#522)。
`ac-spec` / `ac-max` / `ac-iogen` のコアは永続化形式を持たず、
ここに置くのはアダプタ層が書き出すファイルだけである。

- `statement.html` — `spec build` が取得した問題文ページの生 HTML。
  `ac-spec/1` の AST は JSON 直列化できない(再帰する内部タグ付き
  enum がシリアライズ時に型ソルバを溢れさせる)ため、抽出元の
  HTML を source of truth として保存し、`spec.get` / `max solve` /
  `io generate` は読み出しのたびにこれを再抽出する。
- `spec.json` — spec の読み取り専用 JSON 射影。式は正規形
  (`Expr::key`)の文字列で表され、ツール・人間の参照用。
  このファイルは `ProblemSpec` に変換できない。
- `spec.meta.json` — 出典 URL・取得時刻・本文ハッシュ・抽出言語・
  タスク screen name の provenance(`samples/.meta.json` と同じ
  sidecar パターン)。再抽出に必要なため、`statement.html` と
  セットで管理する。
- `bounds/<name>.json` — `max solve` が書く `BoundResult` レポート
  (保証軸・導出・被覆・未解決項目を含む)。`--name` で複数保持
  でき、既定は `default`。
- `io/<style>.rs` — `io generate --write` が書く I/O スケルトン
  (`token`/`scanner`/`line`/`proconio`)。ソリューション本体
  (`src/main.rs`)には触れない。

## 移行互換(cargo-compete)

- adopt: `compete.toml` または「`Cargo.toml` + `src/` を持つ問題
  ディレクトリ群」を検出し、`.ac/workspace.json` を書いてセッションに
  束縛する。問題ディレクトリ名は公式タスク対応が取れるまで dir 名を
  そのまま使う。
- 依存注入: adopt 時に `compete.toml` の `[template.new]
  dependencies` だけを読み、`.ac/template/dependencies.toml` が存在しない
  場合に限りその文字列をそのまま取り込む。`compete.toml` 自体は
  変更せず、他のキー(`[template]` の src、`open` など)は解釈も
  実行もしない。取り込まれた依存は以後 ac が生成する新規問題に
  のみ適用され、adopt 済みの既存 `Cargo.toml` には触れない。
- 生成方向: ac が生成するツリーは cargo-compete の読める構造と
  は限らない。Heuristic workspace と adopt 済みツリーは「ルート
  Cargo ワークスペース + 問題別パッケージ」で cargo 系コマンドが
  双方向に動くが、Algorithm workspace(#522 以降)は単一 Cargo
  package + `[[bin]]` 構成であり、`cargo build --bin <unit>` は
  動くものの cargo-compete の問題dir規約(`src/main.rs` per
  problem)とは一致しない。`compete.toml` は生成しない。
  testcase YAML は取込形式として実装済み(`docs/cli.md` 参照)。
  作業単位のファイル配置(problem.toml / spec.toml / unit.json)は
  [local-first.md](requirements/local-first.md) §3 を正本とする。

## 時間管理

- 公式時間窓はルール取得時のコンテスト一覧(開始時刻 + 所要時間、JST
  固定)から `ContestPeriod` として記録され、`session.timing()` /
  `session.status` が `upcoming|running|ended` と残時間を返す。
- デーモンは各リクエスト処理前に、窓を過ぎた `Active`/`Paused`
  セッションを `Finished` へ遷移させる。

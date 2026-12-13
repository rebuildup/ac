# Issue #522 検証証跡 — Algorithm ワークスペースの single-package 化

2026-12-15 取得。対象は branch `522` の debug build
(`target/debug/ac`、`cargo build -p atcoder-cli` 成果物)。
fixture は `scripts/scenarios/fixtures` の abc351
(`AC_ATCODER_FIXTURE_DIR` 経由)。実 atcoder.jp への POST・
ネットワークアクセスは一切なし。

## 実行したシナリオ

- `scripts/scenarios/run.sh` — **PASS=74 FAIL=0**
  (accepted / unknown 2 系統。`ac contest join` → ワークスペース
  生成 → cases 生成・YAML 取込・`ac test` → submit preview/send/
  status/list → auth logout)
- `scripts/scenarios/problem-first.sh` — **PASS=11 FAIL=0**
  (`ac get abc351_a` の単一問題ワークスペース、bare/修飾 test、
  外部保存 → 自動 analysis 世代、fixture submit 1 確認)
- `scripts/scenarios/analysis-auto.sh` — **PASS=12 FAIL=0**
  (get 時の spec 永続化、source 保存による自動 analysis 世代、
  連続保存の世代整理、daemon 再起動後の resume)

ユニットテストは `cargo test -p atcoder-cli` で 398 件全件パス
(workspace 系を含む `mise run check` 相当)。

## ファイル対応

### コンテストワークスペース(abc351、問題 a/b)

`scripts/scenarios/run.sh` の `contest join` が生成した
`.tmp/e2e/accepted/ws`。

- `contest-workspace-tree.txt` — ワークスペース全ファイル一覧。
  `src/a.rs`・`src/b.rs`・`testcases/a/`・`testcases/b/`・
  `.ac/units/{a,b}/unit.json` の single-package 構成。
  問題ごとのディレクトリは存在しない
- `contest-workspace-json.txt` — `.ac/workspace.json`。
  `"layout": "single_package"` と `tasks` マッピング
  (`abc351_a → a` 等)を記録
- `contest-cargo-toml.txt` — ルート `Cargo.toml`。
  1 `[package]` + 空 `[workspace]` + 問題ごとの `[[bin]]`
  (`name = "a"`, `path = "src/a.rs"` 等)
- `unit-a.json` / `unit-b.json` — `.ac/units/<unit>/unit.json`。
  `source` が project 相対パスで `path`/`manifest`/`bin`/
  `case_root`/`config_dir`/`analysis_dir` を保持
  (WatchUnit identity と SourceBinding の分離)
- `test-report.json` — `ac test` のレポート。
  共有マニフェスト経由の workspace ビルドで全ケース実行
- `cases-import.json` — `--import-dir testcases` の YAML 一括取込
  結果。single-package では `testcases/<unit>/` 直下の YAML を
  走査し `testcases/a/yaml_case.{in,out}` に展開
- `submit-send.json` — submit 記録。`source_path` が
  `ws/src/a.rs`、`source_sha256` が preview と一致
  (POST したバイト列 = ファイル内容)

### 単一問題ワークスペース(`ac get abc351_a`)

`scripts/scenarios/problem-first.sh` の
`.tmp/e2e-problem-first/cwd/abc351_a`。

- `single-problem-tree.txt` — 全ファイル一覧。
  `src/a.rs`、`testcases/a/{samples,generated}/`、
  `.ac/units/a/{unit.json,analysis/spec.json}` の配置。
  `ac get` が statement/spec/cases/analysis を自動準備し、
  spec は `.ac/units/a/analysis/spec.json` に永続化
- `single-problem-workspace-json.txt` — `layout:
  single_package`、`tasks` は `abc351_a → a` のみ
  (無関係な問題 b は materialize されない)
- `single-problem-unit-a.json` — unit record。
  source は `abc351_a/src/a.rs` 等を指す
- `single-problem-spec.json` — fixture statement から生成された
  実 spec(制約・入出力骨格を含む)

### 自動 analysis(scripts/scenarios/analysis-auto.sh)

- `analysis-auto-automation.json` — `.ac/automation.json`。
  `abc351_a` ワークスペースの watcher が source 保存ごとに
  新しい analysis 世代をキューイングし、未変更バイトでは
  世代を重複させないことを確認(Charon 未導入環境のため
  analysis 本体は `failed` 終端だがライフサイクルは完走)

## 補足

- per-problem レイアウト(既存ワークスペース・Heuristic・
cargo-compete 採用木)は `workspace.json` の `layout` 省略時
  `PerProblem` にフォールバックし、本変更では非破壊。
  ユニットテストで旧レイアウトの読み書き経路を維持している
- 曖昧 submit は `resolve_for_submit` が単一セッション
  フォールバックを拒否する既存ゲートを踏襲。
  single-package では `a`・`src/a.rs`・`a.rs`(src cwd)の
  いずれの指定も同一 unit に解決される

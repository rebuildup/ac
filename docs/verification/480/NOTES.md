# #480 project A/B isolation + external-write audit

- SHA: `bff7014` (release-0-5-0 head, #525/#526 merged)
- Binary: `target/debug/ac` built from the same tree
- Harness: `scripts/scenarios/project-isolation.sh`(再実行で同じ検査が回る)
- 生ログ: `run.log`、代表 JSON: 同 dir、`.ac` 一覧: `ac-dirs.txt`

## 結果: PASS=30 FAIL=0

- project A/B を同一 unit 名(`p1`、ローカル扱い)で init。unit_id は
  project 相対パス + official/`local` からの決定的 hash のため
  project 間で一致し得るが、状態は project ごとの `.ac/state.db`・
  `.ac/ac.sock`・daemon pid に閉じる(下記で実測)。
- root 解決: 深い cwd から各 project に正しく解決、外部 cwd からは
  `--project` 明示指定のみが有効。
- daemon: `session list` で各 project に別 daemon が spawn
  (pid 80708 / 80711)、`daemon status` の `state.project_root` が
  それぞれ proj-a / proj-b を指す。A を `daemon stop` しても B は
  running・同一 pid を維持。B の `daemon restart` は新 pid
  (80711 → 80802)で A は停止のまま。
- 外部書き込み監査: `HOME` / `XDG_STATE_HOME` / `XDG_RUNTIME_DIR` /
  `XDG_CONFIG_HOME` を空 dir に差し替えて全操作を実行し、4 箇所
  すべてファイル 0 件のまま。ac 所有データは project 内 `.ac/` のみ。
- unit binding / state.db は各 project の `.ac/` 配下に存在。

## 未カバー(別ゲート)

- 同一 official ProblemRef を持つ contest workspace 同士の分離は
  fixture contest join 経路の検証が別途必要(ここではローカル unit
  の同名 binding で state/daemon 境界を実測)。
- Windows native は Phase 2 未対応(platforms.md)のため本検証の対象外。

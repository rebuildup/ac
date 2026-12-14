# Algorithm 競技フロー(参加 → 解答 → 提出)

AtCoder の Algorithm コンテストを `ac` だけで戦うための基本手順。
各コマンドの詳細は `docs/cli.md`、ワークスペース構造は
`docs/workspace-layout.md` を参照。

## 全体の流れ

```text
ac contest list / show        # 開催中・参加可能なコンテストを確認
ac contest join <slug>        # 公式登録 + セッション + ワークスペース生成
ac session status             # 公式時間窓と残時間を確認(ID はヒント解決可)
ac problem list               # 問題一覧(セッション解決済みなら --session 不要)
ac problem get <id>           # 問題文・サンプル・制限を表示
ac problem copy <id>          # 文面/サンプル/URL をクリップボードへ
ac problem edit              # エディタで <problem>/src/main.rs を開く
ac algorithm cases           # テストケース生成(Level-1)または YAML 取込
ac algorithm test            # サンプル+手動+生成ケースを一括実行
ac algorithm run             # 標準入力からの単発実行
# 問題ディレクトリ内ならソース引数なしで送信できる
ac submit preview            # 送信内容(問題・言語・SHA-256)を確定・確認
ac submit send --watch       # 送信 + 終端状態まで結果を追跡
ac submit status --watch     # ID 省略時は最新提出を終端まで追跡
ac submit list               # 提出履歴と前回との差分
```

`contest join` はワークスペースを Algorithm なら `<project>/<slug>/`、
Heuristic なら `<project>/.ac/workspaces/<slug>` に生成する
（#480 のプロジェクト所有境界、#525 の可視既定。詳細は
local-first.md §3）。`--workspace PATH` で場所を変えられ、cargo-compete の
既存ツリー(`compete.toml` または問題パッケージ群)を指せば
adopt(取り込み)され、既存ソースは上書きされない。

## テストケースの扱い

- `testcases/` 直下の `.in`/`.out` ペアは手動ケース(出力照合あり)。
- `algorithm cases` が生成する `testcases/generated/*.in` は
  期待出力を持たないため、終了コード・タイムアウト・メモリの
  実行チェックのみが判定される(AC-05 / ADR-0005)。
- cargo-compete 形式の testcase YAML は
  `ac algorithm cases --import file.yml` で `<name>.in`/`.out` に
  展開できる。ワークスペース全問題分は
  `ac algorithm cases --import-dir testcases --all` で一括取込
  できる(#101。ワークスペース直下の `testcases/<問題>.yml` と
  各問題の `testcases/*.yml` の両方を走査する)。
- 生成は整数スカラー + 1 次元整数配列の Level-1 制約部分集合に
  限定され、対応外の形式は `unsupported` として報告される。

## 提出の安全性

- `submit preview`/`send` は送信バイト列を SHA-256 で固定し、
  送信時にファイルが変わっていれば拒否する。
- `submit send` は intent を先に永続化し、POST は 1 回だけ。
  応答が不明(`unknown`)でも自動再送しない。
- `submit status` を繰り返すと、公式履歴(`submissions/me`)との
  照合(問題・言語・バイト数・時刻 + 詳細ページのソースハッシュ)
  または status/json 追跡で結果が確定する。
- コンテスト時間切れ後は `session status` / デーモンが
  `Finished` へ遷移させ、提出フォームの受付可否は公式側に従う。

## cargo-compete からの移行

cargo-compete・ac-test・手動フロー全般の移行手順は
`docs/migration.md` を参照。この節は Algorithm フローに関係する
要点のみを記す。

- 既存の cargo-compete ワークスペースは `contest join
  --workspace <そのディレクトリ>` で adopt できる。ソース・
  `compete.toml` はそのまま残り、`.ac/workspace.json` が追加される。
- ac が生成するツリーも「ルート Cargo ワークスペース + 問題別
  パッケージ」構造なので、`cargo build`/`cargo test` は双方向で
  そのまま使える。
- testcase は `.in`/`.out` ファイルとして `testcases/` に置くか、
  cargo-compete 形式 YAML を `algorithm cases --import` で取り込む。
- 提出は `submit preview/send` に置き換わる。`cargo compete
  submit` が担っていたテスト内蔵実行は `algorithm test` を
  先に回す運用で代替する。

## 既知の制限

- ケース生成・YAML 取込の対応範囲は Level-1 制約部分集合。
  実数・文字列・多次元配列などはスキップされる。
- `submit status` は既定で 1 呼び出し 1 ステップ。`--watch` で
  終端状態までポーリングでき、`submit list` で pending を確認する
  運用も併用できる。
- 問題文の数式・画像はテキストに縮退する。正確なレイアウトは
  `problem get` 末尾の URL または `problem copy --kind link` で
  ブラウザへ委譲する。
- 実機(atcoder.jp)での動作確認は継続中で、最新の検証状況は
  `docs/verification/p2-a-slice.md` を参照。

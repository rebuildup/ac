# CLI(`ac`)リファレンス

`ac` は AtCoder 専用統合競技環境の CLI クライアントである。
コマンドはドメイン別に階層化され、デーモン機能を要する操作は
ローカル IPC(`docs/ipc-protocol.md`)経由でオンデマンド・デーモンへ
送られる。デーモンが不在なら `connect_or_spawn` が `ac daemon` を
自動起動する。

## コマンド体系

```text
ac [--json] [--session <ID>] [--file <PATH>] <command>

session      競技セッション(作成・一覧・取得・削除・遷移・準備・状態・対象解決)
contest      AtCoder コンテスト(一覧・詳細・参加フロー) # #23 で実装
problem      問題(一覧・表示/取得・コピー・エディタ起動) # #24 で実装
algorithm    Algorithm エンジン(テスト・ケース)        # #25/#26 で実装
heuristic    Heuristic エンジン(評価・実験・比較・選択・提出) # #30/#31/#32 で実装
submit       提出(プレビュー・送信・状態・一覧)        # #27 で実装
results      成績(一覧・取得)                          # #34 で実装
doctor       環境診断(外部ツール・デーモン・データ領域)
daemon       デーモン制御。引数なしはフォアグラウンド実行
daemon status  デーモン到達性をスポーンせず確認
completions  シェル補完を生成(bash/zsh/fish)
```

グローバルフラグ:

- `--json`: stdout に装飾なしの JSON を 1 文書だけ出力する。
  人間向け表示は行われず、診断・エラーは常に stderr に出る。
- `--session <ID>`: 対象解決の明示セッション指定。最優先で効く。
- `--file <PATH>`: 編集中ファイルのヒント(対象解決用)。

## 対象解決

頻用操作は `--session`・`--file`・カレントディレクトリのヒントから
対象セッションを解決する(`ac-session` の `resolve` 意味論)。
複数候補がある場合は推測せず、候補セッション ID を列挙したエラーで
明示的な選択を要求する(終了コード 2)。

`submit` 系はより厳しい `resolve_for_submit` を使い、単一セッション
への暗黙フォールバックを行わず、具体的なソースファイルを必須とする
(不変条件 §4-3)。

## 出力と終了コード

- 成功時: 結果を stdout に出力(既定は人間向け整形、`--json` で JSON)。
- エラー: `error: <message>` を stderr に出力し、stdout には何も
  出さない。`--json` でも同じ(機械可読ストリームを汚さない)。

| コード | 意味 |
| --- | --- |
| 0 | 成功 |
| 1 | 内部エラー・未実装バックエンド・その他の失敗 |
| 2 | 使い方エラー(引数不正・対象曖昧・未知セッション等) |
| 3 | デーモンへ到達できない(スポーン失敗・接続断) |

clap の引数パースエラーも終了コード 2 で終わる。

## IPC メソッド

`crates/ac/src/proto.rs` がメソッド名とパラメータ型の正本。
実装済み:

| メソッド | 内容 |
| --- | --- |
| `ping` | 生存・バージョン確認 |
| `session.create` | セッション作成(kind/workspace/contest/participation/account) |
| `session.list` / `session.get` / `session.delete` | セッション参照・削除 |
| `session.transition` | ライフサイクル遷移(register/prepare/start/pause/resume/finish/abandon) |
| `session.resolve` | `TargetRequest` → `ResolvedTarget` |
| `session.resolve_submit` | `SubmitRequest` → `SubmitTarget`(厳格解決) |
| `session.prepare` | タスク一覧取得 + ワークスペース生成/再生成 → `Prepared`(#23) |
| `session.status` | セッション + 公式時間窓の timing/残時間(#23) |
| `contest.list` | 公式コンテスト一覧ページの取得・解析(#23) |
| `contest.show` | コンテスト詳細 + 登録可否 + ルール情報(#23) |
| `contest.join` | 公式登録 → セッション作成 → ルール取得 → ワークスペース生成(#23) |
| `problem.list` | タスク一覧 + ワークスペース dir 対応 + 問題 URL(#24) |
| `problem.get` | 問題文(全言語セクション・サンプル)+ 配点/制限 + 出典 provenance(#24) |
| `problem.copy` | コピー用プレーンテキスト生成(statement/samples/link)。クリップボード書き込みは CLI 側(#24) |
| `algorithm.test` / `algorithm.run` | ローカルテスト実行・単発実行(#25) |
| `algorithm.cases` | 問題文の入力形式・制約から決定論的テストケースを生成。cargo-compete 形式 YAML の取込も可(#26) |
| `submit.preview` | 送信対象の確定(問題・言語・バイト固定)+ 確認表示用ペイロード(#27) |
| `submit.send` | intent 永続化 → 提出フォーム POST → 受理/拒否/不明の分類(#27) |
| `submit.status` | 追跡(status/json)または照合(reconcile)を 1 ステップ進める(#27) |
| `submit.list` | セッションの提出履歴 + 前回提出との差分(#27) |
| `heuristic.eval` | 実験の評価プランを実行/再開。`--holdout` で未使用 eval シードのみ(#30/#32) |
| `heuristic.experiments` | 実験レコード一覧(セッション絞り込み可)(#31/#32) |
| `heuristic.compare` | 同一シードでの候補 vs ベースライン比較 + 条件差レポート(#32) |
| `heuristic.promote` | マニフェスト候補を選択としてピン留め。再 promote で切替(#32) |
| `heuristic.selection` | 現在の promote 選択を参照(#32) |
| `heuristic.submit` | promote 済み候補のピン留めソースを検証して提出パイプラインへ(#32) |
| `heuristic.submissions` | 実験に紐付く提出レコード一覧(公式結果の対応付け)(#32) |

`problem` 系コマンド:

- `ac problem list` — 解決したセッションの問題一覧(id・名前・dir・制限・URL)。
- `ac problem get <id>`(`show` エイリアスあり)— 問題文を表示する。
  `<id>` は screen name(`abc351_a`)またはワークスペース dir 名(`a`)。
  `--lang en` で言語切替(既定は `ja` 優先)。数式・画像はテキストに
  縮退するため、表示末尾の URL からブラウザへ委譲する(UC-05)。
- `ac problem copy <id> [--kind statement|samples|link] [--lang]` —
  クリップボードへコピー。ツールは `pbcopy`(macOS)/`wl-copy`/`xclip`/
  `xsel` の順で探索し、`$AC_CLIPBOARD` でコマンドを上書きできる。
- `ac problem edit [id]` — 問題の `src/main.rs` を
  `$AC_EDITOR`/`$VISUAL`/`$EDITOR`(既定 `vi`)で開く。エディタ内の
  統合ターミナルから `--file`/cwd ヒントで `algorithm test`・
  `submit`・`problem` を起動できる(UC-05)。

キャッシュ済み問題は共有キャッシュ(`cache_entries` + ファイル
ペイロード)から配信され、TTL 内はネットワークアクセスなしで返る
(#24 のテストで transport 非呼出を検証)。応答には出典 URL・
取得時刻(unix ms)・本文 SHA-256・キャッシュ状態を含む。
「訂正版」情報は公式ページが版番号を公開しないため取得できず、
`fetched_at` と `content_hash` で世代を識別する。

## heuristic

ヒューリスティック競技の評価・実験・選択・提出を扱う。対象は実験 ID
で指定し、`--session`/`--file`/cwd の解決は `heuristic submit` の
セッション特定と `heuristic experiments` の絞り込みにだけ使う。

- `ac heuristic eval <experiment> [--holdout] [--candidate ID]...` —
  実験の評価プランを公式ツールで実行する(既存 trial はスキップして
  再開)。`--holdout` は実験が選択に使わなかった `SeedKind::Eval` の
  シード集合だけを `{experiment}-holdout` 実験として評価する。
  同期実行で、全 trial が終端に達してから返る。
- `ac heuristic experiments` — 実験レコードの一覧。解決できた
  セッションがあればそのセッションの実験に絞る。
- `ac heuristic compare <experiment> [--baseline CANDIDATE]
  [--baseline-experiment EXP]` — 候補をベースラインと同一シードで
  比較する。ベースライン既定は promote 済み候補、なければマニフェスト
  先頭。ツールセット/シード/制限/環境が異なる場合は条件差を全件
  明示する(暗黙に比較しない)。統計は合計/平均/中央値/Q1/Q3/分散、
  改善・悪化・同点のペア数、外れ値フラグ(Tukey fence)を含む。
- `ac heuristic promote <experiment> <candidate>` — 候補を選択として
  永続化する。過去候補への切替は同じ操作の繰り返し。
- `ac heuristic selection <experiment>` — 現在の選択を表示。
- `ac heuristic submit <experiment> [--candidate ID] [--language LANG]
  [--problem TASK] [--division with-ai|human-only]` — promote 済み
  (または指定)候補のピン留めソースを提出する。送信前にマニフェストの
  SHA-256/バイト長と実ファイルを再照合し、ずれていれば `SourceDrift`
  で拒否する(提出バイト == 評価バイトの保証)。レコードには
  `experiment_id`/`candidate` が記録され、`heuristic submissions` で
  公式結果と対応付けられる。部門は `--division`、省略時はセッション
  ルールの部門を使う。
- `ac heuristic submissions <experiment>` — 実験に紐付く提出
  レコード一覧(状態・判定・公式 submission id)。

## algorithm

`ac algorithm test` / `ac algorithm run` は `<problem>/testcases/` 配下の
ケースを発見してローカル実行する(#25)。`testcases/generated/` 直下の
ファイルは `algorithm cases` が生成したものとして識別され、期待出力を
持たないため実行チェック(終了コード・タイムアウト・メモリ)のみが
判定される(ADR-0005 不変条件 2)。

`ac algorithm cases`(#26)は問題文の「入力形式」「制約」セクションを
解析し、整数スカラー + 1 次元整数配列に限定した Level-1 制約部分集合で
決定論的なテストケースを生成する。

- `--problem <id>`: 対象問題(screen name または dir 名)。
- `--lang <lang>`: 形式・制約の抽出に使う言語(既定は `ja` 優先)。
- `--seed <n>`: `random-max` ケースのシード基点(既定 `0xac7e57`)。
  同一シード・同一問題文からは常に同一バイト列が得られる。
- `--list-only`: `testcases/` へ書き込まずケース一覧だけを返す。
- `--import <path>`: 生成の代わりに cargo-compete 形式の testcase
  YAML(`cases:` リスト、各要素に `name`/`in`/`out`)を読み、
  `<name>.in`/`.out` として `testcases/` へ展開する。

生成物は `<problem>/testcases/generated/<mode>.in` に書き込まれ、
`min`/`near-min`/`near-max`/`max`/`random-max` の 5 モードが対象。
解析できない形式(実数・文字列・多次元配列・厳密不等号など)は
保守的にスキップされ、`unsupported` 理由が応答に含まれる。
生成ケースには期待出力がないため、`algorithm test` では
サンプル・手動ケースと併せて実行チェックとして評価される。

## submit

`submit preview` / `submit send` は `submit.preview` /
`submit.send` を呼び、問題・言語・バイト長・SHA-256 を確定してから
送信する。`--problem` を省略すると `.ac/workspace.json` からソース
パスのタスクを逆引きし、`--language`(既定 `rust`)は提出フォームの
言語候補に対して解決される。`submit preview --copy` は送信される
バイト列をそのままクリップボードへコピーする。

`submit send` は intent を先に永続化し、POST は 1 回だけ試行する。
結果が不明(`unknown`)の場合は自動再送せず、`submit status` が
`submissions/me` 照合または status/json 追跡で確定させる。
`submit list` は各エントリに前回提出との差分(SHA-256 の一致/相違)
を付けて返す。

スタブ(`unimplemented` を返し、担当 Issue をメッセージに含む):
`results.*`(#34)。

## 既知の制限

- セッションは SQLite(`sessions` テーブル、スキーマ v3)に永続化され、
  デーモン再起動後も復元される(#23)。`detail` カラムのバージョン付き
  JSON が集約の正本で、スカラー列は問い合わせ用の投影である。
- `contest join` が生成するワークスペースのレイアウトは
  `docs/workspace-layout.md` を参照。cargo-compete 互換の Cargo
  ワークスペース構成を採用する。
- 対象解決のパス比較は字句的であり、シンボリックリンクを含むパスは
  クライアント側で canonicalize してから送る(実装済み)。
- Windows は Phase 1 対象外(ADR-0006)。IPC・デーモン系コマンドは
  POSIX のみ動作する。

## シェル補完

```sh
ac completions bash > ~/.local/share/bash-completion/completions/ac
ac completions zsh  > "${fpath[1]}/_ac"
ac completions fish > ~/.config/fish/completions/ac.fish
```

clap 定義から `clap_complete` で生成するため、コマンド追加に追随する。

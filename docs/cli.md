# CLI(`ac`)リファレンス

`ac` は AtCoder 専用統合競技環境の CLI クライアントである。
コマンドはドメイン別に階層化され、デーモン機能を要する操作は
ローカル IPC(`docs/ipc-protocol.md`)経由でオンデマンド・デーモンへ
送られる。デーモンが不在なら `connect_or_spawn` が `ac daemon` を
自動起動する。

## コマンド体系

```text
ac [--json] [--session <ID>] [--file <PATH>] [--project <PATH>] <command>

login        AtCoder 公式ブラウザログイン(#466)
get/join/test/run/show/edit/status/cases/submit/analyze
             任意 cwd からの problem-first 操作(#466)。
             `show` は human 既定で公式問題ページをブラウザで開き、
             本文は `--text`、機械可読データは `--json` で返す(ADR-0017)
project      プロジェクト境界と作業単位(init/status/unit-init/unit-resolve)
session      競技セッション(作成・一覧・取得・削除・遷移・準備・状態・対象解決)
contest      AtCoder コンテスト(一覧・詳細・参加フロー)(#23 で実装)
problem      問題(一覧・表示/取得・コピー・エディタ起動)(#24 で実装)
algorithm    Algorithm エンジン(テスト・ケース)(#25/#26 で実装)
analyze      静的リソース解析(spec/max/io/source)(#157/#201 で実装)
heuristic    Heuristic エンジン(ツールセット・シード・実験・評価・比較・選択・提出)(#30〜#33 で実装)
auth        AtCoder セッション(browser login/status/logout)(#73 で実装)
submit       提出(プレビュー・送信・状態・一覧)(#27 で実装)
results      成績(一覧・取得)(#34 で実装)
tui          対話型コンテストクライアント(キーボード操作、#102)
doctor       環境診断(外部ツール・デーモン・データ領域)
daemon       デーモン制御。引数なしはフォアグラウンド実行
daemon status  デーモン到達性と活動状況をスポーンせず確認
daemon stop    稼働中デーモンを停止(SIGTERM、応答なければ SIGKILL)
daemon restart デーモンを停止し、このバイナリから再スポーン
completions  シェル補完を生成(bash/zsh/fish)
```

グローバルフラグ:

- `--json`: stdout に装飾なしの JSON を 1 文書だけ出力する。
  人間向け表示は行われず、診断・エラーは常に stderr に出る。
- `--session <ID>`: 対象解決の明示セッション指定。最優先で効く。
- `--file <PATH>`: 編集中ファイルのヒント(対象解決用)。
- `--project <PATH>`: ac プロジェクトルート(`<root>/.ac/project.json`
  を持つディレクトリ)の明示指定。省略時はカレントディレクトリの祖先を
  marker 方向にだけ探索する。プロジェクト未確定のコマンドは永続状態・
  デーモンを生成せず使用法エラーになる(#480)。

## プロジェクト所有境界

ac が所有する状態・デーモン資源はすべて利用者プロジェクトルート配下の
`.ac/` に置く。初回はプロジェクトルートで一度だけ初期化する:

```sh
cd ~/my-problems
ac project init          # .ac/project.json を作成(冪等)
ac project status        # root/.ac と endpoint(ac.sock)を表示
ac project unit-init ./practice/x --name "練習用の問題"
ac project unit-resolve ./practice/x
ac project migrate-layout            # per_problem → single_package の計画をpreview
ac project migrate-layout --apply    # 実行(--backup-dir DIR で退避先を変更可)
```

以降はその root 内の任意の cwd から `ac ...` を実行できる。
root 外から操作する場合だけ `--project <PATH>` を付ける。
`unit-init` は公式取得なしで `.ac/unit.json` を作り、既存の
`workspace.json` がその問題ディレクトリを対応付けていれば公式問題を
付加する。`unit-resolve` はbindingまたは旧workspace対応表から作業単位を
解決し、`--json` ではbindingとrootを返す。
`migrate-layout` は per_problem layout のコンテストワークスペースを
single_package layout(#522)へ非破壊で移行する。既定は計画の
preview のみで、`--apply` で実行する。移行はファイルの移動(複製・
削除ではない)で行い、競合する宛先がある場合は書き込み前に拒否する。
退避先は `--backup-dir`(既定 `<workspace>/.ac/migration/<timestamp>`)
に残り、`journal.json` と `Cargo.toml.before` / `workspace.json.before`
で手動 rollback が可能。詳しくは `docs/migration.md` と
`docs/workspace-layout.md` を参照。
`contest join --workspace` / `session create` の workspace は
canonical 化後にプロジェクトルート内でなければならず、root 外への
escape は拒否される。既存の cargo-compete ワークスペースを使う場合は、
そのディレクトリをプロジェクトルートにするか、プロジェクト内へ置いて
`--workspace` で adopt する。

旧ユーザー共通領域(`~/.local/state/ac`、`$XDG_*`)の状態は自動では
移行・削除・共有されない。新しいプロジェクト境界では空の `.ac` から
始まり、必要な workspace/session は再作成する。

## 対象解決

作業単位（binding）を主とし、公式sessionは任意の付加関係として扱う対象解決の規範は [local-first.md](requirements/local-first.md) §2.3 を正本とする。本節の既存の厳格な解決意味論（推測しない、submitは具体source必須）はその内側で維持される。

頻用操作は `--session`・`--file`・カレントディレクトリのヒントから
対象セッションを解決する(`ac-session` の `resolve` 意味論)。
複数候補がある場合は推測せず、候補セッション ID を列挙したエラーで
明示的な選択を要求する(終了コード 2)。

`submit` 系はより厳しい `resolve_for_submit` を使い、単一セッション
への暗黙フォールバックを行わず、具体的なソースファイルを必須とする
(不変条件 §4-3)。ソースファイルの既定は「明示引数 → `--file` ヒント
→ カレントディレクトリの `<cwd>/src/main.rs` → `<cwd>/main.rs`」の
順で、問題ディレクトリ内のターミナルからは引数なしで解決できる。
Algorithm contest workspace(#522 の single-package layout)では
問題ごとのディレクトリがないため、対象は `a` のような単位名・
公式タスク名に加えて `src/a.rs` / `src/bin/a.rs` / `a.rs`
(`src/` 配下の cwd)の source path でも指定できる。共有 workspace
root だけでは単位を一意に決められないため、曖昧な指定は推測せず
エラーになる。

`session status` / `session prepare` のセッション ID は省略でき、
省略時は他コマンドと同じヒント解決(単一セッションへの
フォールバックを含む)で対象を決める。`contest show` / `contest join`
のスラッグ引数には atcoder.jp のコンテスト URL もそのまま渡せる
(`/contests/<slug>` を抽出する)。`contest join` の `--kind` を省略
した場合、スラッグが `ahc` で始まれば heuristic、そうでなければ
algorithm としてセッションを作る(デーモン側の既定で、`--kind` で
明示上書きできる)。

`contest join` は冪等である。同一コンテスト・参加形態・kind・
ワークスペースに対応する open セッションが既にあれば新規作成せず、
準備済み(`prepared` 以降)ならそのセッションをそのまま返し
(`reused: true`)、登録途中で中断したセッション(`created` /
`registered`)ならルール取得以降を再開する。join 途中で失敗した
場合、作成途中のセッションレコードはロールバックされるため、
再試行で重複セッションは残らない(#98)。`--id` を明示した場合は
この再利用を行わず、指定 ID での作成を試みる。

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
| `ping` | 生存・バージョン・実行中 job/eval 数の確認 |
| `session.create` | セッション作成(kind/workspace/contest/participation/account) |
| `session.list` / `session.get` / `session.delete` | セッション参照・削除 |
| `session.transition` | ライフサイクル遷移(register/prepare/start/pause/resume/finish/abandon) |
| `session.resolve` | `TargetRequest` → `ResolvedTarget` |
| `session.resolve_submit` | `SubmitRequest` → `SubmitTarget`(厳格解決) |
| `session.prepare` | タスク一覧取得 + ワークスペース生成/再生成 → `Prepared`(#23) |
| `session.status` | セッション + 公式時間窓の timing/残時間(#23) |
| `contest.list` | 公式コンテスト一覧ページの取得・解析(#23) |
| `contest.show` | コンテスト詳細 + 登録可否 + ルール情報(#23) |
| `contest.join` | 公式登録 → セッション作成 → ルール取得 → ワークスペース生成。再 join は既存セッションを再利用(#23/#98) |
| `problem.list` | タスク一覧 + ワークスペース dir 対応 + 問題 URL(#24) |
| `problem.get` | 問題文(全言語セクション・サンプル)+ 配点/制限 + 出典 provenance(#24) |
| `problem.copy` | コピー用プレーンテキスト生成(statement/samples/link)。クリップボード書き込みは CLI 側(#24) |
| `problem.samples` | 公式サンプルを `testcases/samples/` へ永続化。`--all` 一括・`--refresh` でキャッシュ迂回(#99) |
| `algorithm.test` / `algorithm.run` | ローカルテスト実行・単発実行(#25) |
| `algorithm.cases` | 問題文の入力形式・制約から決定論的テストケースを生成。cargo-compete 形式 YAML の取込も可(#26) |
| `spec.build` / `spec.get` | 問題文 → `ac-spec/1` Problem Spec の抽出・永続化と参照(#157) |
| `max.solve` | 永続化 spec + 手書きコスト式 → `BoundResult` の最大化(#157) |
| `io.generate` / `io.judge` | spec/schema → I/O スケルトン生成と編集境界ジャッジ(#157) |
| `submit.preview` | 送信対象の確定(問題・言語・バイト固定)+ 確認表示用ペイロード(#27)。対象はセッション解決または work-unit binding(#535) |
| `submit.evaluate` | 提出方針の読み取り専用評価(条件・阻害理由・ゲート判定)。送信も状態変更もしない(#501) |
| `submit.send` | intent 永続化 → 提出フォーム POST → 受理/拒否/不明の分類(#27)。条件未達時は `confirm_override` 必須(#501) |
| `submit.status` | 追跡(status/json)または照合(reconcile)を 1 ステップ進める(#27) |
| `submit.list` | セッションまたは work-unit の提出履歴 + 前回提出との差分(#27/#535) |
| `heuristic.eval` | 実験の評価プランを非同期で実行/再開。`--holdout` で未使用 eval シードのみ(#30/#32/#77) |
| `heuristic.eval.status` | 評価の進捗(trial 状態集計・実行中 trial・経過時間)を照会(#77) |
| `heuristic.eval.cancel` | 評価を中断。実行中 job を止め、部分結果を保持(#77) |
| `heuristic.experiments` | 実験レコード一覧(セッション絞り込み可)(#31/#32) |
| `heuristic.compare` | 同一シードでの候補 vs ベースライン比較 + 条件差レポート(#32) |
| `heuristic.promote` | マニフェスト候補を選択としてピン留め。再 promote で切替(#32) |
| `heuristic.selection` | 現在の promote 選択を参照(#32) |
| `heuristic.submit` | promote 済み候補のピン留めソースを検証して提出パイプラインへ(#32) |
| `heuristic.submissions` | 実験に紐付く提出レコード一覧(公式結果の対応付け)(#32) |
| `heuristic.toolsets.prepare` | 公式ツールアーカイブの取得・検証・ビルド・プローブ・永続化(#33) |
| `heuristic.toolsets.list` | 永続化済みツールセットレコード一覧(#33) |
| `heuristic.seeds.define` / `heuristic.seeds.list` | シード集合の定義(内容由来 ID)と一覧(#33) |
| `heuristic.experiments.define` | ツールセット・シード・候補をピン留めした実験定義(#31/#33) |
| `heuristic.manifest` / `heuristic.verify` | 再現マニフェストの参照とピン再検証(#33) |
| `auth.import` | `REVEL_SESSION` cookie の検証付き取り込み(#73) |
| `auth.status` | 認証状態・保存有無・`/settings` ライブ確認・アカウント(#73) |
| `auth.logout` | セッション jar と保存 credential の破棄(#73) |

`problem` 系コマンド:

- `ac problem list` — 解決したセッションの問題一覧(id・名前・dir・制限・URL)。
- `ac problem get <id>`(`show` エイリアスあり)— 問題文を表示する。
  `<id>` は screen name(`abc351_a`)またはワークスペース dir 名(`a`)。
  `--lang en` で言語切替(既定は `ja` 優先)。数式・画像はテキストに
  縮退するため、表示末尾の URL からブラウザへ委譲する(UC-05)。
- `ac problem copy <id> [--kind statement|samples|link] [--lang]` —
  クリップボードへコピー。ツールは `pbcopy`(macOS)/`wl-copy`/`xclip`/
  `xsel` の順で探索し、`$AC_CLIPBOARD` でコマンドを上書きできる。
- `ac problem samples <id> [--all] [--refresh] [--lang]` — 問題文の
  公式サンプルを `<problem>/testcases/samples/sample-N.in` / `.out`
  へ書き出す(#99)。cargo-compete の `retrieve testcases` 相当で、
  永続化後は `algorithm test` がオフラインで期待出力付きケースと
  して実行する。`--all` はセッション全問題を一括取得し、問題ごとの
  失敗はレポートに集約される。`--refresh` は statement キャッシュ
  TTL を迂回して再取得する。出典 URL・取得時刻・言語・本文
  SHA-256 は `testcases/samples/.meta.json` に記録される。
  既存の `sample-N.*` は再取得のたびに置き換えられる(公式データは
  上書き可)。永続化済みサンプルがある場合、`algorithm test` は
  live fetch のサンプルを併用しない(二重計上の回避)。
- `ac problem system-cases <id> [--all] [--link URL] [--path PATH]
  [--refresh]` — コンテストが公開するシステムテストケースを公開
  Dropbox 共有リンク経由で `<problem>/testcases/system/` へ
  ダウンロードする(#100)。cargo-compete の `retrieve testcases
  --full` 相当。リンクの探索順は `--link` 明示指定 → 問題文 HTML
  中の `dropbox.com` リンク → コミュニティ索引(cargo-compete /
  snowchains の共有リンク + 同梱のコンテスト→パス対応表)で、
  いずれも公式 Dropbox API(`sharing/get_shared_link_metadata`、
  `files/list_folder`、`sharing/get_shared_link_file`)のみを使う。
  公開リンクが無い問題は `not_found` として報告され、代替ソースの
  推測は行わない。`--all` はセッション全問題を一括処理し、問題ごとの
  失敗はレポートに集約される。`--link` は `--all` と併用不可、
  `--path` は `--link` 専用(共有フォルダ内パスまたはファイル ID)。
  リモート側の `in/`・`out/` ディレクトリや `.in`/`.out`/`.ans`
  拡張子、zip アーカイブから `.in`/`.out` ペアを正規化して書き出し、
  出典リンク・リモートパス・取得時刻・コンテンツハッシュは
  `testcases/system/.meta.json` に記録される。永続化済みケースは
  `algorithm test` が `system` 種別のファイルケースとして実行する。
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

ヒューリスティック競技のツール取得・シード定義・実験・評価・選択・
提出を扱う。対象は実験 ID・ツールセット ID・シード集合 ID で指定し、
`--session`/`--file`/cwd の解決は `heuristic submit` のセッション
特定と `heuristic experiments` の絞り込みにだけ使う。

典型的な AHC フロー(AC-02)。ツールセットが 1 つ、実験が 1 つだけ
存在する競技中は ID の再入力なしで連鎖できる:

```sh
ac heuristic toolset prepare --problem a \
    --score-direction max --score-kind absolute   # --contest はセッションから推論
ac heuristic seeds define --kind eval --range 1 100 1   # --toolset は単一 ready を推論
ac heuristic experiment define exp-1 --seed-set <SS> \
    --candidate src/a.rs --build a               # --toolset 推論、bare PATH で候補 id=a
ac heuristic eval                               # 実験 id も単一なら省略可
ac heuristic eval --wait                         # 終端までブロック(従来の同期モード)
ac heuristic compare
ac heuristic promote a
ac heuristic submit                              # promote 済み候補を提出
ac submit status --watch                         # 提出結果を終端まで追跡
```

- `ac heuristic toolset prepare ...` — 公式ツールアーカイブを取得し、
  SHA-256 照合・展開・`cargo build --release`(アーカイブが release
  バイナリを同梱する場合はスキップ)・プローブを行い、ツールセットを
  `ready`/`failed` で永続化する。`--archive-url` で取得元を明示
  でき、省略時はタスクページからアーカイブリンクを探索する。
  `file://` URL はローカルアーカイブを読む(検証・オフライン用途)。
  `--expected-sha256` で改ざん検出、`--rebuild` で再ビルド強制、
  `--protocol` で batch/interactive を明示(省略時は `tester` の
  有無から検出)、`--time-limit-ms`/`--memory-limit-mb` で制限を記録、
  `--web-visualizer` で H-06 のフォールバック URL を記録する。
  `--contest` は省略時、解決した heuristic セッションのコンテスト
  束縛から推論する(非 heuristic セッションや束縛なしでは明示指定)。
- `ac heuristic toolset list [--contest SLUG]` — 永続化済み
  ツールセット(状態・プロトコル・スコア方向)の一覧。
- `ac heuristic seeds define --kind train|eval
  (--range S E STEP | --values 1,2,3 | --file seeds.txt)` — シード
  集合を解決して永続化する。ID は内容由来のため同一指定は冪等。
  `--toolset` は省略時、`ready` 状態のツールセットが 1 つだけなら
  それを使う(0 個・複数個では候補を列挙するエラー)。
- `ac heuristic seeds list [--toolset TS] [--kind KIND]` — シード集合の
  一覧。`--toolset` の既定は `seeds define` と同じ。
- `ac heuristic experiment define <id> [--toolset TS] --seed-set SS...
  --candidate ID=PATH|PATH... [--solver ID=PATH]... [--build ID[=MODE]]...
  [--param ID=K=V]... [--problem TASK] [--snapshot reference|copy]` —
  ツールセット・シード集合・候補ソースのスナップショット/ビルド情報を
  ピン留めした実験を定義する(#31 のマニフェスト)。`--build` は
  ピン留め済みソースを define 時にコンパイルし(rustc/cargo、
  `auto|rustc|cargo` を指定可、既定 auto+release)、生成バイナリの
  SHA-256 と決定的な `build-<sha256[..16]>` BuildId をマニフェストへ
  記録する(#76)。コンパイルは JobManager 経由で env scrub 済み。
  `--solver` は呼び出し側が用意したバイナリをそのままピン留めする
  従来経路(由来は不透明として記録)。両者は同一候補で併用不可。
  `--build` も `--solver` も無い候補はピン留めソース自身が評価時に
  実行される(スクリプトソルバー)。
  `--snapshot copy` はソースバイトをストアへ複製し、ワークスペース側の
  変更に影響されないピンを作る。`--build` はピン留め後の実効パスを
  コンパイルするため、Copy モードではスナップショット複製がビルド
  入力になる。`--toolset` の既定は `seeds define` と同じ単一 ready
  推論。`--candidate` は `ID=PATH` のほか裸の `PATH` も受理し、
  その場合の候補 ID はファイルステムになる(`src/a.rs` → `a`)。
- `ac heuristic experiment manifest [<id>]` — 再現マニフェスト
  (ツールセットピン・シードピン・候補ピン・環境・ポリシー)を表示。
  `provenance` ブロックに候補ごとの source_sha256 → build_id →
  trial が記録した build id 集合 → promoted → submissions の連鎖を
  まとめて返す(#76)。
- `ac heuristic experiment verify [<id>]` — マニフェストの全ピンを
  ファイルシステムと再照合し、pin ごとに verified/drifted/missing を
  報告する。`Reference` スナップショットはワークスペース実ファイル、
  `Copy` はストア内スナップショットを検査する。各 trial が
  `detail.solver_build_id` に記録したビルド ID とマニフェストの
  ピンも照合し、不一致は `trial-build:<trial>` ピンとして
  drifted になる(#76)。

評価・比較・選択・提出:

- `ac heuristic eval [<experiment>] [--holdout] [--candidate ID]...
  [--wait|--status|--cancel]` — 実験の評価プランを公式ツールで非同期実行する
  (既存 trial はスキップして再開)。デーモン側のオーケストレータが
  駆動し、リクエストは実行ターゲットを返して即座に戻る。CLI 切断や
  デーモン再起動後も永続化された trial 状態から再開される。
  `--holdout` は実験が選択に使わなかった `SeedKind::Eval` の
  シード集合だけを `{experiment}-holdout` 実験として評価する。
  `--wait` を付けると終端までポーリングして結果を表示する
  (従来の同期モード)。
- `ac heuristic eval [<experiment>] --status` — 評価の進捗を表示する。
  実験のライフサイクル状態、trial の状態別件数、実行中 trial と
  その job 状態、直近の失敗、オーケストレータの経過時間を報告する。
- `ac heuristic eval [<experiment>] --cancel` — 評価を中断する。
  実行中の trial job は JobManager 経由で止め、未着手 trial は
  `cancelled` に確定する。完了済み trial の結果は保持され、
  実験は `cancelled` で終端する。
- `ac heuristic experiments` — 実験レコードの一覧。解決できた
  セッションがあればそのセッションの実験に絞る。
- `ac heuristic compare [<experiment>] [--baseline CANDIDATE]
  [--baseline-experiment EXP]` — 候補をベースラインと同一シードで
  比較する。ベースライン既定は promote 済み候補、なければマニフェスト
  先頭。ツールセット/シード/制限/環境が異なる場合は条件差を全件
  明示する(暗黙に比較しない)。統計は合計/平均/中央値/Q1/Q3/分散、
  改善・悪化・同点のペア数、外れ値フラグ(Tukey fence)を含む。
- `ac heuristic promote [<experiment>] <candidate>` — 候補を選択として
  永続化する。過去候補への切替は同じ操作の繰り返し。
- `ac heuristic selection [<experiment>]` — 現在の選択を表示。
- `ac heuristic submit [<experiment>] [--candidate ID] [--language LANG]
  [--problem TASK] [--division with-ai|human-only]` — promote 済み
  (または指定)候補のピン留めソースを提出する。送信前にマニフェストの
  SHA-256/バイト長と実ファイルを再照合し、ずれていれば `SourceDrift`
  で拒否する(提出バイト == 評価バイトの保証)。レコードには
  `experiment_id`/`candidate` が記録され、`heuristic submissions` で
  公式結果と対応付けられる。部門は `--division`、省略時はセッション
  ルールの部門を使う。
- `ac heuristic submissions [<experiment>]` — 実験に紐付く提出
  レコード一覧(状態・判定・公式 submission id)。

heuristic 系コマンドの実験 ID は省略でき、省略時は解決したセッション
(heuristic の場合)に見える実験、なければ全実験のうち 1 件だけの
ときにそれを使う。0 件・複数件では候補を列挙するエラーになる
(実験を推測しない)。

## algorithm

`ac algorithm test` / `ac algorithm run` は単位の case root
(per_problem では `<problem>/testcases/`、single_package では
`testcases/<unit>/`、#522)配下の
ケースを発見してローカル実行する(#25)。`generated/` 直下の
ファイルは `algorithm cases` が生成したものとして、
`testcases/samples/` 直下の `sample-N.in`/`.out` は `problem samples`
が永続化した公式サンプル(#99)として識別される。generated の
ケースは期待出力を持たないため実行チェック(終了コード・
タイムアウト・メモリ)のみが判定される(ADR-0005 不変条件 2)。
永続化済みサンプルが存在する場合、statement からの live fetch
サンプルは実行対象に含めない(重複回避)。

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
- `--import-dir <dir>`: YAML 資産の一括取込(#101)。`--all` で
  ワークスペース内の全問題、`--problem` または対象解決で単一問題を
  対象にする。各問題について次の 2 系統を走査する。
  - `<workspace>/<dir>/<problem>.{yml,yaml}` — cargo-compete /
    ac-test の配置(パッケージルートの `testcases/<alias>.yml`)。
  - per_problem では `<unit>/<dir>/*.{yml,yaml}`(例
    `a/testcases/*.yml`)、single_package(#522)では単位の
    case root `testcases/<unit>/` 直下の `*.{yml,yaml}`。
  ケースは単位の case root(per_problem では
  `<unit>/testcases/`、single_package では `testcases/<unit>/`)へ
  `<name>.in`/`.out` として展開され、
  同名ケースは上書きされる(YAML 資産自体は変更しない)。問題ごとの
  失敗はその問題の `errors` に記録され、他の問題の取込は継続する。
  どの問題ディレクトリ名にも一致しないワークスペース直下の YAML は
  `unmatched` として報告される。`--list-only` で書き込みなしの
  確認ができる。

生成物は単位の case root 配下の `generated/<mode>.in` に書き込まれ、
`min`/`near-min`/`near-max`/`max`/`random-max` の 5 モードが対象。
解析できない形式(実数・文字列・多次元配列・厳密不等号など)は
保守的にスキップされ、`unsupported` 理由が応答に含まれる。
生成ケースには期待出力がないため、`algorithm test` では
サンプル・手動ケースと併せて実行チェックとして評価される。

`--from-spec`(#157)を付けると、永続化済み Problem Spec
(`ac analyze spec build`)が完全かつ全制約が解釈済みであることを
確認してから生成する。spec が部分的(`unparsed` あり)または
未解釈制約を含む場合はエラーで拒否する — spec→GenSpec の
完全な射影は未実装で、現状は完全性ゲートのみ。

## analyze

`ac analyze`(#157、#201)は静的リソース解析コア(`ac-spec` /
`ac-max` / `ac-iogen` / `ac-analysis` / `ac-llbc-extract` /
`ac-binding` / `ac-resource`)をアダプタ経由で公開する。
コアは OJ・CLI 非依存のまま、成果物は `<problem>/analysis/`
配下に永続化される(workspace-layout.md 参照)。

- `ac analyze spec build <id> [--lang <lang>] [--refresh]` —
  公式問題文 HTML から `ac-spec/1` Problem Spec を抽出し、
  `analysis/statement.html`(抽出元の生 HTML)+ `analysis/spec.json`
  (読み取り専用の JSON 射影)+ `analysis/spec.meta.json`(出典
  provenance)を保存する。`--refresh` はステートメントキャッシュの
  TTL を迂回して再取得する。
- `ac analyze spec get [<id>]` — 永続化済み spec の要約と
  provenance を表示する。`spec.json` の式は正規形
  (`Expr::key`)の文字列として表現される — `ac-spec/1` AST は
  JSON 直列化できないため、spec の source of truth は
  `statement.html` であり、読み出しのたびに再抽出される。
- `ac analyze max solve [<id>] --cost <EXPR> [--name <NAME>]` —
  永続化 spec と手書きコスト式(`ac-max` DSL、例:
  `N * M + sum(A_i)`)から `BoundResult` を計算し、
  `analysis/bounds/<name>.json` に保存する(既定名 `default`)。
  ソルバが厳密解を出せない場合も `BoundResult` の保証軸
  (導出・被覆・未解決項目)にそのまま反映され、黙って緩和される
  ことはない。
- `ac analyze io generate [<id>] [--style token|scanner|line|proconio]
  [--write]` — 永続化 spec/schema から I/O スケルトンを生成する。
  既定はプレビューのみで、`--write` で `analysis/io/<style>.rs`
  に保存する(既存ソリューションは触らない)。`token`/`scanner`/
  `line` は標準ライブラリのみで動く(std-only)。
- `ac analyze io judge --facts <PATH> --plan <PATH>` —
  `ac-iogen` の編集境界ジャッジを呼び出す。`EditFacts` /
  `EditPlan` の JSON を受け取り、受理/拒否と理由を返す
  (フロントエンド非依存、ADR-0010)。
- `ac analyze source [<id>] [--timeout-secs <SECS>]
  [--job-timeout-secs <SECS>] [--no-wait]` —
  問題ディレクトリの Rust ソースを対象にした統合ソース解析
  (#201)。問題ディレクトリを snapshot 化し、Charon
  (`nightly-2026-11-25` ピン留め、競技用 stable とは分離)で
  `.llbc` → Program IR へ落とし、`ac-binding`(I/O イベントと
  永続化 spec の意味的結合)と `ac-resource`(抽象解釈による
  時間・空間バウンド)を実行して根拠付きレポートを返す。
  レポートは `extraction`(Charon/ツールチェーン/キャッシュ/
  digest の provenance)、`binding`(イベント→シンボル結合、
  不一致、trip 検証、opaque I/O 数)、`io_summaries` /
  `io_assumptions`、`bounds`(`ac-analysis BoundResult` の配列:
  記号式・区間端点・導出/領域/終了性/被覆の直交軸・仮定・
  証拠・未解決項目を潰さず保持)、`program_errors`、`notes`
  を含む。`--json` ではレポート全体がそのまま出力される。
  前提として `ac analyze spec build` 済みの永続化 spec が必要
  (未作成なら spec build を促すエラー)。Charon 未導入時は
  型付きエラーで失敗し、test/submit 等の通常経路には影響
  しない(遅延解決)。コンパイル失敗は rustc 形式診断、
  `has_errors` はその旨のエラーとして報告される。
  `--timeout-secs` は Charon 実行の壁時計上限を上書きする
  (既定は extractor の budget。ランのジョブ期限
  `--job-timeout-secs` を超えることはない)。
  解析はデーモン側の非同期ランとして実行される(RA2-4):
  `source.analyze` はラン ID(`analysis-…`)を即座に返し、
  Charon コンパイルはラン専用スレッド上で `CancelToken` 付きで
  走るため、実行中でも他のデーモン要求(test/submit/problem
  含む)はブロックされない。CLI は既定で `source.analyze.status`
  を内部ポーリングして完了を待ち、`--json` の出力は従来どおり
  `SourceAnalyzeReport` 全体のまま。`--no-wait` を付けると
  ランハンドル(`{run, status, problem, task}`)をそのまま返す。
  `ac analyze source --status <RUN>` / `--cancel <RUN>` で
  既存ランの状態確認・キャンセルができる(IPC では
  `source.analyze.status` / `source.analyze.cancel`)。
  レポートが IPC フレーム上限を超える場合、status は `report`
  を省略して `report_bytes` でサイズを示し、クライアントは
  `source.analyze.report` のページ取得で JSON を再構成する
  (#265)。`--status` の人間向け表示は転送せず readiness のみ
  出す。
  キャンセルは実行中の Charon コンパイルに伝播し、ランは
  `cancelled` で終了する。他ランやデーモンの他機能には影響
  しない。ランはデーモンのメモリ上にのみ存在し、デーモン
  再起動では失われる(再実行はキャッシュにより冪等)。
  各ランにはジョブ全体(spec 読込・snapshot・Charon・lowering・
  binding・resource 解析を含む)の壁時計予算があり、既定は
  300 秒(`--job-timeout-secs <SECS>` または環境変数
  `AC_ANALYZE_JOB_TIMEOUT_SECS` で上書き、#218)。期限超過時は
  watchdog がランを `timed_out` で確定させ CancelToken を
  伝播するため、ランがレジストリから失われることはなく、
  途中までに生成されたレポートがあれば `report` に残る。
  resource 解析の予算は `ac-resource` の既定
  (`AnalysisBudget`: 壁時計 60 秒など)が適用され、環境変数
  `AC_ANALYZE_RESOURCE_MAX_WALL_SECS` で壁時計軸のみ絞れる。
  予算超過は `Unknown` バウンド+仮定/被覆ギャップとして
  部分結果に縮退し、ラン自体は失敗しない。

`spec build` / `source` 以外の `analyze` コマンドは official
フェーズに依存せず、解決した問題ディレクトリ上の `analysis/`
成果物だけを読む。`spec build` は `problem get` と同じく問題文の
fetch を必要とする。`source` は永続化 spec の読み出しと問題
ソースのコンパイルを伴うため非同期ランとして実行される
(RA2-4、上記参照)— デーモンハンドラは submit/status/cancel の
軽い呼び出しのみを担い、Charon コンパイル中も mutex を占有
しない。

## submit

`submit preview` / `submit send` は `submit.preview` /
`submit.send` を呼び、問題・言語・バイト長・SHA-256 を確定してから
送信する。ソースファイルは明示引数 → `--file` ヒント → カレント
ディレクトリの `src/main.rs`/`main.rs` の順で既定解決される。
`--problem` を省略すると `.ac/workspace.json` からソースパスの
タスクを逆引きし、`--language` は送信フォームの言語候補に対して
解決される(省略時はソース拡張子から推論し、判別できなければ
`rust`)。`submit preview --copy` は送信されるバイト列をそのまま
クリップボードへコピーする。

`submit send --watch` は送信後に終端状態(`final`/`not_accepted`)まで
`submit status` をポーリングして結果を表示する(cargo-compete の
submit 監視に相当。進捗は stderr)。`submit status` の ID も省略でき、
省略時は解決セッションの最新提出を対象にする。`--watch` は
`submit status [id] --watch` 単独でも使え、再実行なしで判定完了を
待てる。

セッションを持たない work unit でも、binding に official attachment
があれば `ac submit` はその unit の problem_ref・記録済みソースで
対象を解決する(#535)。sessionless であること自体は提出不可の理由に
ならず、official attachment の欠如(完全ローカル unit)だけが
送信前に拒否される。`submit list` は `unit_id` 指定で unit 単位の
履歴も引ける。

AtCoder は提出 POST に Cloudflare Turnstile を必須化しており、
提出フォームが `cf-turnstile-response` を要求する。ac は token を
自分で生成せず、利用者のブラウザに常駐する拡張機能(ADR-0020)に
mint を委ねる。拡張は daemon 常駐の loopback bridge と、
`ac login` と同じページで保存される service pairing(`ac-service=`
fragment)で接続する。pairing が無い、または拡張の poll が切れて
いる場合、`submit preview`/`submit send` は対応ブラウザで pairing
URL を開き、pairing 完了後に続行する。拡張未導入の場合は
`ac login` が案内する導入手順(extension export + load unpacked)に
従う。

`submit send` は intent を先に永続化し、POST は 1 回だけ試行する。
結果が不明(`unknown`)の場合は自動再送せず、`submit status` が
`submissions/me` 照合または status/json 追跡で確定させる。
HTTP 200 で `alert-danger` を含む再描画(サイト側拒否)は
`rejected` として intent に理由を残し、自動再送しない。
`submit list` は各エントリに前回提出との差分(SHA-256 の一致/相違)
を付けて返す。

提出は条件付き提出の状態契約(local-first.md §7、#501)に従う。
`submit evaluate` は `submit.evaluate` を呼び、方針
(`submit.policy`: 既定 `test_only`)・必要テスト条件・arm状態・
ゲート判定を表示するだけで、送信も `.ac/automation.json` の変更も
行わない。明示的な `ac submit` / `submit send` は一回分の形態bと
して評価され、必要テスト・資源条件を満たさない場合は阻害理由を
示して例外確認を一度だけ求める。`submit send` は確認済みの場合に
`--confirm-override` を付ける(対話の裸 `ac submit` は確認dialogが
その役割を果たす)。認証失効・対象不一致・送信結果不明・期限切れ
などの硬い停止条件は例外確認でも解除できず、送信前に拒否される。
継続的な自動提出は `problem.toml` / `project.toml` の
`[submit.arm]`(`enabled` / `duration_secs` / `max_sends` /
`allow_override` / `rearm`)でのみ有効化でき、既定は無効である。

スタブ(`unimplemented` を返し、担当 Issue をメッセージに含む):
`results.*`(#34)。

## tui

`ac tui` はキーボード操作の全画面クライアント(ratatui/crossterm、
ADR-0007 D-5)である。コンテスト当日の一連の操作 — セッション/コンテスト
選択、問題一覧・問題文・サンプル表示、`algorithm test` の実行と結果
確認、提出プレビュー/送信と `submit status` のポーリング追跡、認証・
デーモン状態の表示 — を 1 つの画面内で完結させる。ヒューリスティック系
(`heuristic.*`)も実験一覧・評価進捗・比較・昇格まで同じ IPC 契約で
扱う。

TUI はドメインロジックを持たず、すべての読み書きを CLI と同じ
`ac-ipc` メソッド経由でオンデマンド・デーモンへ送る。デーモン不在時は
CLI と同じく `connect_or_spawn` がデーモンを起動し、匿名認証時は
`auth status` の内容とブラウザ Sign in の案内を表示する。

デーモン側にイベント購読の IPC がまだないため、提出状態と評価進捗は
`submit status` / `heuristic.eval.status` のポーリングで更新する
(`--watch` と同じ意味論)。デーモン IPC が POSIX 限定のため、この
コマンドは Unix 系のみで利用できる。

### 画面とキー(v2)

画面契約は `docs/requirements/tui-v2/` が正本である。実装は v2 の
1 経路だけで、`AC_TUI_V2` のような切替環境変数はない。ルートは
Home / Discover / Algorithm(session,problem,tab) /
Heuristic(session,toolset,experiment,tab) / Status、オーバーレイは
Palette / Picker / Form / Confirm / Auth / Help / Detail。

- グローバル: `Ctrl+P` コマンド検索、`Ctrl+B` sidebar 切替
  (狭幅では picker)、`Tab`/`Shift+Tab` focus、`Esc` modal close、
  `Ctrl+C` 終了、`?` Help。`q` は入力中以外で終了。
- 移動: `↑↓`/`j k`、`Enter`、`PgUp`/`PgDn`、`Home`/`End`。
- Algorithm: `1`–`4` タブ、`[`/`]` Analysis サブタブ、`e` 編集、
  `t`/`r` test、`c` copy、`g` samples、`u` submit、`s` analysis、
  `f`/`o` filter/sort、`x` cancel(有効時)。
- Heuristic: `1`–`5` タブ、`e`/`E` eval/holdout、`c` compare、
  `p` promote、`u` submit、`x` cancel(有効時)。
- Status: `r` refresh、`i` sign-in(browser bridge)。

action はタイトル・別名・キーの case-fold 部分一致で `Ctrl+P` から
検索でき、無効な action は palette に出さず理由を Help に出す。
Status は切断中も最後の値と理由を表示し、復旧すると同じ対象を
再取得する(送信は再実行しない)。

### v1 からのキー移行

v1(cf6be88)の専用画面は v2 の route / overlay に統合済み。キーが
変わった操作は次のとおり。ここにない操作は同じキーで動く。

| 操作 | v1 | v2 |
| --- | --- | --- |
| コンテスト検索 | Home `c` / 先頭行 | `c` または Discover の `/` |
| URL・ID で開く | `u` | `o` |
| 直近セッション再開 | Home `r` | 直近行で `Enter` |
| 全セッション | Sessions 画面 | Home 直近 / `Ctrl+P` "All sessions" |
| AHC セッション一覧 | `a` / `h` | Home 直近 / sessions picker |
| 参加設定 | `p` mode · `d` division · `w` workspace | 各 step で `←`/`→` |
| 参加設定の path | `e` | `e`(変更なし) |
| 提出履歴 | `l` | `4`(Algorithm)/ `5`(Heuristic) |
| 解析画面 | `a` | `3` |
| Source analysis | `s`(専用画面) | `3` → `[`/`]` で Source → `s` |
| Max / IO | `m` / `i` | `3` → `]` で Max / IO |
| 状態・サインイン | `i`(Status 画面) | `i`(Status route)、`r` refresh |

## auth

AtCoder の公式操作にはログインセッションが必要であり、通常経路は
`ac login` のブラウザ連携である。`ac login` は毎回 project の
`.ac/browser-extension/` へ同梱の「ac AtCoder session bridge」拡張機能を
書き出し、既定ブラウザを検出して拡張機能ページと AtCoder の公式
ログインページを開く。端末には拡張機能の絶対パス、ブラウザ名、
Developer mode と Load unpacked の手順が番号付きで表示され、TUI の
sign-in overlay にも同じ手順が出る。ブラウザへの読み込み・有効化と
AtCoder へのログインは利用者が行い、ac は既存ブラウザ設定を変更しない。
extension が pairing を保存すると bridge へ hello を送り、ac は
「extension 接続済み」を表示して公式ログインの完了を待つ。90 秒以内に
hello が届かない場合は、絶対パスと再読み込み・再実行手順を表示して
`ac login` が終了する。

browser extension は AtCoder ページ上で `chrome.cookies` から
`REVEL_SESSION` だけを読み、one-time pairing token とともに bridge
へ POST する。bridge は短時間だけ `127.0.0.1` に bind する。ac は受け取った候補をデーモンの
`auth.import` で `GET /settings` による生存確認し、成功したときだけ
project-local の credential store(`<project>/.ac/credentials/`、
owner-only file。ADR-0019)へ保存する。OS の資格情報ストアは使わない。
cookie 値は URL・argv・ログ・出力のいずれにも現れない。

pairing state の寿命は bridge に紐付く。CLI は fragment に bridge
deadline + 30 秒の grace を絶対時刻として刻印し、extension はその
`expiresAt` を採用する(上限は受信から15分)。さらに bridge への
送信が network error で失敗した時点で pairing を即時破棄するため、
cancel・timeout・失敗で bridge が先に終了しても、古い連携が secret を
扱い続けることはない。extension の pairing は `chrome.storage.session`
に保持され、browser 再起動時に消える(ADR-0018)。

認証コマンドは IPC 経由でデーモンへ送られ、デーモンが保持する
`Client`(cookie jar と credential store を共有する本番クライアント)を
直接操作する。CLI 側で credential file を直接書き込むとデーモンの
メモリ上 jar が再起動まで古いままになるため、この経路を採用した。

- `ac login` — extension ファイルを `.ac/browser-extension/` へ
  書き出し、検出した既定ブラウザの拡張機能ページと公式ログイン
  ページを開いて、extension からの候補を検証・保存する。初回設定と
  対応ブラウザの URL は `docs/install.md` を参照。
  `--export-extension <dir>` は export 先を明示する上書き。
- `ac auth status` — 認証状態(`unknown`/`anonymous`/`authenticated`)、
  credential 保存の有無とストア障害(`store_error`)、`_TS` 由来の
  有効期限ヒント(分)、ライブ確認の結果とアカウント名を表示する。
  ライブ確認が失敗しても保存状態は報告する。
- `ac auth logout` — メモリ上の cookie jar と保存 credential を破棄する。

認証系エラー(`SessionExpired`・ブラウザハンドオフ・import 拒否)は
一律に `ac login` のブラウザ認証を案内する(`REAUTH_GUIDANCE` に集約)。
cookie 値は `--json` を含むいかなる出力にも現れない。

`ac doctor` の `auth` 項目は credential store の種別
(`project-local`)と保存有無だけを報告し、デーモン不在でも
スポーンせず動作する。credential file の読み取りが失敗した
場合(権限不正・破損など)、クライアントは匿名モードへ縮退する
— 問題文やコンテスト一覧など公開エンドポイントはそのまま使え、
認証必須の操作だけが失敗する。縮退中は `ac auth status` の
`store_error` と `ac doctor` の `auth.error`/`backend` で原因を
確認でき、store が復旧すれば次回の生存確認で保存済みセッションが
再読込される。

credential store は project-local の owner-only file であり
(ADR-0019)、外部の資格情報サービスを呼ばないため、OS の認証
ダイアログや承認待ちでコマンドがブロックされることはない。
file I/O の失敗はストア障害と同じ `store_error`/エラー経路に乗る。
fixture トランスポート(`AC_ATCODER_FIXTURE_DIR`)では `MemoryStore` が
使われ、credential file に依存しない。

`problem system-cases` はユーザ自身の Dropbox API トークンを必要と
する。Dropbox App Console で `files.metadata.read` と
`sharing.read` スコープを持つトークンを発行し、
`<project>/.ac/tokens/dropbox.json` に `{"access_token": "..."}` として
保存する(パーミッションは 0600 推奨)。トークン未設定時はセットアップ
手順付きのエラーになり、`ac doctor` の `dropbox` 項目は設定有無と
ファイルモードだけを報告する — トークン値そのものは一切出力されない
(#100)。

## 既知の制限

- 公式ページの HTML パーサは非契約のマークアップを寛容に解釈する。
  問題文・コンテスト一覧/詳細/ルール・タスク一覧・ユーザプロフィールは
  実 atcoder.jp ページのキャプチャを fixture とした契約テストで検証
  している(#94)。ログイン必須または `robots.txt` で収集が禁じられた
  ページ(`submissions/me`、clarifications、`history/json`、
  `standings/json` 等)は合成 fixture のみが根拠であり、マークアップ
  変更の検出は実機確認に依存する。問題文ページで言語別コンテナは
  見つかるが節・サンプルが 1 件も取れない場合は、空の成功ではなく
  `Parse` エラーになる。
- credential store が読めない間、デーモンの AtCoder クライアントは
  匿名モードで動く(#97)。認証必須の操作はセッション切れ相当で
  失敗し、`ac auth status` の `store_error` で障害を確認できる。
  store 復旧後は次回の生存確認で保存済みセッションが戻る。
  credential store は project-local file のため外部サービスの
  応答待ちでハングすることはない(ADR-0019)。
- セッション cookie のローテーション永続化は best-effort(#167)。
  書き込みに失敗しても fetch 自体は成功し、障害は `ac auth
  status` の `store_error` に記録される。ストア障害中は永続化の
  再試行を行わず、次回の生存確認でストアが復旧すれば永続化が
  再開される。
- セッションは SQLite(`sessions` テーブル、スキーマ v3)に永続化され、
  デーモン再起動後も復元される(#23)。`detail` カラムのバージョン付き
  JSON が集約の正本で、スカラー列は問い合わせ用の投影である。
- `contest join` が生成するワークスペースのレイアウトは
  `docs/workspace-layout.md` を参照。cargo-compete 互換の Cargo
  ワークスペース構成を採用する。新規問題の `Cargo.toml` に注入する
  依存は `.ac/dependencies.toml` で宣言でき、cargo-compete
  ワークスペースの adopt 時は `compete.toml` の
  `[template.new] dependencies` のみが取り込まれる(#119)。
- `heuristic eval` はデーモン側オーケストレータによる非同期実行で、
  進捗は `--status` のポーリングで確認する(ライブイベント購読は
  未提供)。中断後の再開は同じコマンドの再実行(およびデーモン起動時の
  recover + orchestrator 再 spawn)で行う。`--wait` で同期モードに
  できる。
- `--build` でコンパイルしたソルバーは define 時点のピン留めソースから
  作られる。cargo ビルドではソースピンは対象ファイルのみを覆い、
  `Cargo.toml`/`Cargo.lock` のドリフトはソースフィンガープリントの
  対象外である(実行バイナリの SHA-256 は記録される)。`--solver` の
  外部バイナリは由来メタデータを呼び出し側が供給する。
- `heuristic submit`・`toolset prepare` のタスクページ探索は実
  atcoder.jp へのアクセスを伴う。アーカイブ取得は `file://` でも
  代替できるが、公式登録 POST と提出フォーム操作はローカル検証の
  対象外である。
- 対象解決のパス比較は canonicalize 後の実パスで行う。セッション作成時
  (`contest join --workspace` / `session create`)に `workspace_root` を
  正規化し、ヒント照合時にも cwd・編集中ファイルと保存済みルートの両方を
  正規化するため、macOS の `/tmp`→`/private/tmp` のようなシンボリック
  リンク経由のパスでも一致する。正規化前に保存されたセッションも
  照合時に解決される。
- Windows は Phase 1 対象外(ADR-0006)。IPC・デーモン系コマンドは
  POSIX のみ動作する。
- `ac` バイナリを更新しても、起動済みデーモンは古いメソッド集合の
  まま応答し続ける(例: `auth.status` が `unknown` になる)。
  `daemon status` / `doctor` はバージョン不一致を `stale` として
  表示し、`ac daemon restart` で新しいバイナリのデーモンへ
  置き換える(#86)。デーモンがメソッド自体を知らない `not_found`
  を返した場合も、CLI/TUI のエラーに同じ `ac daemon restart`
  への誘導が付く(#93)。リソース未検出の `not_found` には付かない。
  再起動は SIGTERM/SIGKILL で行い、IPC 経由のシャットダウン
  メソッドは持たない — 古いデーモンには存在しないメソッドだから
  である。中断した評価 run は次回起動時に recover される(AC-06)。
- `ping` の応答は `activity` に実行中 job(queued/running)と
  in-flight な評価 run の件数を含む(#93)。`daemon status` は
  これを表示し、`daemon stop` / `daemon restart` は中断される
  仕事がある場合に注記を出す(停止自体はブロックしない)。
  このフィールドを持たない古いデーモンでは件数表示を省略する。

## シェル補完

```sh
ac completions bash > ~/.local/share/bash-completion/completions/ac
ac completions zsh  > "${fpath[1]}/_ac"
ac completions fish > ~/.config/fish/completions/ac.fish
```

clap 定義から `clap_complete` で生成するため、コマンド追加に追随する。

# P2-H: Heuristic 基本フロー縦スライス統合・受入検証(#33)

対象 Issue: [#33](https://github.com/rebuildup/ac/issues/33)
検証契約: `docs/requirements/quality-acceptance.md` の AC-02・AC-06、
および §1(スコープ)・§5(品質目標)。
検証環境: macOS(arm64)、ワークツリー `release-0-1-0` 派生ブランチ `33`、
`target/debug/ac` 実バイナリ + 実デーモン + 実ジョブマネージャ +
ファイルバックエンド SQLite(`$XDG_STATE_HOME/ac`)。
実施日: 2026-11-29。

## 1. 検証方法

実 atcoder.jp・実ツールアーカイブ・実提出は一切使わない。公式ツールの
代わりに、#30 が採用した「公式スケルトン + 疑似バイナリ」方式を
拡張し、**実際に `cargo build --release` でビルドされる Rust 製の
疑似 gen/vis/tester** を同梱した zip アーカイブを `file://` URL で
`heuristic toolset prepare` に食わせた。疑似ツールは spike #11 §3 の
CLI 契約(`gen <seeds.txt> -d <dir>`、`vis <in> <out> [--no-vis]`、
`tester <solver> [args]`・スコアは stderr)に従い、スコアを
`Score = <n>` 形式で出力する。疑似ソルバーは `cat`(入力エコー)と
固定誤答のシェルスクリプトで、候補ごとに `--solver` で差し替えた。

ツールセット・シード・実験・トライアル・提出リンクは全て実 SQLite
(`state.db`)に永続化され、検証は実 `ac` CLI → 実デーモン IPC の
経路で行った。

## 2. 実装した差分(受入のための最小配線)

Issue #33 の E2E チェーンは「実験定義」がライブラリ専用で CLI から
駆動できないことが判明したため、**最小限の CLI/IPC/デーモン配線を
このブランチで追加した**(issue 化ではなく本 Issue のスコープと判断。
理由: AC-02/AC-06 の受入証跡を CLI 操作として再現可能にすることが
本 Issue の目的であり、定義系 7 メソッドは既存 #31/#32 モデルへの
薄い写像に留まる)。

- `proto.rs`: `heuristic.toolsets.prepare|list`、
  `heuristic.seeds.define|list`、`heuristic.experiments.define`、
  `heuristic.manifest|verify` を追加。
- `daemon.rs`: `DaemonToolFetcher`(`https?://` は reqwest、
  `file://` はローカル読み)、各ハンドラ、起動時
  `ExperimentManager::recover()` 呼び出し(AC-06 の再起動復元を
  デーモン起動経路に接続)。
- `cli.rs`: `heuristic toolset prepare|list`、
  `heuristic seeds define|list`、`heuristic experiment define|manifest|
  verify` を追加。
- `docs/cli.md`: コマンド体系・IPC 表・heuristic 節・既知の制限を更新。

## 3. E2E 実行記録

### 3.1 ツールセット取得→ビルド(batch / interactive)

```text
$ ac heuristic toolset prepare --contest ahc999 --problem a \
    --score-direction max --score-kind absolute \
    --archive-url file://…/batch-tools.zip
toolset      ahc999_a-ca1b9cd9d6c9
status       ready
protocol     Batch
install      /tmp/ac-e2e-p2h/state/ac/files/toolsets/ahc999_a-ca1b9cd9d6c9
archive      ca1b9cd9d6c952a9…
seeds        seeds-a6e2b7a04068
probe        gen:ok vis:ok
```

- zip 展開 → `cargo build --release`(疑似ツールは実コンパイル)→
  プローブ → `ready` 永続化まで 1 コマンドで完走(約 1.4 秒)。
- `tester` を含まないアーカイブは `Batch`、含むアーカイブは
  `Interactive` として自動検出された(`--protocol` 省略時)。
- interactive 版(`gen`+`tester`+`vis`)も同様に `ready`、
  プローブ `gen:ok tester:ok vis:ok`。
- 失敗系: zip 展開物の実行ビットが落ちる prebuilt 構成では初回
  `prepare` が `failed`(probe)レコードを残し、chmod 後の再実行が
  同一コンテンツ由来 ID で `ready` に upsert することを
  デーモン単体テスト(`heuristic_toolset_prepare_seeds_experiment_
  define_verify`)で確認済み。

### 3.2 シード集合定義

```text
$ ac heuristic seeds define --toolset <TS> --kind eval --range 1 4 1
seed set     ahc999_a-ca1b9cd9d6c9-eval-61135513c729
seeds        4
```

- `--range`/`--values`/`--file` の 3 形式を IPC で受理。
- ID は `{toolset}-{kind}-{entries_sha256[..12]}` の内容由来。
  同一 spec の再定義は同一 ID を返す(冪等)。`--kind train` も別 ID で
  共存し、holdout 評価の分離に使える。

### 3.3 実験定義とマニフェスト

```text
$ ac heuristic experiment define exp-batch2 --toolset <TS> \
    --seed-set <SS> --candidate a=…/a.rs --solver a=…/solver-a.sh \
    --candidate b=…/b.rs --solver b=…/solver-b.sh
experiment   exp-batch2
status       planned
manifest     v1
```

- `heuristic experiment manifest exp-batch2` で format v1 マニフェスト
  (ツールセットピン: archive SHA-256/プロトコル/スコア方向、シードピン:
  entries SHA-256、候補ピン: ソース SHA-256/バイト長 + ソルバービルド
  ピン、環境情報、ポリシー)を確認。
- `--snapshot copy` 指定時はソースバイトが
  `files/snapshots/<sha256>` に複製され、マニフェストの
  `source.mode` が `Copy` になることを確認。

### 3.4 評価(batch / interactive・並列)

```text
$ ac heuristic eval exp-batch2
SEED_SET                                 EXPERIMENT  DONE  FAILED  CANCELLED  UNFINISHED
ahc999_a-ca1b9cd9d6c9-eval-61135513c729  exp-batch2  8     0       0          0
```

- batch: 2 候補 × 4 シード = 8 trial 全完了(約 0.3 秒)。
  gen→solver→vis の各ジョブが JobManager(Bulk クラス)経由で実行。
- interactive: 同構成で 8/8 完了(約 0.14 秒)。tester がソルバーを
  駆動し、スコアを stderr から回収する経路を確認。
- 並列スループット: 40 シード × 2 候補 = **80 trial / 1.47 秒**
  (疑似ツールは即時終了のためプロセス起動が支配的。実ソルバーでは
  ソルバー実行時間が支配する)。`bulk_concurrency` 既定は
  `max_concurrency` で、ジョブキューイングによる並列実行を確認。
- 冪等再開: 完了済み実験への `heuristic eval` 再実行は即座に同一
  カウントを返し、新規 trial を作らない。

### 3.5 比較・promote・選択

```text
$ ac heuristic compare exp-inter --baseline b
CANDIDATE  VALID  SUM     MEAN   MEDIAN  Q1..Q3          VAR     W/L/T (n)
a          4      100.00  25.00  25.00   17.50..32.50    125.00  4/0/0 (n=4)
$ ac heuristic promote exp-inter a
promoted     a
```

- `compare` はベースライン(既定: promote 済み→マニフェスト先頭)との
  同一シード比較で、合計/平均/中央値/Q1/Q3/分散・W/L/T・外れ値を出力。
  条件差(ツールセット/シード/制限/環境)は `conditions.differences` に
  全件列挙される設計(#32)。
- `promote` は選択を永続化し、`selection` で参照できる。再 promote で
  切替可能。

### 3.6 再現性(AC-06)

```text
$ ac heuristic experiment verify exp-batch2
reproducible yes
CANDIDATE  PIN            STATUS
a          source         verified
a          solver-binary  verified
b          source         verified
b          solver-binary  verified
```

- `solver-a.sh` を 1 バイト改変 → `solver-binary: drifted` /
  `reproducible no`。復元すると `verified` に戻る。
  ワークスペースソース改変時は `source: drifted` を返す
  (デーモン単体テストで確認)。
- マニフェストは `experiments.detail` JSON(schema v6/v7)に保存され、
  ツールセットの archive SHA-256・シード entries SHA-256・候補
  ソース/ソルバーの SHA-256+バイト長をピンする。

### 3.7 デーモン再起動・中断復帰(AC-06)

```text
# sleep 30 の疑似ソルバーを含む exp-restart の eval をバックグラウンド
# 実行中にデーモンを kill
$ kill <daemon pid>
# クライアントは "connection to daemon closed" で終了

# 次の CLI 呼び出しでデーモンが自動再スポーン(起動時 recover 実行)
$ ac heuristic experiments
exp-restart  running  …   # 状態は running のまま保持

$ ac heuristic eval exp-restart   # 再実行で未完 trial を再開
SEED_SET  …  DONE 8  FAILED 0  CANCELLED 0  UNFINISHED 0
$ ac heuristic compare exp-restart --baseline slow
fast  4  1000.00  250.00  …  4/0/0 (n=4)
```

- kill 時点で `fast` 候補の trial は完了済み、`slow`(sleep 30)の
  trial は孤児プロセスとして残存。デーモン再起動後の `heuristic eval`
  が残 trial を回収し、全 8 trial が終端・実験が `completed` に
  settle した。孤児ジョブの生死判定と trial の requeue は
  `ExperimentManager::recover()` + 評価プラン再開の組み合わせで
  機能することを確認。
- 「複数日セッション」相当は永続化状態のみで再現可能:
  ツールセット・シード集合・実験・トライアル・promote 選択は
  全て SQLite にあり、デーモン再起動(=プロセス死)を挟んでも
  `experiments`/`manifest`/`verify`/`compare`/`promote` が同一結果を
  返すことを確認した。

## 4. AC 対応表

| AC | 要求 | 結果 | 証跡 |
| --- | --- | --- | --- |
| AC-02 | 公式ツール取得→入力生成→並列評価→スコア→候補ピン→提出→結果 | **一部 pending** | ツール取得〜比較〜promote まで実機検証済み(§3.1〜3.5)。`heuristic submit` の実提出は実 atcoder.jp 必須のためローカル未検証。提出バイト==評価バイトの保証はデーモン単体テスト `heuristic_submit_links_experiment_and_candidate`(FakeGateway で source_sha256/byte_length 一致を検証)で担保 |
| AC-06 | 再現性・比較・再起動永続化 | **passed** | §3.6/§3.7。マニフェスト verify・drift 検出・デーモン kill 復帰を実機確認 |

## 5. 品質評価(リリース指示)

### 5.1 コア AHC ループの操作数

| 工程 | `ac` CLI | 手動/pahcer 相当(spike #11 §9 調査) |
| --- | --- | --- |
| ツール取得・ビルド | `toolset prepare` 1 回 | zip DL・展開・`cargo build`・動作確認を手作業(複数ステップ、環境依存) |
| シード定義 | `seeds define` 1 回/集合 | seeds.txt を自前で用意・記録 |
| 実験定義 | `experiment define` 1 回 | パラメータ・ソース・シードの対応をメモ/スクリプトで管理 |
| 評価 | `eval` 1 回(再開は再実行のみ) | gen→solver→vis をシード×候補で手動/シェルループ実行、ログ集約 |
| 比較 | `compare` 1 回 | スコア表を表計算/スクリプトで集計・条件差の確認は自前 |
| 選択 | `promote` 1 回 | 「どの版を出すか」を記憶/メモで管理 |
| 提出 | `submit` 1 回(検証付き) | ブラウザ or submit 系ツールで手動送信、版の取り違えリスク |
| **合計** | **6〜8 コマンド** | 上記を人手または自作スクリプトで都度再構成 |

pahcer 型ワークフローでも「評価→スコア集計→提出」は自動化できるが、
ツールセットの版管理・シード集合の再現・候補ソースのピン留め・
条件差の明示・提出バイト同一性の保証は `ac` のマニフェスト/ストアが
肩代わりする領域であり、手動ではノートやスクリプトの暗黙知に依存する。

### 5.2 並列評価効率

- 80 trial(40 seeds × 2 candidates)を 1.47 秒で完了。疑似ツールは
  即時終了のため計測はプロセス起動オーバーヘッド込みの上限値。
  実ソルバー(AHC で数秒/試行)では Bulk 並列度がそのままスループットに
  効く。逐次実行に対し、`bulk_concurrency`(既定 = max_concurrency)
  によるジョブキュー並列が確認できた。
- キャンセル/部分再開: eval は同期で中断すると trial が未完のまま
  残り、再実行で完了済みをスキップして再開する(§3.7 で実証)。
  `--candidate` フィルタで部分評価も可能。

### 5.3 再現性エビデンス

- マニフェストのピン一覧: ツールセット(archive SHA-256/プロトコル/
  score direction/kind/seeds version)、シード集合(entries SHA-256/
  件数/kind)、候補(ソース SHA-256/バイト長/モード/パラメータ/
  ソルバービルドピン)、環境(OS/arch/rustc/cargo)、ポリシー。
- `verify` 出力: pin ごとの verified/drifted/missing と総合判定。
  実際にソルバーバイナリ改変で `drifted` を検出(§3.6)。
- 再起動復元: デーモン kill → 自動再スポーン → `recover()` +
  eval 再開で全 trial 終端・実験 completed(§3.7)。

### 5.4 提出安全性(heuristic 経路)

- 送信バイト == 評価バイト: `heuristic submit` はマニフェストの
  ソースピンを再指紋化し、ずれがあれば `SourceDrift` で拒否
  (#32 実装)。デーモン単体テストで提出レコードの `source_sha256`/
  `byte_length` がピンと一致することを検証済み。
- duplicate-in-flight / unknown reconcile: 提出パイプライン(#21/#27)
  共通の intent 永続化・照合機構に乗る。heuristic 固有の追加層は
  実験/候補リンクのみ。

## 6. ギャップ・既知の制限・要人間検証

- **`heuristic submit` の実提出**: セッション + 実 atcoder.jp
  ゲートウェイが必須のため未検証。人間による実機確認が必要
  (AC-02 の提出→結果部分)。
- **`toolset prepare` のタスクページ探索**: `--archive-url` 省略時の
  atcoder.jp スキャンは未検証(ネットワーク禁止のため)。`file://`
  経路と https 経路の fetcher 実装は共通。
- **実公式ツールとの互換性**: 疑似ツールは spike #11 の CLI 契約に
  従うが、実 AHC アーカイブ(gen/tester/vis の実引数・出力形式・
  `seeds.txt` 形式)での prepare/eval は未検証。実機での初回
  prepare が最初の実地確認ポイント。
- **`heuristic eval` は同期実行**: 大規模シード集合では CLI 呼び出しが
  長時間ブロックする。非同期ジョブ面は将来 Issue 候補。
- **ソルバーのビルドメタデータは呼び出し側供給**: `ac` は候補を
  コンパイルしない。`--solver` で実行バイナリを指定する運用。
- **失敗ツールセットレコードは `install_root` を持たない**:
  再 prepare はコンテンツ由来 ID で upsert するため実害はないが、
  失敗レコードから install 先を直接は引けない(本検証でワークアラウンド
  として使用)。

## 7. 結論

AC-06(再現性・比較・再起動永続化)は実機で **passed**。AC-02 は
ツール取得→並列評価→スコア→候補ピン→比較→promote まで実機で
**passed**、公式登録 POST と提出→結果取得のみ実 atcoder.jp 必須の
ため **pending(人間検証)** とした。コア AHC ループは 6〜8 コマンドで
完結し、手動/pahcer 型ワークフローに対しツールセット版管理・
シード再現・候補ピン・条件差明示・提出バイト同一性をマニフェスト/
ストアで保証する点が定量的・定性的な優位として確認できた。

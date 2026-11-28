# AHC 実アーカイブ互換性検証記録

Issue #75 の検証記録。公式ツール配布 ZIP(公開 URL、認証不要)を
実際に取得し、`ToolsetManager::prepare` → `gen`/`tester`/`vis`
実実行 → 評価 → スコア解析までを実 `ac` CLI(IPC → デーモン)で
通し、発見した非互換と修正をまとめる。fixture/mock ではなく
実バイナリ(`cargo build --release` 済み公式ツール)を使用した。

## 1. 検証対象アーカイブ

| コンテスト | 形式 | archive URL | SHA-256(先頭 12) | toolset id |
| --- | --- | --- | --- | --- |
| AHC001(2021) | batch・旧世代ツール | `https://img.atcoder.jp/ahc001/ded8fd3366b4ff0b0d7d053f553cdb84.zip` | `167a9f89fd34` | `ahc001_a-167a9f89fd34` |
| AHC073(2026-10) | batch・現行テンプレート | `https://img.atcoder.jp/ahc073/A21qfZSs.zip` | `648e1d0f4ea7` | `ahc073_a-648e1d0f4ea7` |
| AHC074(2026-10) | interactive(tester あり) | `https://img.atcoder.jp/ahc074/YAAu43G9.zip` | `ddd4c54f24cc` | `ahc074_a-ddd4c54f24cc` |

- 全 SHA-256(完全値):
  - ahc001: `167a9f89fd34c21620d2c5c0eddf5fcc4171a9a86337029225243ac560a59a1c`
  - ahc073: `648e1d0f4ea79ad596244c62160fa29be4c8f764b9a3888aa5ce7d1000146590`
  - ahc074: `ddd4c54f24cc393cf20d90cdac3fd0cadad91daa29320c032c40f9b9ead6a780`
- 検証環境: macOS (arm64)、rustc/cargo 1.100.0、デーモンは
  `XDG_RUNTIME_DIR`/`XDG_STATE_HOME` を `.tmp/` 配下に向けた
  隔離インスタンス。ツールの `cargo build --release` は
  `apply_scrubbed_environment` 済み環境で実行された。
- 各コンテストのタスクページからの**リンク自動検出**(引数
  `--archive-url` なし)で prepare した。`_windows.zip` は
  記録のみで fetch していない。

## 2. 実施した検証と結果

### 2.1 prepare(discover → fetch → SHA-256 → extract → build → probe → persist)

3 件全て `status: ready` で完走。`tools/` Cargo クレートの
`cargo build --release` が実依存(proconio / rand / clap / svg 等、
Cargo.lock 固定)込みで成功し、gen/vis(/tester)の probe も ok。
ahc001 は edition 2018 + rand 0.7 系の 2021 年ツールで、現行
ツールチェーンでもそのままビルドできた。

### 2.2 実バイナリの直接スモーク

- ahc073 `gen seeds.txt -d in/`: `{:04}.txt` を生成、進捗は stderr。
- ahc073 `vis in out --no-vis`: 正常解で `Score = 1`(stdout)、
  不正解でエラー行 + `Score = 0`(stdout、exit 0)——契約通り。
- ahc074 `tester solver.py < in/0000.txt`: 実対話プロトコル
  (公開情報 → K 枚の pattern → R=1024 ターンの count+moves)を
  駆動し、`Score = 393216` を **stderr** に出力、exit 0。

### 2.3 評価 E2E(`seeds define` → `experiment define` → `eval`)

自明なソルバー(ahc073: K 個の magic circle を (0,0) に置き操作なし、
ahc074: K 枚の `.` pattern + 各ターン count=0、ahc001: n 個の
縮退矩形)で 2 seed × 1 candidate を実行。

| コンテスト | 結果 | 記録スコア |
| --- | --- | --- |
| ahc073(batch) | 2/2 completed | `Score = 1` を正しくパース |
| ahc074(interactive) | 2/2 completed | tester の stderr `Score = 393216` をパース |
| ahc001(batch・旧式) | 2/2 completed | 旧式 vis の裸整数出力をパース(score 0) |

## 3. 発見した非互換と修正

実アーカイブで初めて顕在化した非互換は 5 件。全て修正し、
回帰テストを追加した(`mise run check` 全緑)。

1. **タスクページ URL の slug 誤り**(`toolset/manager.rs`)
   - 症状: `tasks/a` を fetch して 404。実際のタスク slug は
     `<contest>_<label>`(= `problem_id`)。
   - 修正: `resolve_archive_urls` が `config.problem_id()` を使う。
   - 回帰: `prepare_discovers_archive_from_task_page` の fixture
     URL を `ahc999_a` に更新。

2. **tools crate が外側 Cargo workspace を誤検出**
   (`toolset/build.rs`)
   - 症状: install root が Cargo workspace 配下にあると
     `cargo build --release` が "current package believes it's in
     a workspace" で exit 101。公式マニフェストに `[workspace]`
     が無いため、データ dir が workspace 内なら実環境でも起き得る。
   - 修正: ビルド前に展開済み `Cargo.toml` へ空の `[workspace]`
     テーブルを追記し、クレートを独立 workspace root にする
     (ツールの意味論は不変)。

3. **ツール以外の zip が先にリンクされる**(同上)
   - 症状: ahc001 のタスクページはシステムテスト用 `seeds.zip`
     (1000 個の u64 seed のみ)を tools zip より先に掲載しており、
     最初の `.zip` を選ぶ旧実装は `seeds.zip` を取得して
     `UnrecognizedLayout` で失敗した。
   - 修正: discovery は非 windows リンクを**全て候補**として返し、
     `InvalidArchive`/`UnrecognizedLayout` の場合のみ次候補を試す
     (`prepare_candidate` に分離)。fetch/hash/build/probe の失敗は
     従来通り即時エラー。`--archive-url` 明示時は従来通り単一候補。
   - 回帰: `prepare_skips_non_tool_archive_candidates`(seeds.zip を
     先に置いたページで 2 件の failed レコード + tools 側到達を検証)。

4. **旧式 stdin 型 `gen` 非対応**(`evaluation/inputs.rs`)
   - 症状: ahc001 の `gen` は引数を取らず stdin から seed を読み
     `in/{:04}.txt` を cwd に書く。`gen <seeds> -d <dir>` では
     入力が生成されず `Error::Generation` になる(spike §8.4 の
     既知差分が実物で確認された)。
   - 修正: 現行 CLI で認識可能な入力が得られない場合、stdin 型
     (`stdin=seeds.txt`, `cwd=出力 dir`)へフォールバック。
     成果物は `in/` ネスト型として既存 `InputLayout::Nested` で吸収。
   - 回帰: `materialize_falls_back_to_stdin_gen`。

5. **旧式 `vis` の出力形式差**(`evaluation/score.rs`,
   `evaluation/runner.rs`)
   - 症状: ahc001 の `vis` は `Score = N` ではなく**裸の整数**を
     stdout に出し、`--no-vis` を付けると引数チェックで usage を
     出して終了(Score 行なし)になる。
   - 修正: (a) `parse_score_report` で、出力全体が単一整数の
     場合にスコアとして受理(複数行は従来通り diagnostics のみ)。
     (b) batch scorer で `vis` の初回試行がスコアを返さない
     場合、`--no-vis` 無しで 1 回だけ再試行。
   - 回帰: `bare_integer_output_parses_as_score`、
     `batch_run_retries_legacy_vis_without_no_vis`。

## 4. 残存する境界・既知の制約

- 公式ツールは TLE/MLE を計測・強制しない(仕様)。製品側の
  `JobLimits`(time/memory)が引き続き唯一の防御であり、今回は
  `--time-limit-ms 2000 --memory-limit-mb 1024` で実行した。
- 相対評価コンテスト(AHC016/069/074 型)はローカルでは絶対値のみ
  記録する設計のまま(spike #11 §4)。順位スコア・最高点比は
  ローカル計算不可。
- `Score = 0` と invalid の区別は引き続き「diagnostics 行の有無」
  に依存する近似。ahc001 型の旧式ツールは不正出力時に panic/非0
  終了するため `ToolError` 寄りに分類される(詳細は spike §9)。
- `_windows.zip` のビルド・Windows 対応は Phase 2(ADR-0006)のまま。
- ahc074 の `ahc074_b`(System Test タスクページ)にはツール zip が
  無く、`ahc074_a` のツールセットで評価する運用を確認した。
- ツールアーカイブ・ビルド成果物は git に含めない。再現は
  `heuristic toolset prepare --contest <slug> --problem <label>
  --score-direction <max|min> --score-kind absolute` で可能
  (リンク検出込み)。

## 5. 結論

公開ツールアーカイブ 3 世代分(2021 旧式 / 2026 現行 batch /
2026 interactive)で prepare → gen → solver → tester/vis →
スコア解析が完走することを実機で確認した。発見した 5 件の
非互換は全て修正済みで、`mise run check`(fmt + clippy + tests)
は全緑。

# RA2 リリース候補再検証記録(v2)

Issue #230。`docs/verification/ra2-release-candidate.md`(v1、
`release-0-3-0` @ `367e46b`)以降、RA2-6 収束作業(PR #293–#327、
#289)で解析経路に大きな変更(affine trip 検証、ac-spec 正規化修正、
unrolled scalar run、Choice discriminant 検証、由来 provenance 伝播)
が入ったため、最終候補 `release-0-4-0` HEAD で同一の受入検証を
やり直した記録。プロダクトコードの変更はない。

検証対象: `release-0-4-0` 先頭(`5b9fcff`、PR #327 マージ後)を
`cargo build --release --locked -p atcoder-cli` でビルドした `ac`。
正解データは `.tmp/ra2-eval/results/driver-327/*.json`(#289 収束時の
最終 driver 出力)。評価コーパスは `.tmp/ra2-eval/ws/<contest>/`
(cargo-compete 形式、`analysis/spec.json` 永続化済み)。実行環境:
macOS arm64、`AC_CHARON=.tmp/charon/charon`、実デーモン
(`ac daemon`、セッション永続化済み store)。

## 1. CLI/JSON 同一結果検証

`ac analyze source <id> --session <sess> --json` を実 CLI 経路
(デーモンジョブ)で実行し、`bounds` を driver-327 の `bounds` と
`(scope, cost_kind, domain, derivation, value)` の多重集合として比較。
あわせて `binding.status`・`io_summaries`/`io_assumptions` 件数も照合。

| 問題 | 区分 | CLI bounds | driver bounds | 一致 | binding (CLI/driver) | io_summ/仮定 |
|---|---|---|---|---|---|---|
| abc478_c | std C | 54 | 54 | **全件一致** | partial / partial | 18/1 = 18/1 |
| abc479_c | ext C(proconio) | 51 | 51 | **全件一致** | partial / partial | 17/2 = 17/2 |
| abc482_d | std D | 42 | 42 | **全件一致** | partial / partial | 14/1 = 14/1 |
| abc484_c | std C | 45 | 45 | **全件一致** | partial / partial | 15/1 = 15/1 |
| abc482_e | std E(追加) | 261 | 261 | **全件一致** | partial / partial | 87/2 = 87/2 |

- 全ジョブが job timeout(既定 300 s)内に `finished`。daemon 側
  `finished` までの時間は 0.50–0.51 s(キャッシュ温)。
- abc479_c の binding は driver-ext2 時点の `failed` から
  `partial` に改善しており(#301 collect 修正・#324 entry_call_span
  fallback 等)、CLI/driver で同一。
- TUI の SourceAnalysis 画面は `source.analyze.status` の同一
  `SourceAnalyzeReport` を `source_report_lines` で描画するため、
  上表の JSON 検証結果がそのまま TUI 表示内容に対応する
  (v1 §1 と同じデータ経路。TUI はインタラクティブ専用で
  ヘッドレス dump なし — 実機目視手順は v1 を参照)。

## 2. 包括ゲート

- `mise run validate:integration`(= fmt --check / clippy -D warnings /
  `cargo test --workspace`): **全 green**。ac crate 241 テスト他、
  全ワークスペース合格。

## 3. RA1 系スモーク(実コマンド)

| コマンド | 結果 |
|---|---|
| `ac doctor` | 正常(外部ツール検出・デーモン running) |
| `ac contest list`(実ネットワーク) | 正常(atcoder.jp のコンテスト一覧取得) |
| `ac problem get abc486_a` | 正常(問題メタ+文面) |
| `ac algorithm test --problem a`(abc486 workspace) | 正常(build ok、samples 2/2 PASS) |
| `ac analyze spec build/get abc478_c` | 正常(spec 再構築・表示、complete=true) |
| `ac analyze max solve --cost n` | 正常(変数無界で partial=仕様通り) |
| `ac analyze io generate` | 正常(skeleton 生成) |
| `ac daemon status` / `--no-wait` / `--status` / `--cancel` | 正常(run ライフサイクル面) |

## 4. 性能実測

| 条件 | 問題 | 結果までの時間 |
|---|---|---|
| release・llbc キャッシュ温 | abc478_c / abc479_c / abc482_d / abc484_c | CLI 全体 real 約 0.51–0.54 s |
| release・キャッシュ冷(ソース改変で digest 変更) | abc482_d | real 1.03 s、extraction 602 ms |
| release・キャッシュ温(大問) | abc482_e(261 bounds) | real 0.54 s |

- **デーモン応答性**: 解析 run 実行中に別プロセスから
  `ac daemon status` を発行し real 約 17–18 ms で即時応答。
  run 専用スレッド + watchdog 構成(#218)で IPC ハンドラを占有しない。
- **メモリ**: 新規デーモンで abc482_e 解析中の RSS を 100 ms 間隔で
  サンプリング。ベースライン約 11 MB → 解析中ピーク観測約
  **467 MB**、終了後も allocator 保持で約 467 MB に留まる。
  v1 計測(release-0-3-0、約 240–247 MB)の約 2 倍。RA2-6 の
  affine 式・origin 追跡・unrolled 展開の記録コストが主因と
  推定される。対話用途では実害はないが、同時複数解析や
  長時間常駐での RSS 増加には注意(既知制限へ記録)。

## 5. 既知の制限(v1 からの更新)

- **proconio(ext)の I/O binding**: `failed` → `partial` に改善
  (v1 時点の制限は概ね解消。残る opaque_reads は proconio 内部実装由来)。
- **データ依存ループ trip**: 収集要素数・非アフィン `while` ガード等、
  実行時にしか決まらない trip は `derivation: unknown` のまま。
  #289 収束記録の通り、これは健全な Unknown であり欠陥ではない
  (有用上界 24/40 件がこのクラス)。
- **debug ビルドのスタックオーバーフロー**: **解消済み**。
  `analyze_run` ワーカーに 64 MiB スタックを明示確保(c90391c、
  Issue #232 系)。v1 で指摘した条件付き GO のブロッカーは消滅。
- **i128 オーバーフロー**: v1 と同じ(極端な制約で飽和/unknown 化)。
- **TUI の網羅性**: v1 と同じ(bounds 全件スクロール表示のみ)。
- **`source.analyze.status` の `elapsed_ms`**: 終端後も単調増加
  (経過時間。表示上の注意のみ)。
- **解析メモリ**: §4 の通り 1 run あたり約 450 MB 強を観測。
  大規模問題・連続実行時のデーモン RSS に留意。

## 6. Go/No-Go 判定

**GO(v0.3.x 系の RA2 解析機能として妥当)。**

- 実 CLI 経路で std 3 問 + ext 1 問(+ 追加 1 問)が完走し、
  JSON BoundResult が driver-327 と**全件一致** — 受入条件の中核。
- `mise run validate:integration` 全緑、RA1 回帰スモークに破壊なし。
- 性能はリリースビルドで実用上問題なし(温 ~0.5 s / 冷 ~1 s)。
- v1 の唯一の実不具合(debug スタックオーバーフロー)は修正済み。
- 残る差分はメモリ使用量(約 2 倍)で、機能正しさには影響しない。
  継続監視事項として §5 に記録。

# RA2 リリース候補検証記録(v0.4.0 候補)

v0.4.0 リリース候補に向けた受入証拠の集約記録。対象は
`release-0-4-0` に PR #403(`391` @ `0e6a768`)と PR #404(`390`)を
載せた状態。AC-19 評価器・固定コーパスは #390 で `eval/` に
再現可能化した。

## 1. AC-19 厳密有用上界評価

固定コーパス 40 タスク(mapapt / paruma / mutekichi の参照解答、
`eval/refs.tsv` で SHA 固定)を driver-391b-phi で
全件再測定。`ac-eval summarize` による集計:

| 指標 | 値 |
|---|---|
| AC-19 strict 合格タスク | 17/40 |
| inclusive(lenient)合格タスク | 23/40 |
| **C/D 厳密ゲート** | **10/20(要求達成)** |
| C/D inclusive | 13/20 |
| io_bind | matched 35 / partial 5 |

健全性修正(#390 の未記録依存フォールバック撤去、#391 の
from_iter 契約健全化)で一時 9/20 へ低下したが、再帰代入セル
(dirty recurrence)の provenance を store 起源 may-set
(`AbsState::write_origins`)で復元する修正により `abc485_c` が
spec_corr=verified へ転じ、厳密ゲート 10/20 を回復した。
inclusive・io_bind に回帰なし。評価条件の緩和や閾値優先の
推測は行っていない。残る未達分は provenance 伝播の未カバー
経路(closure 式 span・未 bind の入力 read・opaque 命令)であり、
#390/#391 のフォローアップとして扱う。

再現: `eval/run.sh <results_dir>` → `ac-eval summarize`(PR #404)。
評価器側の健全性として、`ac-eval` の `eval_bound` に AC-19 偽陽性
負例テスト10件(span 不一致・partial 相関・unknown 導出・vacuous・
cost_component/termination 未解決・opaque/unmodeled touch・未検証
仮定・unknown 式+非有限上界)と陽性対照を `cargo test -p ac-eval`
で固定した(PR #406)。

## 2. S0 全経路(std-only 必須基準)

- コーパスの io binding は std 経路(mapapt)・proconio 経路
  (paruma)・mutekichi の 3 系統で matched 35 / partial 5。
  std-only を基準経路とし proconio を代替にしない構成を維持。
- `ac-binding` 契約テスト 27 件 + `ac-iogen` 編集テスト 15 件が
  `mise run check` で全緑(read_line/stdin variant、lines/split
  reader、buffer slice parse、proconio 行、token scanner、
  collect/map/for_each 各終端を網羅)。
- RA1 系スモーク(io generate skeleton、analyze spec/io/max)は
  `docs/verification/ra2-release-candidate-v2.md` §3 の手順を
  継続有効とする。

## 3. R5 意味保存回帰

- 改名・匿名式・直接出力・配列/stream の意味保存は
  `ac-iogen` の edit 負例テスト(borrow hazard、interleave、
  reordered consumption、whitespace token、inline output、
  loop-scoped definition 等 15 件)と `ac-binding` の消費順検証
  (`committed_non_repeat_position_still_mismatches`、
  `reordered_consumption_is_rejected` 等)で回帰担保。
- 生成経路の byte 一致・消費順/出力構造の垂直証拠は
  `docs/spikes/126-e5-io-generation.md` を正本とする。

## 4. 包括ゲート

- `mise run check`(fmt + clippy `-D warnings` + workspace tests):
  `391`・`390` 両ブランチで全緑。`validate:integration` は
  `check` と同一 semantics のため同結果で充足済み。

## 5. 既知の未解決事項

- C/D 厳密ゲート 10/20(§1)で要求を達成。provenance 伝播の残課題
  (closure 式 span・未 bind 入力 read・opaque 命令)は #390/#391 の
  フォローアップとして扱う。
- #392(release→main の revert-the-revert 内容欠落)は release PR
  merge 時の checklist として `docs/release.md` に記録済み。
  release→main merge はユーザー明示承認まで実施しない。

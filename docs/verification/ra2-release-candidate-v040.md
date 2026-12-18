# RA2 リリース候補検証記録(v0.4.0 候補)

v0.4.0 リリース候補に向けた受入証拠の集約記録。対象は
`release-0-4-0` に PR #403(`391` @ `0e6a768`)と PR #404(`390`)を
載せた状態。AC-19 評価器・固定コーパスは #390 で `eval/` に
再現可能化した。

## 1. AC-19 厳密有用上界評価

固定コーパス 40 タスク(mapapt / paruma / mutekichi の参照解答、
`eval/refs.tsv` で SHA 固定、`eval/corpus-map.txt` は io 経路を
明示列として保持)を全件再測定し、AC-19 準拠へ改訂した
`ac-eval summarize` で集計した(label `evidence-390`):

| 指標 | 値 |
|---|---|
| AC-19 strict 合格タスク | 17/40 |
| inclusive(lenient)合格タスク | 23/40 |
| **C/D 厳密ゲート** | **10/20(要求達成)** |
| C/D inclusive | 13/20 |
| io_bind | matched 35 / partial 5 |
| eval_complete / corpus_valid | true / true |

評価器はレビュー指摘(#390 comment-7362289477, comment-7363444052)
の全点を修正済み: spec 相関は全 `variables` キーの
`variable_spans` 完備と spec 適合 binding への span 一致を要求し
未束縛 read を区別、bind_status を適格性ゲートへ昇格、参照比較は
§12.3 の同一資源量・領域・保証で判定、C/D 判定は manifest 由来の
固定 40 問/20 問母集団で欠損・重複・未知を不合格として扱う。
さらに記号式パスは独立比較証拠 `eval/ref-verdicts.json`
(`(task, cost_kind, expr)` 完全一致、`verdict=useful|exceeded`)を
必須とし、hi > 1e15 の大有限値・欠落 endpoint は一律に証拠経路へ
送る(証拠なしの清浄式は `unverified`)。いずれも集計経路
(`summarize`)の契約テストで固定し、各反例が修正前の規則では
通過し得たことを確認した(負例: 証拠なし式・別 expr/別資源量の
証拠・exceeded 証拠・欠落 endpoint)。

C/D 合格 10 問の比較証拠(採用上界の記号式は `expr` 列、完全な式・
sha256・rationale は `eval/ref-verdicts.json` と集計 JSON の
`ref_evidence` に記録):

| task | 資源量 | 採用上界(概形) | 入力制約(domain) | 独立参照 | 比較結果 |
|---|---|---|---|---|---|
| abc477_c | iteration_count | sym 一次式の和(O(Q+\|S\|+\|T\|)) | Q≤2e5, \|S\|≤4e5, \|T\|≤10 | O(\|s\|·\|t\|+Q·log M) | useful: 一次上界は参照以下 |
| abc478_c | iteration_count | 計数変数+log2 項の和(O(N+log N)) | K<N≤2e5, 1≤A_i≤N | O(N+log N) | useful: 同位相 |
| abc479_c | iteration_count | 部分集合DP変数の一次式 | 1≤N≤20 | O(2^N·N) | useful: 同位相 |
| abc479_d | iteration_count | N,Q,L,R 由来一次式の和(O(N+Q)) | 2≤N,Q≤3e5 | O(N+Q log N) | useful: 参照より低位 |
| abc480_d | iteration_count | n,q,A,L,R 由来一次式の和(O(N+Q)) | N,Q≤1e5 | O(N+Q log N) | useful: 参照より低位 |
| abc481_c | iteration_count | q+クエリ文字列由来一次式(O(Q)) | Q≤2e5, \|s\|≤10 | O(Q) hashmap | useful: 同位相 |
| abc482_d | iteration_count | n 由来一次式(O(N)) | N≤2e5 | O(N) | useful: 同位相 |
| abc483_d | iteration_count | n 由来一次式(O(N)) | N≤2e5 | O(N) | useful: 同位相 |
| abc485_c | iteration_count | n,c 要素由来一次式(O(N)) | 2≤N≤3e5 | O(N) interval group | useful: 同位相 |
| abc486_d | iteration_count | n 由来一次式(O(N)) | N≤6000 | O(N^2) DP | useful: 参照より強い上界 |

健全性修正(#390 の未記録依存フォールバック撤去、#391 の
from_iter 契約健全化)と評価器厳格化で一時 9/20 へ低下したが、
ループ内で書き込まれる全メモリセル(再帰 dirty のみならず
write-only を含む)の provenance を store 起源 may-set
(`AbsState::write_origins`)で再アンカーする修正により
`abc478_c` が spec_corr=verified へ転じ、厳密ゲート 10/20 を
回復した。inclusive・io_bind に回帰なし。評価条件の緩和や
閾値優先の推測は行っていない。残る未達分は provenance 伝播の
未カバー経路(closure 式 span・未 bind の入力 read・opaque
命令・callee 内 sym 変数の arg 依存未記録)であり、#390/#391 の
フォローアップとして扱う。

再現: `eval/run.sh <results_dir>` →
`cargo run -p ac-eval -- summarize eval/corpus-map.txt <results_dir> <label>`。
`summarize` は manifest と同じディレクトリの `ref-verdicts.json`
を自動的に読み込む。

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
  `docs/spikes/evaluation/126-e5-io-generation.md` を正本とする。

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

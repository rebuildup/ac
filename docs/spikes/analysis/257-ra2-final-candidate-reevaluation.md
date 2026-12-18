# RA2 最終固定候補の再集計記録(Issue #257)

- 日付: 2026-12-01
- 関連: Issue #257、先行記録
  `docs/spikes/analysis/241-ra2-usefulness-criteria-and-saturation-audit.md`（正準
  評価基準）、`docs/spikes/analysis/243-ra2-fixed-candidate-reevaluation.md`
  （ff1ed9f での再集計）、
  `docs/spikes/analysis/256-ra2-soundness-usefulness-convergence.md`（#256 の
  反復課金・上界退化修正と独立参照比較）、要件表 AC-19
  （`docs/requirements/quality-acceptance.md`）、設計書
  `docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.2–12.4
- 対象候補: `release-0-3-0` @ `e58cb3c`（#256 マージ済み HEAD。
  #254 の llbc マニフェスト分離、#255 の tty 証跡ハーネスを含む）

本書は #256 で導入された修正（ライブラリ内部反復の `iters` 課金、
`degrade_unbounded_upper` による未証明上界の `unknown`/`lower_bound`
退化、`FnSummary` の suspect 伝播）が**マージ後の最終コミット**に
含まれる状態で、RA2 コーパス 40 問を再計測し、精緻化された AC-19
基準（独立参照比較・入力由来・適格仮定の要求、opaque-only 不計上、
vacuous 区間の消滅、`bytes_peak` 空間上界の未実装明示）で再集計した
証拠記録である。プロダクトコードへの変更はなく、実験は
`.tmp/ra2-eval/`（git 管理外）のスクラッチ領域で行った。

## 1. 方法と来歴（provenance）

### 1.1 計測ドライバと候補ワークツリー

- `.tmp/ra2-eval/driver-257/`：`driver-256` を複製し、Cargo.toml の
  path 依存 8 クレートを `../../wt-256/crates/*` から
  `../../wt-ra2eval2/crates/*` に差し替えたもの。`wt-ra2eval2` は
  `e58cb3c` の detached worktree（`git worktree add --detach` で作成、
  `git rev-parse HEAD` = `e58cb3c6973c…` で確認）。
- `cargo build --release` は警告 2 件（unused 変数・未使用依存）のみで
  成功。#256 で API 変更はなく、ドライバ側の修正は不要だった。
- 実行パイプラインは #202/#217/#243/#256 と同一：spec 再構成
  （`analysis/statement.html` + `spec.meta.json`）→ SourceSnapshot →
  Charon 抽出/lowering（`AC_CHARON=.tmp/charon/charon`）→
  `ac_binding::interpret_program` → `bind_trace` →
  `ac_resource::analyze_program`（デフォルト budget）。外側
  `timeout 300`、`XDG_STATE_HOME=/tmp/ac-ra2eval/state`（`.llbc`
  キャッシュ再利用、全 40 問 `from_cache=true`）、並列 4。
  実行スクリプト: `bin/run-257.sh`。
- 入力問題ディレクトリ・標本対応表は従来と同一
  （`.tmp/ra2-eval/ws/abc<NNN>/<letter>/`、`bin/corpus-map.txt`、
  abc477–486 の B/C/D/E 各 10 問 = 40 問）。
- 生データ: `.tmp/ra2-eval/results/driver-257/<id>.{json,log,time}`、
  集計: `analysis/summarize-257.py` → `analysis/summary-257.json`、
  詳細: `analysis/make-detail-257.py` → `detail-257.json`、
  独立参照比較: `analysis/ref-compare-257.py` →
  `analysis/ref-compare-257.md`（40 行。参照上界は #256 と同一の
  手導出表を再利用し、解析器出力を参照にしていない）。

### 1.2 driver-256 記録の来歴に関する注意（要精査）

比較対象の `results/driver-256/` は #256 ブランチ worktree
（`wt-256`、現在 HEAD = `db794fc`）に対して生成されたが、**保存済み
JSON の BoundResult には `assumptions` フィールドが一切含まれない**。
`ac-analysis::BoundResult.assumptions` は `skip_serializing_if =
"Vec::is_empty"` のため、これは「当時のバイナリが assumptions を
収集していなかった（= 計測時のコードが最終 #256 コミットより古い）」
ことを示す。実際、現在の `wt-256`（db794fc）で driver-256 を
再ビルドして再計測したところ（`results/driver-256b/`、検証用）、
全 40 問で BoundResult multiset（scope/cost_kind/derivation/
lower/upper）と binding status が driver-257 と**完全一致**した。
すなわち：

- 保存済み driver-256 結果は最終 #256 コードのものではないが、
  ゲート水準の結論（有用集合・binding・失敗分類）は最終コードで
  再現されることを driver-256b/driver-257 の一致で確認済み。
- 本記録の比較は「保存済み driver-256/driver-241 の集計値」対
  「driver-257」に加え、必要に応じて driver-256b（= db794fc 最終
  #256 ブランチ）を用いる。

### 1.3 適用した評価基準（精緻化 AC-19）

`docs/requirements/quality-acceptance.md` AC-19（e58cb3c 時点）と
#256 spike doc §4–6 の運用を機械適用する。評価対象は
`function <問題crate>::main` スコープの時間プロキシ
（`abstract_steps` / `iteration_count`）の BoundResult。

- **証明可能性**: `derivation` ∈ {`exact`, `upper_bound`, `interval`}。
- **未解決ギャップなし**: `unresolved` に `cost_component` /
  `termination` を含まない（`coverage`・`other` は許容し別記）。
- **非空虚**: `lower == upper == 0` の vacuous interval は計上しない。
  今回は main スコープで **0/40 問**を確認（§4）。
- **非自明**: 数値上界 ≤ 10^15、または `unknown` トークンを含まない
  非空の記号式。
- **opaque-only 不計上**: `unresolved`/`evidence` に opaque・
  unmodeled を含む BoundResult は計上しない（機械条件に追加。
  実際にはそのような BoundResult は全て `unknown`/`lower_bound`
  であり構造的に除外される。§4 参照）。
- **時間/空間分離**: `bytes_peak` は `lower_bound` のみで、空間上界は
  **未実装**として明示的に区別する（§5）。
- **適格仮定**: AC-19 は「適格な仮定」を要求する。BoundResult の
  `assumptions` は全件 `state=unverified` の
  `library_contract`/`pointer_width` 環境契約であり、検証済み仮定は
  **0 件**。機械条件（`useful_incl`）と厳密条件（`useful_ver` =
  機械条件 + `variables` 空 = spec 相関検証済み）の 2 系統を併記する。
  さらに「独立参照上界との比較」「入力由来の明示」は自動判定不能な
  ため、§6 の参照比較表で人手判定材料を提示する。

## 2. 結果サマリ

40/40 問が全段完走（抽出エラー 0、タイムアウト 0、resource 解析
最大 1418 ms）。binding は std 28/28 `partial`、ext 12/12 `failed`
（#243/#256 と同一）。不一致内訳も同一：`spec_tail_unconsumed` 26、
`trip_unverified` 4、`discriminant_unverified` 2。

| 問題 | I/O | binding | resource | 有用(機械) | 失敗分類(§12.4) |
|---|---|---|---|---|---|
| abc477_b | std | partial | 21ms | ○ | binding→inference |
| abc477_c | std | partial | 17ms | ○ | binding→inference |
| abc477_d | std | partial | 17ms | ✗ | binding→inference |
| abc477_e | std | partial | 63ms | ✗ | binding→inference |
| abc478_b | std | partial | 68ms | ○ | binding→inference |
| abc478_c | std | partial | 50ms | ○ | binding→inference |
| abc478_d | std | partial | 17ms | ✗ | binding→inference |
| abc478_e | ext | failed | 22ms | ✗ | binding+model |
| abc479_b | ext | failed | 3ms | ○ | binding+model |
| abc479_c | ext | failed | 5ms | ○ | binding+model |
| abc479_d | ext | failed | 12ms | ○ | binding+model |
| abc479_e | ext | failed | 32ms | ✗ | binding+model |
| abc480_b | std | partial | 29ms | ✗ | binding→inference |
| abc480_c | std | partial | 22ms | ✗ | binding→inference |
| abc480_d | std | partial | 311ms | ○ | binding→inference |
| abc480_e | ext | failed | 57ms | ✗ | binding+model |
| abc481_b | std | partial | 17ms | ○ | binding→inference |
| abc481_c | std | partial | 4ms | ○ | binding→inference |
| abc481_d | std | partial | 13ms | ✗ | binding→inference |
| abc481_e | ext | failed | 18ms | ✗ | binding+model |
| abc482_b | std | partial | 35ms | ✗ | binding→inference |
| abc482_c | std | partial | 14ms | ✗ | binding→inference |
| abc482_d | std | partial | 20ms | ○ | binding→inference |
| abc482_e | ext | failed | 81ms | ✗ | binding+model |
| abc483_b | std | partial | 9ms | ✗ | binding→inference |
| abc483_c | std | partial | 20ms | ✗ | binding→inference |
| abc483_d | std | partial | 1418ms | ○ | binding→inference |
| abc483_e | ext | failed | 79ms | ✗ | binding+model |
| abc484_b | std | partial | 3ms | ○ | binding→inference |
| abc484_c | std | partial | 150ms | ○ | binding→inference |
| abc484_d | ext | failed | 10ms | ✗ | binding+model |
| abc484_e | ext | failed | 48ms | ✗ | binding+model |
| abc485_b | std | partial | 13ms | ✗ | binding→inference |
| abc485_c | std | partial | 29ms | ○ | binding→inference |
| abc485_d | std | partial | 587ms | ✗ | binding→inference |
| abc485_e | std | partial | 12ms | ✗ | binding→inference |
| abc486_b | std | partial | 13ms | ○ | binding→inference |
| abc486_c | std | partial | 9ms | ✗ | binding→inference |
| abc486_d | std | partial | 45ms | ✗ | binding→inference |
| abc486_e | ext | failed | 13ms | ✗ | binding+model |

有用問題集合は #243/#256 と**完全に同一**
（477b, 477c, 478b, 478c, 479b, 479c, 479d, 480d, 481b, 481c,
482d, 483d, 484b, 484c, 485c, 486b）。退行 0、新規 0。
有用候補の数値上端点は driver-256b（db794fc 最終 #256 ブランチ）
との突合で**全件一致**を確認済み（§1.2）。

## 3. ゲート判定（§12.2 暫定基準 + 厳密読み）

| 集計 | 有用(機械条件) | 有用(spec 検証済み) |
|---|---|---|
| C/D 20 問 | **10/20 = 50%** | 0/20 |
| うち std 17 問 | 8/17 | 0/17 |
| うち ext 3 問 | 2/3 | 0/3 |
| 全 40 問 | 16/40 | 0/40 |

- **機械条件でのゲート判定: PASS を維持**（暫定基準 ≥50% ちょうど）。
  #217/#243/#256 と同数・同一問題集合。
- **厳密読み（spec 相関検証 + 適格仮定 + 独立参照比較を必須）:
  0/20 で未達**。有用候補は全件 `SymbolicBound.variables` に
  `sym*`/`it*` を持ち spec 相関未検証、`assumptions` は全件
  `state=unverified` の環境契約（`library_contract`）であり、
  数値上端点 ~5×10^20–2×10^22 は参照上界（~10^2–10^10）に対し
  数値的有意改善なし（§6）。AC-19 の「独立参照比較・入力由来・
  適格仮定」を全て満たす有用上界は **0 件**。
- opaque/unmodeled を含む BoundResult は `unresolved`/`evidence`
  上で 363 件観測されるが、その全てが `derivation=unknown` または
  `lower_bound` であり、有用候補に opaque-only の上界は存在しない
  （不計上規則は構造的に充足）。

## 4. vacuous 区間・退化・飽和の観測（#256 修正の最終確認）

- **main スコープの vacuous `interval [0,0]`（`abstract_steps` /
  `iteration_count`）: 0/40 問**。#243 時点の残存 3 件
  （abc479_b/c・abc484_b）は #256 の `iters` 課金で解消され、
  マージ後コードでも維持されている。
- 全スコープでは `iteration_count interval [0,0]` が 501 件残るが、
  全て `function <crate>::main` 以外のスコープ —— 自身の IR に
  ループを持たない補助関数（`put`/`new`/`en_delim` 等）と
  `main::call_once`/`call_mut` クロージャシム —— であり、
  #256 §2.3 の「正直なゼロ」の範囲内。main スコープの時間系で
  `derivation=unknown` は 54 件（非有用側の証明不能ループ等）。
- `degrade_unbounded_upper` の発動: 「upper bound dropped:
  unmodeled cost components or possible non-termination may exceed
  the model」の unresolved を持つ BoundResult がコーパス全体で
  **62 件**（#256 と同数。`_dfs_rec`/`min_max_monoid::*`/`sub` 等の
  補助スコープ）。有限だが根拠のない上界が残る経路は塞がれている。
- 数値飽和: 有用候補の数値上端点は ~4.4×10^20–2.0×10^22（i128 幅）。
  u64::MAX 級以上の数値上端点を持つ BoundResult は全スコープで
  673 件あるが、#256 §3 の監査どおり `endpoints` は i128 区間を
  そのまま運びオーバーフローは無限側へ拡張するため**真の上界を
  下回る方向にはならない**（過大評価のみ）。コードパスは
  db794fc..e58cb3c で不変（`git diff` で ac-resource/ac-analysis 等に
  差分なし）を確認済み。
- `bytes_peak`: 全 40 問 `derivation=lower_bound` のみ
  （lower 0–34、unresolved に「bytes-peak upper bound requires a
  pinned capacity/allocation model」の旨）。**空間上界は未実装で
  あることが報告形式上明示**されている（AC-19 充足）。

## 5. `bytes_peak`（空間軸）の扱い

§12.2/AC-19 の区別どおり、`bytes_peak` は時間軸の有用判定から除外し
別記する。全 40 問で `lower_bound` のみが出力され、空間の上界は
capacity/allocation モデル未ピン留めのため未実装。時間系 BoundResult
と混同しないことを集計スクリプト（`bytes_peak_bounds` 分離）と
本表で保証した。

## 6. 独立参照比較（`analysis/ref-compare-257.md`）

40 行の表（問題・io・binding・spec 主制約・main スコープ時間系
BoundResult・手導出参照上界・判定）を生成した。要点は #256 §5 と
同一：

- 有用候補 16 問は全て `variables` に `sym*`/`it*` を持ち、binding
  `partial`（std）/`failed`（ext）下で Spec 制約との相関は未検証。
  入力由来の明示（どの入力量に由来するか）も binding 未完のため
  検証不能。
- 数値比較: 有用候補の数値上端点は全件 ~4.4×10^20–2.0×10^22 で、
  参照上界（~10^2–10^10、abc486_d の O(N²) で ~3.6×10^7 が最大）
  に対する数値的有意改善は**どの問題でもない**。有用性は
  「構造的有用性」（入力記号へのパラメトリック上界）のみ。
- 非有用側は main スコープで `unknown`（`cost_component`/
  `termination` unresolved 付き）であり、「有限だが根拠のない上界」
  は退化修正により残っていない。

## 7. S0 / R5 ゲート判定

- **S0**（std のみの解答に対し 生成→入力結合→記号式導出→制約最大化
  が一連で成立）: 本ドライバは binding→resource までを計測し、
  制約最大化（ac-max）は対象外。std 28/28 が `partial` binding で
  記号上界まで到達する一方、binding 不一致
  （`spec_tail_unconsumed` 26、`trip_unverified` 4、
  `discriminant_unverified` 2）が残り、入出力スキーマの完全な照合は
  未達。**判定: S0 は部分的成立に留まり、現状ではゲート未達**
  （#256 §7 と同一）。
- **R5**（名前に依存しない意味的結合）: binding はスパーン/ルール
  証拠ベースで名前非依存だが、被覆は partial であり A/B/C 同一
  スキーマ照合の完全な受入は未達。**判定: R5 基本経路は部分的、
  未達項目は binding 被覆**（#256 と同一）。
- なお #255 でマージされた tty 証跡ハーネス（解析キャンセル・通常
  競技操作への非干渉の実 TTY 検証）は本ドライバの計測経路外であり、
  AC-19 の TUI/CLI/JSON 整合・非干渉要件の証拠は #255 側の記録を
  参照されたい。

## 8. 失敗分類（§12.4）

| 分類 | 問数 | 該当 |
|---|---|---|
| 抽出/frontend | 0 | — |
| inference/optimization | 0 | —（resource 最大 1418 ms、タイムアウト 0） |
| binding→inference | 28 | std 全問 |
| binding+model | 12 | ext 全問（proconio 等 opaque I/O） |

#243/#256 と同一。構造的限界（binding 被覆未完のため spec 相関
検証が原理的に不能）は変わっていない。

## 9. 既知の限界

- 「有用(機械)」は正準基準の機械適用 + opaque 不計上であり、
  spec 相関未検証の記号式を含む。厳密読み（独立参照比較・入力
  由来・適格=検証済み仮定を全て要求）では **0/20**。
- `assumptions` は報告形式上開示されるようになったが、全件
  `state=unverified` であり「適格な仮定」の要件を満たさない。
  仮定の検証（discharge）機構の運用は今後の課題。
- driver-256 の保存済み結果は最終 #256 コードより古いバイナリの
  産物（§1.2）。結論は driver-256b/driver-257 の一致で裏付けたが、
  過去スパイク記録の生データ来歴として留意されたい。
- 参照上界は手導出であり真の最小計算量ではない。`.llbc` キャッシュ
  の問題ごと独立キー・重複排除なし（約 1.1 GB）は継続の指摘。
- CLI `ac analyze source` 経路の end-to-end、TUI/JSON 同一結果、
  参照解の正しさ（AC 判定）は本評価の範囲外。

## 10. 結論（ドラフト）

**RA2 有用性ゲート（§12.2 P2 暫定基準）は機械条件で PASS を維持**:
C/D 10/20 = 50%、問題集合は #217/#243/#256 と同一、退行 0。
#256 の健全性修正（vacuous `iteration_count` 3→0、未証明上界の
`unknown` 退化 62 件発動、`FnSummary` suspect 伝播）はマージ後
最終コミット `e58cb3c` で確認され、BoundResult multiset は
#256 ブランチ最終形（db794fc）と 40/40 完全一致した。
一方、精緻化 AC-19 の厳密読み —— 独立参照比較・入力由来・適格な
（検証済み）仮定 —— を要求すると有用上界は **0/20** であり、
ボトルネックは #256 §8 の構造的限界（binding 被覆未完による
spec 相関検証不能）に変わりない。機械条件 PASS・厳密条件未達
という状態を、再候補化レビューの証拠として提示する。

## 11. 再現方法

```sh
# ドライバ（スクラッチ、git 管理外）
cd /Users/rebui/work/ac
git worktree add .tmp/wt-ra2eval2 --detach e58cb3c
cp -r .tmp/ra2-eval/driver-256 .tmp/ra2-eval/driver-257
# driver-257/Cargo.toml の path を ../../wt-ra2eval2/crates/* に変更
cd .tmp/ra2-eval/driver-257 && cargo build --release

# 全 40 問（bin/run-257.sh、corpus-map.txt を走査、timeout 300、並列 4）
AC_CHARON=/Users/rebui/work/ac/.tmp/charon/charon \
XDG_STATE_HOME=/tmp/ac-ra2eval/state XDG_RUNTIME_DIR=/tmp/ac-ra2eval/run \
  bash .tmp/ra2-eval/bin/run-257.sh

# 集計・参照比較
python3 .tmp/ra2-eval/analysis/summarize-257.py     # -> summary-257.json
python3 .tmp/ra2-eval/analysis/make-detail-257.py   # -> detail-257.json
python3 .tmp/ra2-eval/analysis/ref-compare-257.py   # -> ref-compare-257.md
```

- ドライバ: `.tmp/ra2-eval/driver-257/`、ワークツリー
  `.tmp/wt-ra2eval2` @ `e58cb3c`。
- 生データ: `.tmp/ra2-eval/results/driver-257/*.json|.log|.time`。
- 比較用: `results/driver-256b/`（db794fc 最終 #256 ブランチでの
  再計測）、`analysis/summary-241.json` / `summary-256.json`。

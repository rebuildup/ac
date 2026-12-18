# RA2 固定候補の再集計記録（Issue #243）

- 日付: 2026-12-13
- 関連: Issue #243（再候補化検証）、PR #246 / Issue #241（飽和監査修正 +
  有用性評価基準の正準化）、先行記録
  `docs/spikes/analysis/217-ra2-5b-reevaluation.md`（driver-ext2/flags3 計測）、
  `docs/spikes/analysis/241-ra2-usefulness-criteria-and-saturation-audit.md`
  （本記録が適用する正準基準）、設計書
  `docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.2–12.4
- 対象候補: `release-0-3-0` @ `ff1ed9f`（PR #246 = #241 マージ済み HEAD。
  #232 のスタック修正・#230 検証記録を含む）

本書は #241 で導入された飽和修正（`AbsState::join` の hull-join、
`eval_sum_interval` の wrap ガード、`neg_range`/`checked_neg`、
`mul_ext` の無限端点毒入れ）と `SymbolicBound.variables` を含む
固定候補で、RA2 コーパス 40 問の静的リソース解析を再計測した
証拠記録である。プロダクトコードへの変更はなく、実験は
`.tmp/ra2-eval/`（git 管理外）のスクラッチ領域で行った。

## 1. 方法と来歴（provenance）

### 1.1 計測ドライバ

- `.tmp/ra2-eval/driver-241/`：`driver-ext2` を複製し、Cargo.toml の
  path 依存 8 クレートを `../../wt-ext2/crates/*` から
  `../../wt-ra2eval/crates/*` に差し替えたもの。`wt-ra2eval` は
  `ff1ed9f` の detached worktree（`git rev-parse HEAD` で確認）。
- `cargo build --release` は警告のみで成功。#241 による API 変更で
  ドライバ側の修正は不要だった（`SymbolicBound.variables` は serde
  追加フィールドで、既存の直列化コードと後方互換）。
- 実行パイプラインは #202/#217 と同一：spec 再構成
  （`analysis/statement.html` + `spec.meta.json`）→ SourceSnapshot →
  Charon 抽出/lowering（`AC_CHARON=.tmp/charon/charon`、charon
  0.1.331）→ `ac_binding::interpret_program` → `bind_trace` →
  `ac_resource::analyze_program`。`AC_RESOURCE_UNLIMITED` は未設定で
  デフォルト budget が有効。外側 `timeout 300`、
  `XDG_STATE_HOME=/tmp/ac-ra2eval/state`（`.llbc` キャッシュ約 1.1 GB
  を再利用、全 40 問 `from_cache=true`）、並列 4。
- 入力問題ディレクトリは #202 と同一の組み立て済みワークスペース
  `.tmp/ra2-eval/ws/abc<NNN>/<letter>/`（snapshot_digest が driver-ext2
  計測時と一致することをスポット確認）。標本・対応表は
  `bin/corpus-map.txt`（abc477–486、B/C/D/E 各 10 問 = 40 問）で
  #217 と同一。B 10 問も今回 driver-241 で再計測したため、
  #217 の「B は flags3 由来」という出所混在は解消された。
- 生データ: `.tmp/ra2-eval/results/driver-241/<id>.json|.log|.time`、
  集計: `analysis/summarize-241.py` → `analysis/summary-241.json`、
  詳細ダンプ: `analysis/detail-241.txt`。

### 1.2 適用した評価基準（#241 正準基準）

評価対象は `function <問題crate>::main` スコープの時間プロキシ
（`abstract_steps` / `iteration_count`）の BoundResult。以下を
すべて満たすものを「有用」と分類する（241 spike doc §2 の機械適用）。

- **証明可能性**: `derivation` ∈ {`exact`, `upper_bound`, `interval`}。
  `unknown`・`lower_bound`・Empirical/estimate のみは数えない。
- **未解決ギャップなし**: `unresolved` の kind が
  `cost_component` / `termination` を含まない（`coverage`・`other` は
  許容し別記）。
- **非空虚**: `lower == upper == 0` の vacuous interval は除外
  （241 doc §2.5）。
- **非自明な値**: 数値上界 ≤ 10^15、**または** `unknown` トークンを
  含まない非空の記号式（217 §1.2 の字義 OR 解釈を継承しつつ、
  vacuous 除外を追加）。
- **時間/空間の分離**: `bytes_peak` は `lower_bound` のみが意味を
  持つ量として有用判定から除外し別記する（241 doc §2.4）。
- **spec 相関の来歴**: `SymbolicBound.variables` が非空の式は
  `sym*`/`it*`/`arg*` 等のプログラム由来不透明シンボルに依存し、
  binding `partial`/`failed` 下では Spec 制約との相関が未検証。
  本記録では 2 系統の数値を併記する：
  - **有用(機械条件)**: 上記を満たすもの（217 の字義解釈 + vacuous
    除外に相当）。
  - **有用(spec 検証済み)**: 機械条件を満たし、かつ `variables` が
    空（解析器生成シンボルに依存しない）のもの。

数値優先の解釈（241 doc §2.2）について：今回の有用候補は全て
記号値域を全域とみなす保守評価で数値上界が ~5.5×10^18〜2×10^22
（u64::MAX 飽和を含む）に達し、仕様から導ける自明な参照上界
（例: 入力サイズに対する二次の自明上限）に対する数値的有意改善は
**どの問題でも確認できなかった**。したがって数値のみでの有用判定は
0 件であり、有用性は全て「構造的な有用性」（入力記号に対する
パラメトリック上界 `max(0, symN)` 和・`sum(it0, …)` 形）に依存する。
これは 217 §3 の構造と同じであり、#241 の数値優先規則の下でも
「構造的有用性」は独立した判定軸として残ると解釈した。解釈の
確定は設計側の判断事項として §9 に残す。

## 2. 結果サマリ

40/40 問が全段完走（抽出エラー 0、タイムアウト 0、resource 解析
最大 745 ms）。binding は std 28/28 `partial`、ext 12/12 `failed`
（#217 と同一。#241 は binding 経路を変更していない）。

| 問題 | I/O | binding | resource | 有用(機械) | 有用(旧・字義) | 失敗分類(§12.4) |
|---|---|---|---|---|---|---|
| abc477_b | std | partial | 10ms | ○ | ○ | binding→inference |
| abc477_c | std | partial | 8ms | ○ | ○ | binding→inference |
| abc477_d | std | partial | 7ms | ✗ | ✗ | binding→inference |
| abc477_e | std | partial | 73ms | ✗ | ✗ | binding→inference |
| abc478_b | std | partial | 19ms | ○ | ○ | binding→inference |
| abc478_c | std | partial | 16ms | ○ | ○ | binding→inference |
| abc478_d | std | partial | 5ms | ✗ | ✗ | binding→inference |
| abc478_e | ext | failed | 8ms | ✗ | ✗ | binding+model |
| abc479_b | ext | failed | 1ms | ○★ | ✗ | binding+model |
| abc479_c | ext | failed | 1ms | ○ | ○ | binding+model |
| abc479_d | ext | failed | 4ms | ○ | ○ | binding+model |
| abc479_e | ext | failed | 10ms | ✗ | ✗ | binding+model |
| abc480_b | std | partial | 8ms | ✗ | ✗ | binding→inference |
| abc480_c | std | partial | 7ms | ✗ | ✗ | binding→inference |
| abc480_d | std | partial | 183ms | ○ | ○ | binding→inference |
| abc480_e | ext | failed | 26ms | ✗ | ✗ | binding+model |
| abc481_b | std | partial | 15ms | ○ | ○ | binding→inference |
| abc481_c | std | partial | 7ms | ○ | ○ | binding→inference |
| abc481_d | std | partial | 4ms | ✗ | ✗ | binding→inference |
| abc481_e | ext | failed | 7ms | ✗ | ✗ | binding+model |
| abc482_b | std | partial | 14ms | ✗ | ✗ | binding→inference |
| abc482_c | std | partial | 6ms | ✗ | ✗ | binding→inference |
| abc482_d | std | partial | 7ms | ○ | ○ | binding→inference |
| abc482_e | ext | failed | 35ms | ✗ | ✗ | binding+model |
| abc483_b | std | partial | 10ms | ✗ | ✗ | binding→inference |
| abc483_c | std | partial | 14ms | ✗ | ✗ | binding→inference |
| abc483_d | std | partial | 745ms | ○ | ○ | binding→inference |
| abc483_e | ext | failed | 34ms | ✗ | ✗ | binding+model |
| abc484_b | std | partial | 1ms | ○ | ○ | binding→inference |
| abc484_c | std | partial | 54ms | ○ | ○ | binding→inference |
| abc484_d | ext | failed | 5ms | ✗ | ✗ | binding+model |
| abc484_e | ext | failed | 33ms | ✗ | ✗ | binding+model |
| abc485_b | std | partial | 3ms | ✗ | ✗ | binding→inference |
| abc485_c | std | partial | 12ms | ○ | ○ | binding→inference |
| abc485_d | std | partial | 292ms | ✗ | ✗ | binding→inference |
| abc485_e | std | partial | 4ms | ✗ | ✗ | binding→inference |
| abc486_b | std | partial | 3ms | ○ | ○ | binding→inference |
| abc486_c | std | partial | 5ms | ✗ | ✗ | binding→inference |
| abc486_d | std | partial | 17ms | ✗ | ✗ | binding→inference |
| abc486_e | ext | failed | 6ms | ✗ | ✗ | binding+model |

「有用(旧・字義)」は #217 公開値（B は driver-flags3、C/D/E は
driver-ext2 の結果に同一の機械条件を再適用したもの）。★ は
今回新たに有用化した問題。**差分は abc479_b の 1 件のみ**
（ext/proconio 系で、#241 修正後に main の `abstract_steps` が
清浄な `interval` + 記号式を返すようになった）。有用集合の
退行は 0 件。

## 3. ゲート判定（§12.2 P2：C/D 有用な自動上界 ≥50%、std I/O 別集計）

| 集計 | 有用(機械条件) | 有用(spec 検証済み) |
|---|---|---|
| C/D 20 問 | **10/20 = 50%** | 0/20 |
| うち std 17 問 | 8/17 | 0/17 |
| うち ext 3 問 | 2/3 | 0/3 |
| 全 40 問 | 16/40 | 0/40 |

- **機械条件でのゲート判定: PASS（暫定基準ちょうど充足）**。
  #217 の 10/20 = 50% と同数・同一問題集合
  （477c, 478c, 479c, 479d, 480d, 481c, 482d, 483d, 484c, 485c）。
  C 内訳 6/10、D 内訳 4/10。
- **spec 相関検証を必須とする解釈では 0/20 で FAIL**。
  有用判定に寄与した BoundResult は**全て** `variables` に
  `sym*`/`it*` シンボルを持ち、binding `partial`（std）または
  `failed`（ext）下で Spec 制約との相関が未検証である
  （241 doc §2.6 の「仕様相関未検証」ラベルに全件該当）。
  数値上界も全件 ~10^18–10^22 の保守飽和値で、参照上界に対する
  数値的改善は皆無。この留保は #217 §3.2/§8 と同種だが、
  #241 で `variables` メタデータが整備されたため今回は
  機械的に全件ラベル付けできた。
- 判定の提案: §12.2 の暫定ゲートは「有用な自動上界」の
  運用基準であり、#217 で確立した字義解釈（記号清浄な
  パラメトリック上界を含む）を継続する限り **PASS**。
  ただし「Spec 制約と対応付いた検証可能な上界」を要求する
  より厳しい水準では未達であり、再候補化レビューでは
  この 2 系統の数値を併記して判断されたい（§9）。

## 4. vacuous interval / 飽和の観測（#241 修正の効果検証）

- `iteration_count` の `lo == hi == 0` vacuous interval は
  修正後も **3 問で残存**: abc479_b・abc479_c・abc484_b
  （#241 で原因候補とされた `mul_ext` の `point(0)` 潰れとは
  別経路、または未カバーの変種で生成されている可能性）。
  いずれも同問題の `abstract_steps` が非 vacuous で有用条件を
  満たすため、有用判定への影響はない。`iteration_count`
  指標自体のコーパス全体での妥当性は引き続き未検証
  （#217 §9 と同じ留保）。
- 数値上界の飽和: 有用候補の `upper` は 5.5×10^18〜
  1.97×10^22、うち 5 件が u64::MAX−1/ちょうど u64::MAX
  （479d, 481b, 481c, 482d, 484c の `iteration_count` 等）。
  記号値域未絞り込みによる保守評価であり非健全方向ではないが、
  「数値として意味のある上界」は依然未成立。
- `bytes_peak` は全 40 問 `derivation=lower_bound` のみ
  （lower 0–34）。空間の上界は未モデルで、時間と混ぜていない。
- 健全性スポットチェック: 有用候補に `cost_component`/
  `termination` unresolved はなく、`coverage`/`other` のみ残る。
  過小方向（非健全）の疑いは観測されなかった。

## 5. 失敗分類（§12.4）と残差分

| 分類 | 問数 | 該当 |
|---|---|---|
| 抽出/frontend | 0 | —（40/40 完走、charon キャッシュヒット） |
| inference/optimization（非停止・爆発） | 0 | —（タイムアウト 0、resource 最大 745 ms） |
| binding→inference | 28 | std 全問（binding `partial`、main 上界は記号清浄なパラメトリック形で出る/出ないが半々） |
| binding+model | 12 | ext 全問（proconio 等 opaque I/O で entry trace 不成立、既知範囲） |

非有用側 C/D 10 問（477d, 478d, 480c, 481d, 482c, 483c, 484d,
485d, 486c, 486d）の失敗パターンは #217 §5 と同一：
証明不能ループ（`while let Some(..) = pop()` 系、rev/アダプタ、
入れ子 O(n²)、BTreeMap range クエリ）を含む main で
`cost_component` + `termination` unresolved が残る。#241 の
飽和修正はこの構造的限界を変えていない（ゲート集合も不変）。
abc479_b の有用化は ext 経路で `interval` + 清浄記号式が
新たに出たもので、#241 の range/state 修正が寄与した可能性が
あるが、単一症例のため因果は未確定。

## 6. 段階別時間

ウォーム `.llbc` キャッシュ下の実測（`analysis/summary-241.json`）:

| 段階 | min | 中央値 | max |
|---|---|---|---|
| extraction（Charon+lowering） | 52 ms | 81 ms | 996 ms |
| resource（`analyze_program`） | 1 ms | 8 ms | 745 ms |
| 問題あたり wall（外側 timeout 内） | 0.10 s | 0.14 s | 1.27 s |

#217 ext2（resource 最大 521 ms）と同水準〜微増。タイムアウト・
budget 劣化発動は 0 件。メモリの再実測は未実施（#217 v3 の
代表 3 問 143–294 MB が最新の実測値）。

## 7. 既知の限界

- 「有用」の機械条件は #217 §1.2 字義解釈 + vacuous 除外の
  運用基準であり、spec 相関未検証の記号式を含む。有用(機械)
  16/40・C/D 10/20 と、有用(spec 検証済み) 0/40・0/20 の
  2 系統を併記した。ゲートの最終解釈は設計側の判断事項。
- 数値優先のみで評価すると有用 0 件（全候補の数値上界が
  ~10^18–10^22 の保守飽和値）。構造的有用性への依存度が
  100% である点は #217 から変わらない。
- ext/proconio 経路の binding `failed` は設計上 S0 必須経路
  ではないが、479b/c/d の有用上界も Spec 相関未検証のまま。
- `iteration_count` の vacuous interval=0 が 3 問で残存し、
  同指標のコーパス全体での妥当性は未検証。
- 参照解の正しさ（AC 判定）、CLI `ac analyze source` 経路の
  end-to-end、TUI/JSON 同一結果は本評価の範囲外（#230 記録を参照）。
- `.llbc` キャッシュは問題ごとの独立キーで重複排除なし
  （約 1.1 GB）の指摘は継続。

## 8. 結論

**RA2 有用性ゲート（§12.2 P2 暫定基準）は機械条件で PASS を維持**:
C/D 10/20 = 50%、問題集合は #217 と同一、退行 0、新規有用化は
abc479_b の 1 件。#241 の飽和修正により過小方向の疑いは
排除され、vacuous interval の残存は判定に影響しない形で確認
された。一方で、正準基準（241 doc §2.6）を厳密に適用すると
有用上界は全件 spec 相関未検証であり、検証済み水準では
0/20 である。この 2 系統の数値を再候補化レビューの証拠として
提示する。機械条件 PASS・spec 検証済み未達という状態は
#217 時点と実質同じであり、#241 は健全性（飽和・来歴
メタデータ）を改善したが有用カバレッジ自体は拡大しなかった、
というのが正直な評価である。

## 9. 再現方法

```sh
# ドライバ（スクラッチ、git 管理外）
cp -r .tmp/ra2-eval/driver-ext2 .tmp/ra2-eval/driver-241
# driver-241/Cargo.toml の path を ../../wt-ra2eval/crates/* に変更
cd .tmp/ra2-eval/driver-241 && cargo build --release

# 全 40 問（bin/run-241.sh、corpus-map.txt を走査）
AC_CHARON=.tmp/charon/charon XDG_STATE_HOME=/tmp/ac-ra2eval/state \
  XDG_RUNTIME_DIR=/tmp/ac-ra2eval/run \
  bash .tmp/ra2-eval/bin/run-241.sh   # 各問 timeout 300、並列 4

# 集計
python3 .tmp/ra2-eval/analysis/summarize-241.py
# → analysis/summary-241.json + 標準出力テーブル
```

- ドライバ: `.tmp/ra2-eval/driver-241/`、ワークツリー
  `.tmp/wt-ra2eval` @ `ff1ed9f`。
- 生データ: `.tmp/ra2-eval/results/driver-241/*.json|.log|.time`。
- 集計スクリプト・結果: `.tmp/ra2-eval/analysis/summarize-241.py`、
  `summary-241.json`、`detail-241.txt`。

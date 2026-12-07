# RA2 健全性・有用性収束の検査と再集計（Issue #256）

- 日付: 2026-12-14
- 関連: Issue #256、先行記録
  `docs/spikes/analysis/241-ra2-usefulness-criteria-and-saturation-audit.md`（正準
  評価基準・#241 飽和修正）、
  `docs/spikes/analysis/243-ra2-fixed-candidate-reevaluation.md`（ff1ed9f での
  再集計）、設計書
  `docs/requirements/static-resource-analysis-design-v0.2.1.md`
  §12.2–12.4、ADR-0012 D-2/D-3
- 対象コード: `256` ブランチの作業ツリー（`crates/ac-resource` への
  修正を含む。計測時点の diff は §2 に記す）

本書は #256 の要求 —— vacuous `iteration_count` 区間 `[0,0]` の根本
原因特定と修正、保証できない上界の Unknown/非有限への退化、独立参照
比較による有用性再集計、`bytes_peak` 空間上界の未実装明示、S0/R5
ゲート判定 —— の証拠記録である。評価パイプライン・母集団・判定基準は
#243 と同一で、後付けの変更はない。

## 1. 方法と来歴

- ドライバ: `.tmp/ra2-eval/driver-256/`（`driver-241` を複製し、path
  依存を `../../wt-256/crates/*` に差し替え）。`wt-256` は `256`
  ブランチの worktree。`cargo build --release` 成功（警告のみ）。
- 実行: `bin/run-256.sh`（#243 と同一パイプライン、`timeout 300`、
  並列 4、`.llbc` キャッシュ再利用）。生データ:
  `.tmp/ra2-eval/results/driver-256/<id>.{json,log,time}`。
- 集計: `analysis/summarize-256.py`（`summarize-241.py` の RES/OUT を
  driver-256 に差し替えた複製）→ `analysis/summary-256.json`。
- 独立参照比較: `analysis/ref-compare-256.py` →
  `analysis/ref-compare-256.md`（40 行の表）。参照上界は各問題の
  ソースと `analysis/spec-bounds-256.json`（spec.json の制約を機械
  抽出した変数範囲）から**手導出**したもので、解析器の出力を参照に
  していない。
- 40/40 問が全段完走（抽出エラー 0、タイムアウト 0）。binding は
  std 28/28 `partial`、ext 12/12 `failed`（#243 と同一）。

## 2. vacuous `iteration_count` 区間 `[0,0]` の根本原因と修正

### 2.1 原因の特定

#243 で残存が確認された vacuous 区間（abc479_b/c・abc484_b の
`function <crate>::main` スコープ）は、**ライブラリ内部の反復が
`state.iters` に一度も加算されていなかった**ことが原因である。

- `state.iters`（反復数アキュムレータ）は `loopbound` が IR 上の
  ループ命令だけを見て加算する。消費系 `Iterator` アダプタ
  （`collect`/`sum`/`fold`/`powerset().filter_map().max()` 等）の
  駆動ループ、長さ比例 std 呼出（`sort`/`parse`/`to_vec` 等）、
  ペイロード teardown（`mem::drop`/clone/convert）、コンテナ要素
  パス（`insert`/`remove`/`retain`/`clear`/`vec![x; n]`）、および
  `Option`/`Result`/`Fn*` シム経由の隠れコールバックは、いずれも
  **外部呼出 1 命令として `steps` にのみ課金**され、`iters` には
  課金されなかった。
- 反例プログラム（テスト `untracked_consuming_adapter_and_iter_
  sources_are_modeled`）で確認: 未追跡レシーバへの
  `Iterator::collect` で `steps` は記号的残量課金を持つのに
  `iters` は `Const(0)` のまま → 報告が vacuous `interval [0,0]`。
- したがって #241 の `mul_ext` 修正（点積の `point(0)` 潰れ）とは
  **別経路**であり、abc479_b/c は `powerset`/`dedup_with_count`/
  `filter_map`/`max` 鎖、abc484_b はカスタム `Scanner::collect`
  （`(0..n).map(...)`）という iterator 主体のプログラムでのみ顕在化
  していた。IR ループを持つ関数では `loopbound` が正しく加算するため
  潜伏していた。

### 2.2 修正内容（`crates/ac-resource`）

隠れ反復を `iters` に課金する経路を追加した。健全性の根拠は一つの
規則に統一している：**ピン留め契約が要素あたり `per_element` ステッ
プを上限とする隠れ仕事では、反復数 ≤ ステップ数**（各反復は最低 1
ステップを実行する）なので、ステップ課金式をそのまま `iters` にも
課金すれば上界は健全である。

| 箇所 | 変更 |
|---|---|
| `state.rs` | `AbsState::charge_iters(SExpr)` を追加（`cap_expr` 経由で `iters` に加算） |
| `library.rs` `consuming_adapter_value` | `iters += cost + rem + 1`（`cost=16·rem` は要素あたり最大、`rem` は `next` 駆動、`+1` は終端 `None`）。クロージャの内部反復は要素あたり `ADAPTER_PER_ELEMENT_STEPS` を上限とするピン留め契約の下で有界 |
| `library.rs` `charge_length_call` | `iters += per_element·len`（`len` は常に fresh `usize`、下端 0 で下界安全） |
| `library.rs` `charge_payload_call` | `iters += per_element·len_expr`（ネストした drop glue・`Clone`/`From` impl 内部反復を同じピン定数で上限） |
| `library.rs` `charge_elem_pass`（新設）+ `container_visit_expr` | `insert`/`remove`/`retain`/`clear`/`vec![elem;n]` の内部 O(len) パスを `per_element·visit` ステップ＋同式の `iters` で課金。`visit` は `AllocRef::Direct` の追跡 `len_expr`、member/未追跡は fresh `usize` |
| `library.rs` `callback_apply` / `fn_shim_apply` | 隠れクロージャの内部反復を `CALLBACK_STEPS`(=16) で課金 |

あわせて**下界の健全性**を修正した。要素あたり*最大*の契約課金は
モデル化した最小値（自明なクロージャは 0 反復）に到達不能なので、
これらの経路では `cost_lower_suspect` を立てて報告層で下界を落とす
（従来は早期終了アダプタのみ個別リーフ判定していたが、全消費アダプ
タ・ペイロード・コンテナパス・コールバックに一般化し、
`is_early_exit_iter_leaf` は不要になったため削除）。さらに
`FnSummary` に `cost_lower_suspect` を追加し、`exec_direct_call`
のサマリ合成で伝播するようにした —— 従来は callee の suspect が
サマリ境界で失われ、caller が到達不能な下界を保持しうる潜在的な
非健全経路だった（本修正で顕在化しうるため同時に塞いだ）。

`report.rs` には `degrade_unbounded_upper` を追加：`unknown_cost`
または `may_diverge` が立つ関数で数値上端点が残っている場合、
モデル化式を超えうる隠れ仕事が存在するため上端点を落とし、
`lower_bound`（下端点あり）または `unknown` に退化させ、
`UnresolvedKind::Other` で理由を記録する。`cost_result` と
`aggregate_cardinality_results` の両経路に適用。

回帰テスト（`tests/contract.rs`）: 未追跡 `collect` の
`iteration_count` が記号的かつ非 vacuous であること、早期終了系
（`find`）で上下界が適切に退化することを追加。

### 2.3 修正後の観測

- `function <crate>::main` スコープの vacuous `iteration_count`
  `[0,0]` は **40/40 問で 0 件**（#243 時点は 3 件:
  abc479_b/c・abc484_b）。
- abc479_b main: `interval [0,0]` → `upper_bound hi≈4.6×10^20`,
  式 `8*sym0 + (16*max(0,sym1)+max(0,sym1)+1)`（17·rem+1 の形）。
  abc479_c・abc484_b も同様に非 vacuous 化。
- 残る `[0,0]` は `put`/`en_delim`/`new`/`print_yesno`/`pos::read`/
  `nc2` 等、**その関数自身の IR にループを持たない**補助関数のみ
  （反復は callee スコープかライブラリモデル側に帰属）であり、
  正直なゼロである。`e::sub`（abc485_e）のような実ループ保持関数は
  `unknown` に退化しており vacuous ではない。
- `degrade_unbounded_upper` の発動: コーパス全体で 62 件の
  BoundResult（`_dfs_rec`/`min_max_monoid::*`/`lg::map::*`/`sub` 等の
  補助スコープ）が `unknown` に退化。main スコープの有用候補に
  退行なし（§4）。

## 3. range/mul_ext 変種と数値飽和の検査

- `mul_ext`（#241 修正済み）を起点に `ScalarRange` の全演算を再監査：
  `add`/`sub` は `i128` オーバーフローで無限側へ外向き拡張、
  `div_floor_pos` は分母非正で `full()`、`eval_sum_interval` は
  具体的和→閉形式→`count * body_range` の順で外向き、`NonNeg` は
  下端 0・上端保存。`Both`（不定端点）の毒入れにより
  `point(0)` 潰れの変種は他演算に存在しないことを確認した。
- 数値飽和経路: `endpoints` は `eval_interval` の `i128` 区間をその
  まま運び、オーバーフローは無限（`None`）へ拡張するため**真の上界を
  下回る方向にはならない**。観測される u64::MAX 級・10^18–10^22 級の
  数値上端点は、記号変数 `sym*`/`it*` の値域を全域
  `[0, u64::MAX]` とみなす保守的**過大**評価であり、過小評価の経路は
  見つからなかった（#241 §3 の結論を再確認）。
- `NumericValue` は i128 テキストを正確に運ぶ（#241 §3.1 と同じ）。

## 4. 再集計（固定候補・同一基準）

`analysis/summary-256.json`（機械条件 = #241 正準基準の機械適用）:

| 集計 | 有用(機械条件) | 有用(spec 検証済み) |
|---|---|---|
| C/D 20 問 | **10/20 = 50%** | 0/20 |
| うち std 17 問 | 8/17 | 0/17 |
| うち ext 3 問 | 2/3 | 0/3 |
| 全 40 問 | 16/40 | 0/40 |

- 有用問題集合は #243 と**完全に同一**
  （477b, 477c, 478b, 478c, 479b, 479c, 479d, 480d, 481b, 481c,
  482d, 483d, 484b, 484c, 485c, 486b）。退行 0、新規 0。
- C/D ゲート（§12.2 暫定基準 ≥50%）: **機械条件で PASS を維持**、
  spec 相関検証必須では **0/20 で未達**（#243 と同じ 2 系統の数値）。
- 変化点: vacuous `iteration_count` が 3→0 件、未証明上界の
  `unknown` 退化が 62 件の補助スコープに発動、`FnSummary` の
  suspect 伝播を修正。いずれも判定集合を変えない健全性改善。

## 5. 独立参照比較（有用性の再判定材料）

`analysis/ref-compare-256.md` に 40 行の表を生成した。各問題につい
て spec 制約から抽出した変数範囲・main スコープの時間系 BoundResult
（derivation・数値上端点・`variables`・unresolved）・手導出の参照上
界・判定を併記する。要点:

- 有用候補 16 問は**全て** `SymbolicBound.variables` に `sym*`/`it*`
  を持ち、binding `partial`（std）/`failed`（ext）下で Spec 制約と
  の相関は未検証 —— `variables` 空を必要十分条件にしない、という
  #256 の要求どおり、空でないこと自体を失格理由にはせず「spec 相関
  未検証」ラベルとして全件明示した。
- 数値比較: 有用候補の数値上端点は全件 ~5×10^20〜2×10^22 で、参照上
  界（~10^2〜10^10、abc486_d の O(N²) で ~3.6×10^7 が最大）に対する
  数値的有意改善は**どの問題でもない**。有用性は引き続き
  「構造的有用性」（入力記号に対するパラメトリック上界）のみ。
- 非有用側は main スコープで `unknown`（cost_component/termination
  unresolved 付き）であり、今回の退化修正により「有限だが根拠のない
  上界」が残る経路は塞がれた。

## 6. `bytes_peak`（空間上界）の報告形式

全 40 問で `bytes_peak` は `derivation=lower_bound` のみ
（lower 0–34）。各結果に
`cost_component: "bytes-peak upper bound requires a pinned
capacity/allocation model (§7.5); only a payload lower bound is
emitted"` の unresolved が付く。**空間上界は未実装であることが
報告形式上明示されている**（#256 の要求を充足。コード変更不要、
#241/#243 時点から同じ）。

## 7. S0 / R5 ゲート判定（設計書 §12.2・要件表）

- **S0**（std のみの解答に対し 生成→入力結合→記号式導出→制約最大化
  が一連で成立）: 本ドライバは binding→resource までを計測し、
  制約最大化（ac-max）は対象外。std 28/28 が `partial` binding で
  記号上界まで到達する一方、binding の不一致
  （`spec_tail_unconsumed` 26、`trip_unverified` 4、
  `discriminant_unverified` 2）が残り、入出力スキーマの完全な照合は
  未達。**判定: S0 は部分的成立に留まり、現状ではゲート未達**。
  proconio 等の ext 経路 12/12 `failed` は S0 の必須経路外だが
  R5 の射程として記録する。
- **R5**（名前に依存しない意味的結合）: binding はスパーン/ルール
  証拠ベースで名前非依存だが、上記のとおり被覆は partial であり、
  A/B/C 同一スキーマ照合の完全な受入は未達。**判定: R5 基本経路は
  部分的、未達項目は binding 被覆**。

## 8. §12.4 分類と再設計提案

失敗分類（#243 と同一、変化なし）:

| 分類 | 問数 | 該当 |
|---|---|---|
| 抽出/frontend | 0 | — |
| inference/optimization | 0 | —（resource 最大 ~1.2s） |
| binding→inference | 28 | std 全問 |
| binding+model | 12 | ext 全問 |

構造的限界の特定: spec 相関検証済み有用上界が 0/20 である直接原因
は、解析器生成シンボル `sym*`/`it*` と Spec 制約変数の対応付けが、
binding `partial`/`failed` のままでは**原理的に検証不能**なことであ
る。これは個別の修正可能欠陥ではなく、§12.4 の「構造的限界」に該当
する。提案（優先順位順）:

1. **binding 被覆の完成**（`spec_tail_unconsumed`/
   `trip_unverified`/`discriminant_unverified` の解消）を spec 相関
   検証への唯一の自動経路として継続する。これが達成されれば
   `variables` の各 `sym*` を Spec 変数へ写像し、参照上界との数値
   比較が可能になる。
2. binding が当面 partial に留まるなら、「spec 相関未検証」の
   パラメトリック上界を**検証済みとは別ラベルの有用単位**として
   運用基準に明示する（#243 §3 の提案を継続。本 Issue の表がその
   判定材料）。
3. §12.4 の縮小規定どおり、自動化が完全 70% 未満を継続する場合は
   対応断片の縮小と注釈ベース解析への退避を明示する。R1/R2 の自動化
   を暗黙に廃止しない。

## 9. 受入条件との対応

- [x] vacuous `interval=0` の原因が反例で特定され修正された
  （§2。残存 `[0,0]` はループを持たない関数の正直なゼロ）。
- [x] 独立参照比較に基づく有用性再集計が固定候補で実施された
  （§4・§5、`ref-compare-256.md`）。
- [x] S0/R5 ゲートの判定結果が記録された（§7。いずれも未達/部分的
  であることを正直に記録）。
- [x] `bytes_peak` 空間上界が未実装として報告形式上明示されている
  ことを確認（§6）。
- [x] `mise run check` 通過（PR 記載）。

## 10. 既知の限界・再現方法

- 「有用(機械)」は #241 正準基準の機械適用であり、spec 相関未検証の
  記号式を含む。検証済み水準は 0/20 のまま。
- `iters` の新規課金はピン留め契約（要素あたりステップ定数）に依存
  し、契約を超える隠れクロージャは `library_contract` 仮定として
  開示される（ステップ側と同じ限界）。
- 参照上界は手導出であり、問題の真の最小計算量ではなく「仕様から
  導ける自明な上界」としての役割に留まる。
- `.llbc` キャッシュは問題ごとの独立キーで重複排除なし（#243 から
  継続の指摘）。

```sh
# 再現
cd .tmp/ra2-eval
driver-256/target/release/ra2-eval-driver ws/abc479/b abc479_b \
  results/driver-256/abc479_b.json   # AC_CHARON=.tmp/charon/charon 等の env は bin/run-256.sh 参照
python3 analysis/summarize-256.py    # -> analysis/summary-256.json
python3 analysis/ref-compare-256.py  # -> analysis/ref-compare-256.md
```

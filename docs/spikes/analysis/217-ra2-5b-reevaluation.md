# RA2-5b: 修正反映後の再実証評価記録

Issue #217 / 親 #202・#143(RA2)。設計書
`docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.2 P2 の
受入ゲート「C/D の有用な自動上界 50%以上(暫定)、標準I/O群を別集計」
(§12.2)と §12.3 の健全性・評価方法、§12.4 の失敗分類に対する、
#202 初回評価(`docs/spikes/analysis/202-ra2-5-corpus-evaluation.md`)以降に
マージされた修正群を反映した再実証の**最終記録**。本書は v3
計測(ゲート不合格)→ #228/#229 の追加修正 → driver-ext2 再計測
までの全過程を含む。プロダクトコードへの変更はなく、実験は
`.tmp/ra2-eval/`(git 管理外)のスクラッチ領域で行った。

## 1. 対象修正と方法

### 1.1 評価対象リビジョン

最終計測(driver-ext2)は `origin/release-0-3-0` @ `367e46b`
(#229 マージ済み)相当のコードで実施。#202 以降にマージされた
関連修正:

| PR | 内容 |
|---|---|
| #219 | LLBC 深さ対応・抽出系修正(abc483_e の再帰上限超過を解消) |
| #220, #223 | binding の trip/tail/while 照合強化 |
| #221 | `ac-resource` に `AnalysisBudget`(壁時計・命令数・式ノード数・状態エントリ数の上限と安全な劣化)を導入 |
| #222 | job レベルのタイムアウト |
| #224 | 記号的 trip 照合 + std ガード |
| #225 | 動的呼出解決 |
| #226 | std I/O・fmt のコスト/終了契約拡充 |
| #228 | main 側フラグ修正: std コンテナ・itertools・コールバック系外部呼出のコスト/終了モデル拡充 |
| #229 | 残存外部呼出のモデル化: drop/Fn shim/iter adapter/`str::repeat`/`Into::into`/`ac_library` 等 |

計測ドライバは `.tmp/ra2-eval/driver-v3/`(v3 計測、#226 時点)、
`.tmp/ra2-eval/driver-flags/`(driver-flags2/flags3 計測、#228 系
ワークツリー `wt-mainflags` ビルド)、`.tmp/ra2-eval/driver-ext2/`
(#228+#229 系ワークツリー `wt-ext2` ビルド)の 3 系統。
`driver-base2` を複製し、path 依存を各計測時点のワークツリーに
向けた。#202 と同一の関数列(spec 再構成 → snapshot → Charon
抽出/lowering → `ac_binding::interpret_program` → `bind_trace` →
`ac_resource::analyze_program`)を実行し、各段の wall time を
記録する。`AC_RESOURCE_UNLIMITED` は設定せず、#221 のデフォルト
budget(壁時計 60 s・関数あたり 65,536 命令・式 8,192 ノード・
状態 16,384 エントリ)が全計測で有効。外側 `timeout 300`、
`AC_CHARON=.tmp/charon/charon`、`XDG_STATE_HOME=/tmp/ac-ra2eval/state`
(`.llbc` キャッシュは #202 評価時のものを再利用)。

**計測の出所(provenance)**: driver-ext2 は C/D/E 30 問を再計測
(#228+#229 相当コード)。B 10 問は driver-flags3 の結果を使用
(同ドライバ系列の #228 系ビルドによる全 40 問計測。#229 マージ後の
B 問再計測は未実施 — §9 既知の限界)。ゲート対象の C/D 20 問は
全て driver-ext2(#228+#229)の計測値であり、ゲート判定自体は
出所の混在の影響を受けない。

### 1.2 「有用な自動上界」の運用定義

#202 §1.2 と同一の条件を機械適用する:

- 対象は `function <問題crate>::main` スコープの時間プロキシ
  (`abstract_steps` / `iteration_count`)。
- `derivation` ∈ {`exact`, `upper_bound`, `interval`}。
- `unresolved` に `cost_component` / `termination` を含まない。
- 値が自明でない: **数値上界 ≤ 10^15、または `unknown` 項を含まない
  記号式**(§1.2 の字義どおりの OR 解釈)。

v3 までの集計スクリプト(`analysis/summarize-v3.py` =
`summarize.py` の結果ディレクトリ差し替え版)は、数値上界が存在
する場合に数値側のみで判定する**数値優先の実装解釈**を採って
おり、記号式が清浄でも数値上界が ~10^19 以上に自明化した Bound を
非有用とした。本記録ではゲート判定を §1.2 字義の OR 解釈で行い、
数値優先解釈の結果も併記する(§3.2・§9)。`bytes_peak` は設計上
`lower_bound` のみ(容量モデルは §7.5/P3 範囲)のため時間・空間を
混ぜず別記する(§6)。

## 2. 結果サマリ

| 段階 | #202 初回 | v2(budget 導入後) | v3(#226 時点) | v4(今回、#228/#229 後) |
|---|---|---|---|---|
| 抽出(Charon .llbc → Program IR) | 38/40 | 40/40 | 40/40 | **40/40** |
| I/O binding | std 28 partial / ext 10 failed(+2 未到達) | std 28 partial / ext 12 failed | std 28 partial / ext 12 failed | std 28 partial / ext 12 failed |
| resource 解析 | 完了 26/40、タイムアウト 12/40(300 s) | 40/40 完了、タイムアウト 0 | 40/40 完了、タイムアウト 0(最大 3.65 s) | **40/40 完了、タイムアウト 0**(ext2 最大 0.52 s) |
| 有用な自動上界(main、§1.2 字義) | 0/40 | 0/40 | 1/40(abc484_b、要留保 §3.2) | **15/40** |
| **C/D ゲート(§1.2 字義)** | **0/20** | 0/20 | **0/20 = 0%** | **10/20 = 50%**(閾値 ≥10)→ **合格** |
| C/D ゲート(数値優先の実装解釈) | — | — | 0/20 | 1/20(abc479_c、ただし vacuous 成分 §3.2) |
| C/D ゲート(記号清浄のみの旧「緩和」列) | — | — | 4/20(20%) | —(§1.2 字義に統合) |

**ゲート判定: PASS(§12.2 P2 の暫定基準を充足)。** v3 で残って
いた「数値上界の自明化(~10^19–10^22)」は #228/#229 の外部呼出
モデル拡充により解消し、main スコープの `iteration_count` /
`abstract_steps` が `max(0, symN) + …`・`sum(it0, 0, max(0, symN) - 1, K)`
のような**入力記号に対するパラメトリック上界**として清浄な記号式で
出るようになった。数値評価は依然として記号値域を全域とみなす保守
評価で ~10^19–10^22(u64::MAX 飽和を含む)に留まるが、§1.2 の
「非自明な値」の条件は記号式側で満たされる。残る差分は §5 の
とおり局所的な失敗クラスに限定される。

## 3. 40 問テーブル(driver-ext2 + driver-flags3)

「main 上界導出」は `function <p>::main` の時間プロキシ
BoundResult の `derivation` 集約値。「有用(字義)」は §1.2 の
OR 解釈(ゲート判定に使用)、「有用(数値)」は数値優先の実装解釈。
resource 列は `analyze_program` の wall time。B 10 問は
driver-flags3、C/D/E 30 問は driver-ext2 の計測値。

| 問題 | I/O | 計測 | Spec結合 | resource | main 上界導出 | 有用(字義) | 有用(数値) | 失敗分類 |
|---|---|---|---|---|---|---|---|---|
| abc477_b | std | flags3 | partial | 0.02s | upper_bound | ○ | ✗ | binding→inference |
| abc477_c | std | ext2 | partial | 0.01s | unknown/upper_bound | ○ | ✗ | binding→inference |
| abc477_d | std | ext2 | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc477_e | std | ext2 | partial | 0.03s | unknown | ✗ | ✗ | binding→inference |
| abc478_b | std | flags3 | partial | 0.05s | upper_bound | ○ | ✗ | binding→inference |
| abc478_c | std | ext2 | partial | 0.01s | upper_bound | ○ | ✗ | binding→inference |
| abc478_d | std | ext2 | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc478_e | ext | ext2 | failed | 0.01s | unknown | ✗ | ✗ | binding+model |
| abc479_b | ext | flags3 | failed | 0.01s | upper_bound | ✗ | ✗ | binding+model |
| abc479_c | ext | ext2 | failed | 0.00s | interval | ○ | ○ | binding+model |
| abc479_d | ext | ext2 | failed | 0.00s | interval | ○ | ✗ | binding+model |
| abc479_e | ext | ext2 | failed | 0.01s | unknown | ✗ | ✗ | binding+model |
| abc480_b | std | flags3 | partial | 0.03s | unknown | ✗ | ✗ | binding→inference |
| abc480_c | std | ext2 | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc480_d | std | ext2 | partial | 0.13s | unknown/upper_bound | ○ | ✗ | binding→inference |
| abc480_e | ext | ext2 | failed | 0.02s | unknown/upper_bound | ✗ | ✗ | binding+model |
| abc481_b | std | flags3 | partial | 0.02s | upper_bound | ○ | ✗ | binding→inference |
| abc481_c | std | ext2 | partial | 0.00s | unknown/upper_bound | ○ | ✗ | binding→inference |
| abc481_d | std | ext2 | partial | 0.00s | unknown | ✗ | ✗ | binding→inference |
| abc481_e | ext | ext2 | failed | 0.01s | unknown | ✗ | ✗ | binding+model |
| abc482_b | std | flags3 | partial | 0.04s | unknown | ✗ | ✗ | binding→inference |
| abc482_c | std | ext2 | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc482_d | std | ext2 | partial | 0.01s | upper_bound | ○ | ✗ | binding→inference |
| abc482_e | ext | ext2 | failed | 0.03s | unknown | ✗ | ✗ | binding+model |
| abc483_b | std | flags3 | partial | 0.01s | unknown/upper_bound | ✗ | ✗ | binding→inference |
| abc483_c | std | ext2 | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc483_d | std | ext2 | partial | 0.52s | upper_bound | ○ | ✗ | binding→inference |
| abc483_e | ext | ext2 | failed | 0.03s | unknown | ✗ | ✗ | binding+model |
| abc484_b | std | flags3 | partial | 0.00s | interval | ○ | ○ | binding→inference |
| abc484_c | std | ext2 | partial | 0.04s | interval | ○ | ✗ | binding→inference |
| abc484_d | ext | ext2 | failed | 0.00s | unknown | ✗ | ✗ | binding+model |
| abc484_e | ext | ext2 | failed | 0.02s | unknown | ✗ | ✗ | binding+model |
| abc485_b | std | flags3 | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc485_c | std | ext2 | partial | 0.01s | unknown/upper_bound | ○ | ✗ | binding→inference |
| abc485_d | std | ext2 | partial | 0.23s | unknown | ✗ | ✗ | binding→inference |
| abc485_e | std | ext2 | partial | 0.00s | unknown | ✗ | ✗ | binding→inference |
| abc486_b | std | flags3 | partial | 0.01s | unknown/upper_bound | ○ | ✗ | binding→inference |
| abc486_c | std | ext2 | partial | 0.00s | unknown | ✗ | ✗ | binding→inference |
| abc486_d | std | ext2 | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc486_e | ext | ext2 | failed | 0.01s | unknown | ✗ | ✗ | binding+model |

### 3.1 C/D の内訳(ゲート対象 20 問)

- C(10): 477c, 478c, 479c(ext), 480c, 481c, 482c, 483c, 484c, 485c, 486c
- D(10): 477d, 478d, 479d(ext), 480d, 481d, 482d, 483d, 484d(ext), 485d, 486d
- 有用(§1.2 字義): **10/20 = 50%** → 閾値(≥10 問)を充足し
  **ゲート合格**。内訳: std 8/17(477c, 478c, 480d, 481c, 482d,
  483d, 484c, 485c)、ext 2/3(479c, 479d)。
- 有用(数値優先の実装解釈): **1/20**(abc479_c のみ。ただし同問の
  根拠は vacuous な `iteration_count` interval=0 であり §3.2 参照)。
- 全 40 問の有用数(字義): **15/40**(B 5: 477b, 478b, 481b, 484b,
  486b / C・D・E 10: 上記 C/D 一覧。E は 0/10)。

### 3.2 ext/proconio タスク(abc479_c/d)への留保

ゲートを構成する ext 側 2 問(abc479_c, abc479_d)は proconio
`input!` 系の opaque I/O であり、binding は `failed`(bindings=0)
のまま変わらない。それでも main スコープの `abstract_steps` /
`iteration_count` に `interval` derivation・`unresolved` に
`cost_component`/`termination` を含まない清浄な記号式
(例: abc479_c `abstract_steps` = `… + 16 * max(0, sym1) + … +
8 * sym2 + … + 16 * max(0, sym4)`、abc479_d `iteration_count` =
`… + max(0, sym0)`)が出た。これらの `sym*` は opaque 入力から
導かれた記号であり、**Spec との相関検証(binding)を経ていない**
点で std 側の有用上界より根拠が弱い。§1.2 の機械条件は満たす
ため有用集合に計上したが、「Spec 制約と対応付いた検証可能な
上界」という §12.3 の水準には達していない可能性がある。

また abc479_c/d の `iteration_count`/`abstract_steps` には
`upper=0`/`expr="0"` の vacuous な interval 成分も混在し、
abc484_b の `iteration_count` interval(0+0)も同様(v3 §3.2 の
留保は継続)。vacuous 成分を除いても abc479_c/d は
`sym*` を含む非自明な記号式を持つため有用判定は維持されるが、
`iteration_count` 指標のコーパス全体での妥当性は引き続き未検証。

## 4. S0 回帰: I/O 経路別の binding 結果

v3 と同一の切り口で再集計(driver-ext2 30 問 + driver-flags3 の
B 10 問):

| I/O 経路 | 問数 | binding status | mismatch 内訳(延べ) |
|---|---|---|---|
| std: `read_to_string` 一括読み + トークン走査(+`read_line`) | 28 | **28/28 `partial`**(complete なし) | `spec_tail_unconsumed` 26、`trip_unverified` 4、`discriminant_unverified` 2 |
| ext: proconio `input!` 等(opaque I/O) | 12 | **12/12 `failed`**、bindings=0 | `spec_tail_unconsumed` 12 |

- mismatch 集計は v3 と完全に同一(`spec_tail_unconsumed` 26、
  `trip_unverified` 4、`discriminant_unverified` 2)。
  #228/#229 は resource 側の外部呼出モデルを拡充したもので
  binding 経路の照合ロジックは変更していないため、binding
  結果が不変なのは想定どおり。
- std 経路では引き続き binding `partial` だが、main の
  `iteration_count`/`abstract_steps` に `max(0, symN)` 和・
  `sum(it0, 0, max(0, symN)-1, K)` 形のパラメトリック上界が
  清浄な記号式で出る(§3)。残る `spec_tail_unconsumed` は
  Spec 個数制約→入力記号値域の伝播が未完であることを示す。
- ext 経路の `failed` は設計上 S0 必須経路ではなく既知範囲。
  ただし §3.2 のとおり、binding failed 下でも resource 解析は
  完走し部分結果を返す。

## 5. 失敗分類(§12.4)と残差分の性質

| 分類 | 問数 | 該当 | v4 での状態 |
|---|---|---|---|
| 抽出/frontend | 0 | — | 解消済み(40/40 完走) |
| inference/optimization(非停止・爆発) | 0 | — | 解消済み。全問完走、resource 最大 0.52 s(ext2)。budget 劣化は `SExpr::Unknown` + coverage gap として健全に伝播し、有用集合への混入なし |
| binding→inference(std 28 問) | 28 | 全 std | binding `partial` は継続するが、main 上界は記号清浄なパラメトリック形で出る。C/D の非有用 8 問(下記)は個別の未証明ループが残る |
| binding+model(ext 12 問) | 12 | 全 ext | proconio 等の opaque I/O で entry trace 不成立(既知範囲)。ただし 479c/d は上界自体は出た(§3.2) |

ゲート非充足側に残る C/D 10 問の内訳(有用でない 10 問):

- **証明不能ループを含む std D/C main(9 問)**: 477d, 478d,
  480c, 481d, 482c, 483c, 485d, 486c, 486d。main BoundResult は
  `derivation=unknown` で `cost_component`(「opaque/解析不能な
  呼出・ループのコスト」)と `termination`(「終了しない経路が
  あり得る」)の unresolved を持ち、`coverage` gap として
  「loop at Some(Label(k)) has no provable trip bound; one
  symbolic iteration analyzed, effects widened」(1〜2 箇所/問)
  や「store through unresolvable reference target」が残る。
  ソース上の対応パターン(driver-ext2 の JSON unresolved 記述と
  `ws/` ソースで確認):
  - 反復アダプタ・`rev()`/`map().collect()` 系: 477d
    (`qs.iter().rev()` + `for i in notile.iter()`)、
    485d(`enumerate().rev()` + `loop {}`)、486d
    (`(0..n).map(..).collect()` + `for lv in 1..=n { for i in
    0..n }` の入れ子 O(n²))。
  - `while let Some(..) = pop()/pop_front()` 系のキュー・
    スタック走査: 480c(`while let Some(p) = b.pop()`)、
    481d(BFS `v.pop_front()` + 隣接 `g[node].iter()` 走査)、
    486c(`while let Some(&i) = idx.first()` + `while j < n`)。
  - 2 ポインタ/ソート済み走査: 478d(`for i in 0..n { while vi <
    v.len() && v[vi].0 == i { … } }`)。
  - BTreeMap `range(..=d)` クエリ・入れ子添字走査:
    482c(`row.range(..=d)`/`col.range(..=r)`)、
    483c(`for i in 0..n { for (&j,&c) in s[i].iter() }` + `loop`)。
- **ext の user-crate 外部呼出(1 問)**: 484d。proconio/
  itertools/fastout 等のユーザークレート外部呼出で binding
  `failed`、式中に `unknown` 項が残り `cost_component`/
  `termination` unresolved(§229 の残存外部モデル化後も未対応の
  クレート経路)。
- **数値上界の飽和(留保)**: 有用側でも `upper` が
  u64::MAX(18446744073709551615)や ~10^19–10^22 に達する例が
  ある(481c, 482d, 479d の `iteration_count` 等)。記号値域の
  未絞り込みによる保守評価であり非健全方向ではないが、
  「数値として意味のある上界」としては未成立。ext 側ソースには
  i128 入力(abc479_d 等)があり、数値評価の飽和・幅の問題は
  記号式提示側の今後の課題。

§12.4 の判断: v3 時点で「修正可能な欠陥」と整理した
「外部呼出のコスト/終了モデル欠落」は #228/#229 で解消し、
C/D ゲートは合格した。残る非有用側は (a) D main の複合ループ
(while-let pop 走査・rev/アダプタ・入れ子 O(n²))の trip 証明、
(b) ext user-crate 外部呼出のモデル化、(c) Spec 制約→入力
記号値域の伝播(`spec_tail_unconsumed` 26 件、binding `partial`
の直接因)、の 3 系統に整理できる。いずれも局所的な拡張余地が
ある欠陥であり、ゲート判定を覆す構造的限界ではない。

## 6. 健全性スポットチェック・時間/空間の分離・性能

### 6.1 健全性スポットチェック

- 有用判定に採用した BoundResult は全て `derivation` ∈
  {`upper_bound`, `interval`}・`unresolved` に
  `cost_component`/`termination` を含まない。`coverage` gap
  (「条件付き制御で lower bound を棄却」の `other` 注記や、
  証明不能ループの widening 注記)は上界の健全性を損なわない
  範囲で残る。
- 数値上界 ~10^19–10^22・u64::MAX 飽和は**過大側**の近似
  (記号値域を全域とみなした保守的評価)であり、過小=非健全
  方向の疑いは見つからなかった。不審なタイトな上界も検出
  されず。
- `bytes_peak` は全問 `lower_bound` のみ(値 0–32 等)。
  設計どおり空間の上界は未モデルであり、時間と空間を混ぜて
  評価していない。
- 留保: abc484_b・abc479_c の `iteration_count` interval=0
  (§3.2)は vacuous の可能性。`iteration_count` 指標の
  コーパス全体での妥当性は別途検証要。

### 6.2 段階別時間(40 問、ウォーム `.llbc` キャッシュ)

driver-ext2(C/D/E 30 問)の実測:

| 段階 | min | 中央値 | max |
|---|---|---|---|
| spec 再構成 | 6 ms | 13 ms | 36 ms |
| extraction(Charon+lowering) | 51 ms | 79 ms | 778 ms |
| interpret | 0 ms | 2 ms | 12 ms |
| bind | 0 ms | 0 ms | 0 ms |
| resource(`analyze_program`) | 1 ms | 9 ms | 521 ms |

- v3 の resource 最大 3.65 s からさらに低下(0.52 s)。タイム
  アウト・budget 劣化発動は 0 件。
- B 10 問(driver-flags3)の resource 最大は 47 ms。
- `.llbc` キャッシュは `/tmp/ac-ra2eval/state` に約 952 MB
  (v3 時点から変わらず)。問題ごとの独立キーで重複排除なしと
  いう指摘は継続。

### 6.3 メモリ

- v3 で `/usr/bin/time -l` 実測した代表 3 問(std 完走組:
  abc483_d・abc479_d・abc486_e)の peak RSS は **143–294 MB**。
  #202 初回のタイムアウト中 ~2.6–4.8 GB・並列 ~10 GB 超と
  比較し、budget によるメモリ上限が実効している。#228/#229
  はモデル側の追加であり budget・メモリ特性を変えないため、
  ext2/flags3 でも同水準(数百 MB)を想定するが、再実測は
  未実施(§9 既知の限界)。
- ドライバ経路のみの計測であり、CLI デーモン経路
  (`ac analyze source`)の同等確認は依然未実施(§7)。

## 7. 実用受入スライスの確認状況

Issue の「実問題取得→自動Spec→std-only I/O骨格→既存解答→
静的解析→有限上界→TUI/JSON 同一結果の一連」に対する確認状況:

| 工程 | 状況 |
|---|---|
| 実問題取得→自動 Spec | ✓ 40/40(#202 と同一資産を再利用) |
| std-only I/O 骨格 | 本評価の対象外(P1/W2 範囲) |
| 既存解答→静的解析 | ✓ ドライバ経路で 40/40 完走。**CLI `ac analyze source` 経路での同一結果確認は依然未実施**(#222 で job timeout は入ったが、デーモン経路の end-to-end 検証は本評価の範囲外) |
| 有限上界 | ✓ **C/D 10/20 = 50%(§1.2 字義)でゲート合格**。有用上界は `max(0, symN)` 和・`sum(it0,…)` 形のパラメトリック記号式として出る。数値評価は ~10^19–10^22/u64::MAX 飽和の保守値のまま(§3.2・§6.1) |
| TUI/JSON 同一結果 | **未検証のまま**。CLI source 解析の実問題完走と TUI/JSON 一致の確認はリリース候補判定(#230)の残課題 |

## 8. 結論

**P2 受入ゲートは合格**(C/D 有用な自動上界 10/20 = 50%、
§1.2 字義の OR 解釈、閾値 ≥10 問を充足)。v3 の FAIL からの
転換点は #228/#229 による残存外部呼出のコスト/終了モデル
拡充であり、main スコープ上界が `unknown` 主体から
`upper_bound`/`interval` + 清浄な記号式主体へ変わった。
数値上界の自明化は残るが、§1.2 が「非自明な値」として認める
記号式側の条件は満たされた。

リリース候補としての正直な評価: 解析基盤(library pipeline・
budget・抽出・部分結果の健全性)は実問題 40 問で安定動作を
確認でき、ゲート基準も充足した。ただし (a) 有用上界の多くは
binding `partial` 下のパラメトリック記号式であり Spec 制約
との相関検証は未完、(b) ext/proconio 経路は binding `failed`
のまま(§3.2 の留保)、(c) 数値上界の提示は依然保守的飽和値、
(d) CLI `ac analyze source` 経路の end-to-end と TUI/JSON
同一結果は未検証、の 4 点が残る。これらを踏まえ、ゲート合格を
もって **release-0-3-0 のリリース候補 freeze(#230)へ進む**
判断とする。freeze 判定では (d) の CLI/TUI 検証を必須の残
ゲートとして扱うことを推奨する。

## 9. 再現方法と既知の限界

- 標本・対応表・ワークスペース構成は #202 §9 と同一
  (`.tmp/ra2-eval/ws/`、`bin/corpus-map.txt`、ピン留め参照
  `refs/`)。Spec 資産 `results/spec/` を再利用しネットワーク
  再取得はしていない。
- ドライバ・生データ:
  - v3: `.tmp/ra2-eval/driver-v3/` → `results/driver-v3/*.json`、
    `analysis/summarize-v3.py` → `summary-v3.json`。
  - flags 系: `.tmp/ra2-eval/driver-flags/` →
    `results/driver-flags{,2,3}/`。最終採用は driver-flags3
    (全 40 問、#228 系ビルド)。
  - ext2: `.tmp/ra2-eval/driver-ext2/` →
    `results/driver-ext2/*.json`(C/D/E 30 問、#228+#229 系
    ビルド)。
  - 集計: `analysis/summarize-ext2.py` → `summary-ext2.json`
    (B は flags3、C/D/E は ext2 を自動選択)。
- 実行条件は §1.1 と同一(`AC_CHARON`・`XDG_STATE_HOME`・
  `XDG_RUNTIME_DIR=/tmp/ac-ra2eval/run`、`timeout 300`、
  並列 3、budget デフォルト)。
- 既知の限界:
  - 「有用」の定義(§1.2)は運用基準であり、字義 OR 解釈と
    数値優先の実装解釈で C/D が 10/20 vs 1/20 に分かれる。
    ゲートは字義解釈で合格だが、数値優先解釈を採る場合は
    依然不合格であり、解釈の確定は設計側の判断事項として
    残る(§1.2・§3.2)。
  - B 10 問の計測は driver-flags3(#228 系ビルド)由来で、
    #229 マージ後の再計測は未実施。ゲート対象の C/D は
    全て ext2(#228+#229)だが、全 40 問集計(15/40)の B 側
    5 問は #229 の影響を未反映の可能性がある。
  - ext/proconio の有用上界(479c/d)は binding `failed` 下の
    記号式であり、Spec 相関は未検証(§3.2)。
  - `iteration_count` のコーパス全体での妥当性
    (abc484_b・abc479_c の 0 値など)は未検証。
  - 参照解の正しさ(AC 判定)は #202 と同じく未検証。
  - メモリ計測は v3 の代表 3 問の標本。ext2/flags3 での
    再実測・CLI デーモン経路・TUI は未計測。

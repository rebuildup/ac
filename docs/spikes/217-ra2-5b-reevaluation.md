# RA2-5b: 修正反映後の再実証評価記録

Issue #217 / 親 #202・#143(RA2)。設計書
`docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.2 P2 の
受入ゲート「C/D の有用な自動上界 50%以上(暫定)、標準I/O群を別集計」
(§12.2)と §12.3 の健全性・評価方法、§12.4 の失敗分類に対する、
#202 初回評価(`docs/spikes/202-ra2-5-corpus-evaluation.md`)以降に
マージされた修正群を反映した再実証の記録。プロダクトコードへの
変更はなく、実験は `.tmp/ra2-eval/`(git 管理外)のスクラッチ領域で
行った。

## 1. 対象修正と方法

### 1.1 評価対象リビジョン

`origin/release-0-3-0` @ `938aadd`(#226 マージ済み)。#202 以降に
マージされた関連修正:

| PR | 内容 |
|---|---|
| #219 | LLBC 深さ対応・抽出系修正(abc483_e の再帰上限超過を解消) |
| #220, #223 | binding の trip/tail/while 照合強化 |
| #221 | `ac-resource` に `AnalysisBudget`(壁時計・命令数・式ノード数・状態エントリ数の上限と安全な劣化)を導入 |
| #222 | job レベルのタイムアウト |
| #224 | 記号的 trip 照合 + std ガード |
| #225 | 動的呼出解決 |
| #226 | std I/O・fmt のコスト/終了契約拡充 |

ドライバは `.tmp/ra2-eval/driver-v3/`(bin `ra2-eval-driver`)。
`driver-base2` を複製し、path 依存を本ワークツリー
(`.tmp/wt-217b`、release-0-3-0 と同一コミット)に向けた。
#202 と同一の関数列(spec 再構成 → snapshot → Charon 抽出/lowering →
`ac_binding::interpret_program` → `bind_trace` →
`ac_resource::analyze_program`)を実行し、各段の wall time を記録する。
`AC_RESOURCE_UNLIMITED` は設定せず、#221 のデフォルト budget
(壁時計 60 s・関数あたり 65,536 命令・式 8,192 ノード・状態
16,384 エントリ)が有効。外側 `timeout 300`、並列度 3、
`AC_CHARON=.tmp/charon/charon`、`XDG_STATE_HOME=/tmp/ac-ra2eval/state`
(`.llbc` キャッシュは #202 評価時のものを再利用)。

### 1.2 「有用な自動上界」の運用定義

#202 §1.2 と同一の厳密条件を機械適用する(`analysis/summarize-v3.py`
= `summarize-v2.py` の結果ディレクトリ差し替え版):

- 対象は `function <問題crate>::main` スコープの時間プロキシ
  (`abstract_steps` / `iteration_count`)。
- `derivation` ∈ {`exact`, `upper_bound`, `interval`}。
- `unresolved` に `cost_component` / `termination` を含まない。
- 値が自明でない: 数値上界 ≤ 10^15、または `unknown` 項を含まない
  記号式。

集計スクリプトの実装では数値上界が存在する場合に数値側を優先判定
する(`upper` が 10^15 超なら記号式が清浄でも非有用)。この解釈差が
結論に影響するため、§3 では**厳密(実装どおり)と緩和(§1.2 の
字義どおり OR 解釈)の両方**を併記する。`bytes_peak` は設計上
`lower_bound` のみ(容量モデルは §7.5/P3 範囲)のため時間・空間を
混ぜず別記する(§6)。

## 2. 結果サマリ

| 段階 | #202 初回 | v2(budget 導入後の中間計測) | v3(今回、release-0-3-0) |
|---|---|---|---|
| 抽出(Charon .llbc → Program IR) | 38/40 | 40/40 | **40/40** |
| I/O binding | std 28 partial / ext 10 failed(+2 未到達) | std 28 partial / ext 12 failed | std 28 partial / ext 12 failed |
| resource 解析 | 完了 26/40、**タイムアウト 12/40**(300 s) | 40/40 完了、タイムアウト 0 | **40/40 完了、タイムアウト 0**(最大 3.65 s) |
| 有用な自動上界(main、厳密) | 0/40 | 0/40 | **1/40**(abc484_b、要留保 §3.2) |
| **C/D ゲート(厳密)** | **0/20** | 0/20 | **0/20 = 0%**(閾値 50% = 10 問)→ **不合格** |
| C/D ゲート(緩和: 清浄記号式) | — | — | 4/20(20%)→ やはり不合格 |

**ゲート判定: FAIL(再確認)。** ただし失敗の構造は初回から大きく
変化した。非停止・メモリ爆発は `AnalysisBudget` で完全に解消し、
抽出も 40/40 に到達。main スコープの時間上界は多くの問題で
`upper_bound`/`interval`・`coverage=complete`・
`termination=proven_terminating` まで到達するようになったが、
(1) 数値上界が入力記号の未絞り込み領域により ~10^19–10^22 と
自明化し、(2) binding が依然 `partial`(Spec 個数制約が入力記号の
値域へ伝播しない)であるため、厳密条件の「非自明な有限値」に
届かない。残る差分は §5 のとおり**特定の修正可能な欠陥**に
局在しており、構造的限界ではないと判断する。

## 3. 40 問テーブル

「main 上界導出」は `function <p>::main` の時間プロキシ
BoundResult の `derivation` 集約値。「有用(厳密)」は §1.2 の
実装どおり(数値優先)の判定、「有用(記号)」は記号式清浄条件のみの
緩和判定。resource 列は `analyze_program` の wall time。

| 問題 | I/O | 抽出 | Spec結合 | resource | main 上界導出 | 有用(厳密) | 有用(記号) | 失敗分類 |
|---|---|---|---|---|---|---|---|---|
| abc477_b | std | ✓ | partial | 0.03s | upper_bound | ✗ | ○ | binding→inference |
| abc477_c | std | ✓ | partial | 0.06s | unknown/upper_bound | ✗ | ○ | binding→inference |
| abc477_d | std | ✓ | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc477_e | std | ✓ | partial | 0.22s | unknown | ✗ | ✗ | binding→inference |
| abc478_b | std | ✓ | partial | 0.14s | upper_bound | ✗ | ○ | binding→inference |
| abc478_c | std | ✓ | partial | 0.12s | upper_bound | ✗ | ✗ | binding→inference |
| abc478_d | std | ✓ | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc478_e | ext | ✓ | failed | 0.02s | unknown | ✗ | ✗ | binding+model |
| abc479_b | ext | ✓ | failed | 0.00s | upper_bound | ✗ | ✗ | binding+model |
| abc479_c | ext | ✓ | failed | 0.00s | upper_bound | ✗ | ✗ | binding+model |
| abc479_d | ext | ✓ | failed | 0.02s | upper_bound | ✗ | ✗ | binding+model |
| abc479_e | ext | ✓ | failed | 0.06s | unknown | ✗ | ✗ | binding+model |
| abc480_b | std | ✓ | partial | 0.04s | unknown | ✗ | ✗ | binding→inference |
| abc480_c | std | ✓ | partial | 0.10s | unknown | ✗ | ✗ | binding→inference |
| abc480_d | std | ✓ | partial | 0.89s | unknown/upper_bound | ✗ | ✗ | binding→inference |
| abc480_e | ext | ✓ | failed | 0.10s | unknown/upper_bound | ✗ | ✗ | binding+model |
| abc481_b | std | ✓ | partial | 0.09s | upper_bound | ✗ | ○ | binding→inference |
| abc481_c | std | ✓ | partial | 0.00s | unknown/upper_bound | ✗ | ✗ | binding→inference |
| abc481_d | std | ✓ | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc481_e | ext | ✓ | failed | 0.03s | unknown | ✗ | ✗ | binding+model |
| abc482_b | std | ✓ | partial | 0.10s | unknown | ✗ | ✗ | binding→inference |
| abc482_c | std | ✓ | partial | 0.28s | unknown | ✗ | ✗ | binding→inference |
| abc482_d | std | ✓ | partial | 0.05s | upper_bound | ✗ | ○ | binding→inference |
| abc482_e | ext | ✓ | failed | 0.14s | unknown | ✗ | ✗ | binding+model |
| abc483_b | std | ✓ | partial | 0.01s | unknown/upper_bound | ✗ | ✗ | binding→inference |
| abc483_c | std | ✓ | partial | 0.04s | unknown | ✗ | ✗ | binding→inference |
| abc483_d | std | ✓ | partial | 3.65s | upper_bound | ✗ | ○ | binding→inference |
| abc483_e | ext | ✓ | failed | 0.36s | unknown | ✗ | ✗ | binding+model |
| abc484_b | std | ✓ | partial | 0.00s | interval | ○ | ○ | binding→inference |
| abc484_c | std | ✓ | partial | 0.34s | upper_bound | ✗ | ✗ | binding→inference |
| abc484_d | ext | ✓ | failed | 0.08s | unknown | ✗ | ✗ | binding+model |
| abc484_e | ext | ✓ | failed | 0.16s | unknown | ✗ | ✗ | binding+model |
| abc485_b | std | ✓ | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc485_c | std | ✓ | partial | 0.16s | unknown/upper_bound | ✗ | ○ | binding→inference |
| abc485_d | std | ✓ | partial | 1.91s | unknown | ✗ | ✗ | binding→inference |
| abc485_e | std | ✓ | partial | 0.01s | unknown | ✗ | ✗ | binding→inference |
| abc486_b | std | ✓ | partial | 0.03s | unknown/upper_bound | ✗ | ○ | binding→inference |
| abc486_c | std | ✓ | partial | 0.05s | unknown | ✗ | ✗ | binding→inference |
| abc486_d | std | ✓ | partial | 0.15s | unknown | ✗ | ✗ | binding→inference |
| abc486_e | ext | ✓ | failed | 0.09s | unknown | ✗ | ✗ | binding+model |

### 3.1 C/D の内訳(ゲート対象 20 問)

- C(10): 477c, 478c, 479c(ext), 480c, 481c, 482c, 483c, 484c, 485c, 486c
- D(10): 477d, 478d, 479d(ext), 480d, 481d, 482d, 483d, 484d(ext), 485d, 486d
- 有用(厳密): **0/20**(std 0/17、ext 0/3)
- 有用(記号緩和): **4/20**(477c, 482d, 483d, 485c。いずれも std)= 20%
- いずれの解釈でも閾値 50%(10 問)未満。

### 3.2 厳密判定 1 件(abc484_b)への留保

厳密条件で唯一「有用」となった abc484_b の根拠は
`iteration_count` の `interval`(lower=upper=0、式 `0 + 0`)である。
しかし全関数の `iters` が 0 または `u64::MAX` 級の記号式に留まり、
当該問題の lowered IR には `InstrKind::Loop` が 1 つも存在しない
(`AC_DUMP_OPS` で確認)。`iteration_count` がこのコーパスで実質的に
退化している可能性があり、この 1 件を「実用的な自動上界」の証拠
としては弱い。仮にこれを除外しても C/D は 0/20 で結論は変わらない
(§9 既知の限界)。

## 4. S0 回帰: I/O 経路別の binding 結果

I/O 経路を `io_summaries` の契約・消費イベントから層別し、binding
状態を再集計した(#202 §4 と同じ切り口)。

| I/O 経路 | 問数 | 経路の認識 | binding status | mismatch 内訳(延べ) |
|---|---|---|---|---|
| std: `read_to_string` 一括読み + `split_whitespace`/`str.iter.next` トークン走査(+`read_line`) | 28 | bulk_reads=1–2/問、token_consumes 6–14/問、`str.iter.next`・`std.io.read_line` 契約を認識 | **28/28 `partial`**(complete なし) | `spec_tail_unconsumed` 26、`trip_unverified` 4、`discriminant_unverified` 2 |
| ext: proconio `input!` 等(opaque I/O) | 12 | bulk=0、token/line=0、入力契約なし(opaque_io 31–557/問) | **12/12 `failed`**、bindings=0 | `spec_tail_unconsumed` 12(各 1 件) |

- v2 → v3 で `unexpected_consumption` が 12 → 0、`spec_tail_unconsumed`
  が 46 → 26 に減少(#220/#223/#224/#226 の照合・契約強化の効果)。
  `trip_unverified` は 4 件(477e, 480d, 482b, 486b)、
  `discriminant_unverified` は 2 件(477d, 482c)で横ばい。
- std 経路は入口認識・トレース構築・記号的 trip の導出までは
  機能しており、main の `iteration_count` に
  `max(0, sym1) + max(0, sym4 - (sym2 + 1)) + …` のような
  入力記号によるパラメトリック上界が出る(§3 の「有用(記号)」列)。
  残る不成立は **Spec の個数・相関制約を入力記号の値域へ伝播する
  段**(`spec_tail_unconsumed` が示す未消費の `repeat:`/`scalar:`
  制約)であり、binding `partial` の直接原因。
- ext 経路(proconio `input!`)は設計上 S0 必須経路ではなく、
  reader 要約モデル未実装による `failed` は W2/モデル拡張の
  既知範囲。ただし binding failed 下でも resource 解析は完走し、
  部分結果を安全に返している。

## 5. 失敗分類(§12.4)と残差分の性質

| 分類 | 問数 | 該当 | v3 での状態 |
|---|---|---|---|
| 抽出/frontend | 0 | — | **解消**。abc483_e(LLBC 深さ)は #219 で、abc486_e は再現不能な一過性フレークとして解消済み。40/40 完走 |
| inference/optimization(非停止・爆発) | 0 | — | **解消**。#221 の `AnalysisBudget` により全問完走、resource 最大 3.65 s。劣化は `SExpr::Unknown` + coverage gap として健全に伝播(`state.rs` `degrade`)し、有用集合への混入なし |
| binding→inference(std 28 問) | 28 | 全 std | binding `partial` → main 上界は `upper_bound`/`interval` まで到達するが、数値上界が記号値域の未絞り込みで ~10^19–10^22 に自明化。**修正可能な欠陥**: Spec 制約→入力記号値域の伝播(`spec_tail_unconsumed` 26 件)と、記号を含む上界の数値評価方針 |
| binding+model(ext 12 問) | 12 | 全 ext | proconio 等の opaque I/O で entry trace 不成立。設計上の既知範囲(W2/モデル拡張)。S0 必須経路の不合格ではない |

§12.4 の判断: 残る std 側の差分は「Spec 個数制約と入力記号の
対応付け」という**特定の修正可能な欠陥**であり、構造的限界では
ない。初回評価で提案した「binding trip 照合の強化→同一コーパス
再測定」は #220–#226 で実施され、main 上界の derivation は
`unknown` 主体から `upper_bound` 主体へ改善した。次の一手は
(a) `spec_tail_unconsumed` の制約を入力記号の domain に反映する
仕組み、(b) 記号上界の提示形式(数値化せず条件付き上界として
返すか、Spec 値域で数値評価するか)の設計判断、の 2 点に絞れる。
この 2 点が解ければ C/D の有用上界が半数に届く見通しは立つが、
現時点では未実証であり §12.4 の「半数未満なら縮小検討」には
依然該当する(4/20 < 10/20)。

## 6. 健全性スポットチェック・時間/空間の分離・性能

### 6.1 健全性スポットチェック

- `derivation=upper_bound`/`interval` に到達した main 上界は全て
  `coverage=complete`・`termination=proven_terminating`・
  `unresolved` は `other`(「条件付き制御で lower bound を棄却」の
  注記。上界は健全のまま)のみ。`cost_component`/`termination`/
  `coverage` ギャップを持つ部分結果は有用集合に混入していない。
- 数値上界 ~10^19–10^22 は**過大側**の近似(記号値域を全域と
  みなした保守的評価)であり、過小=非健全方向の疑いは見つから
  なかった。不審なタイトな上界も検出されず。
- `bytes_peak` は全問 `lower_bound` のみ(値 0–32 等の小さい下界)。
  設計どおり空間の上界は未モデルであり、時間と空間を混ぜて
  評価していない。
- 留保: abc484_b の `iteration_count=0`(§3.2)は当該問題では
  ループが lowered IR に現れないため実質 vacuous の可能性。
  `iteration_count` 指標のコーパス全体での妥当性は別途検証要。

### 6.2 段階別時間(40 問、ウォーム `.llbc` キャッシュ)

| 段階 | min | 中央値 | max |
|---|---|---|---|
| snapshot | 0 ms | 0 ms | 4 ms |
| spec 再構成 | 11 ms | 26 ms | 45 ms |
| extraction(Charon+lowering) | 90 ms | 198 ms | 6,652 ms |
| interpret | 1 ms | 5 ms | 116 ms |
| bind | 0 ms | 0 ms | 26 ms |
| resource(`analyze_program`) | 2 ms | 60 ms | 3,651 ms |

- #202 初回の resource タイムアウト 12 問(>300 s)は全て 3.65 s
  以下に収まった。extraction max 6.65 s は ext 側の `charon cargo`
  (依存クレート含む)による。
- `.llbc` キャッシュは `/tmp/ac-ra2eval/state` に **約 952 MB**
  (#202 時点の約 919 MB から微増)。問題ごとの独立キーで重複排除
  なしという評価時の指摘は変わらず。

### 6.3 メモリ

- `/usr/bin/time -l` で代表 3 問(std 完走組: abc483_d・abc479_d・
  abc486_e)を実測: peak RSS **143–294 MB**(213/308/150 MB)。
  #202 初回のタイムアウト中 ~2.6–4.8 GB・並列 ~10 GB 超と比較し、
  budget によるメモリ上限が実効している。
- ドライバ経路のみの計測であり、CLI デーモン経路
  (`ac analyze source`)の同等確認は未実施(§7)。

## 7. 実用受入スライスの確認状況

Issue の「実問題取得→自動Spec→std-only I/O骨格→既存解答→
静的解析→有限上界→TUI/JSON 同一結果の一連」に対する確認状況:

| 工程 | 状況 |
|---|---|
| 実問題取得→自動 Spec | ✓ 40/40(#202 と同一資産を再利用) |
| std-only I/O 骨格 | 本評価の対象外(P1/W2 範囲) |
| 既存解答→静的解析 | ✓ ドライバ経路で 40/40 完走。**CLI `ac analyze source` 経路での同一結果確認は依然未実施**(#222 で job timeout は入ったが、デーモン経路の end-to-end 検証は本評価の範囲外) |
| 有限上界 | ✗ 有用な自動上界 C/D 0–4/20(解釈依存)、全 40 問で 1/40(留保あり)。記号パラメトリック上界は 9 問で出ているが数値・Spec 値域への接続が未完 |
| TUI/JSON 同一結果 | **未検証のまま**。CLI source 解析の実問題完走と TUI/JSON 一致の確認はリリース候補判定の残課題 |

## 8. 結論

**P2 受入ゲートは不合格のまま**(C/D 有用な自動上界 0/20 厳密、
4/20 記号緩和、いずれも < 10/20)。ただし初回評価の主要因
だった「resource 段の非停止・メモリ爆発」と「抽出失敗」は
修正により完全に解消し、main 上界の derivation も `unknown`
主体から `upper_bound`/`interval` 主体へ改善した。残る壁は
binding の Spec 制約→入力記号値域の伝播と、記号上界の
非自明化という、§12.4 上「修正可能な欠陥」に分類される
局所的な差分である。

リリース候補としての正直な評価: 解析基盤(library pipeline・
budget・抽出・部分結果の健全性)は実問題 40 問で安定動作を
確認できたが、**「有限上界が実用的に出る」という P2 の中核
要件は未達**であり、TUI/JSON 同一結果の確認も残っている。
現状をリリース候補相当と呼ぶには、少なくとも (a) Spec 制約の
値域伝播または記号上界の正式な提示形式の確定、(b) CLI
経路の end-to-end 検証、の 2 点が必要と判断する。

## 9. 再現方法と既知の限界

- 標本・対応表・ワークスペース構成は #202 §9 と同一
  (`.tmp/ra2-eval/ws/`、`bin/corpus-map.txt`、ピン留め参照
  `refs/`)。Spec 資産 `results/spec/` を再利用しネットワーク
  再取得はしていない。
- ドライバ: `.tmp/ra2-eval/driver-v3/`(release ビルド)。
  実行は `AC_CHARON`・`XDG_STATE_HOME=/tmp/ac-ra2eval/state`・
  `XDG_RUNTIME_DIR=/tmp/ac-ra2eval/run` を設定し、全 40 問を
  `timeout 300`・並列 3 で実施。生データ:
  `.tmp/ra2-eval/results/driver-v3/*.json`、集計:
  `.tmp/ra2-eval/analysis/summarize-v3.py` → `summary-v3.json`。
- 比較対象: 初回は `docs/spikes/202-ra2-5-corpus-evaluation.md`
  の記録値(当時の `results/driver/` は修正検証で上書きされて
  おり生 JSON は残っていない)、中間計測は
  `results/driver-v2/` + `analysis/summary-v2.json`。
- 既知の限界:
  - 「有用」の定義(§1.2)は運用基準。実装の数値優先解釈と
    字義の OR 解釈で C/D が 0/20 vs 4/20 に分かれるが、
    どちらでもゲート不合格であり結論は頑健。
  - 「有用(記号)」の 9 問は `coverage=complete`・
    `termination=proven_terminating` の条件付き上界だが、
    binding が `partial` であり入力記号の出自(Spec 制約との
    対応)は未検証。§12.3 の「検証可能な局所仮定」の要件を
    完全には満たしていない可能性がある。
  - `iteration_count` のコーパス全体での妥当性(abc484_b の
    0 値など)は未検証。
  - 参照解の正しさ(AC 判定)は #202 と同じく未検証。
  - メモリ計測は代表 3 問の標本。CLI デーモン経路・TUI は
    未計測。

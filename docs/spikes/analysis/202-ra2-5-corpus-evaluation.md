# RA2-5: 固定コーパス評価・S0 垂直スライス受入記録

Issue #202 / 親 #143(RA2)/ #117。設計書
`docs/requirements/static-resource-analysis-design-v0.2.1.md` §12.2 P2 の
受入ゲート「C/D の有用な自動上界 50%以上(暫定)、標準I/O群を別集計」
(§12.2)と §12.3 の健全性・評価方法、§12.4 の失敗分類に対する実測記録。
E1 棚卸し(#122, `docs/spikes/evaluation/122-e1-corpus-inventory.md`)・E2 frontend
比較(#123)・Charon 入口検証(#188)に続く P2 評価であり、プロダクト
コードへの変更はない。実験は `.tmp/ra2-eval/`(git 管理外)の
スクラッチ領域で行った。

## 1. 標本と方法

- 標本: E1 と同一の固定 40 問(ABC477–486 の B/C/D/E)。問題→参照コード
  対応は #122 §1.3/§3/§4 のピン留め SHA を正本として使用
  (`mapapt@43351cb` / `paruma@7f9ffd1` / `mutekichi@c67e86d`)。
- I/O 層別: std(mapapt 28 問、標準ライブラリのみ)と ext(paruma 11 問 +
  mutekichi 1 問、proconio `input!` 等の外部クレート依存)。
  C/D 20 問の内訳は std 17 問・ext 3 問(abc479_c, abc479_d, abc484_d)。
- 問題文→Spec: 実 `ac` CLI の `ac analyze spec build` で 40/40 取得
  (`<problem>/analysis/spec.json` + `statement.html` + `spec.meta.json`)。
  Spec 取得は問題ページのフェッチを伴うためネットワーク依存だが、
  全問で完了した(評価用コーパス abc482–486 を含む)。

### 1.1 解析パイプライン(ドライバ)

CLI の `ac analyze source` 経路は、デーモン内で
`ac_resource::analyze_program` がタイムアウト機構なしにブロックする
ことを確認した(650 秒超過後に run registry から失われる事象を観測)。
本評価では同一クレート群を直接呼ぶ評価ドライバ
(`.tmp/ra2-eval/driver/`、bin `ra2-eval-driver`、`crates/ac` の
`source_analysis.rs` と同じ関数列)で各問題について次を実行した。

1. snapshot: 問題ディレクトリ(`Cargo.toml`/`*.rs`、`target`/`analysis` 等を除外)を固定
2. spec: `analysis/` の statement HTML + provenance から `ac-spec` で再構成
3. extraction: `ac-llbc-extract::Extractor`(Charon `charon cargo`/`rustc`
   → `.llbc` → Program IR lowering)
4. interpret: `ac_binding::interpret_program`(I/O 消費トレース)
5. bind: entry trace がある場合 `ac_binding::bind_trace` で Spec と結合
6. bounds: `ac_resource::analyze_program` で BoundResult 列を取得

各段の所要時間を `stages` に記録し、resource 段の直前に中間 JSON を
書き出す(外部 `timeout 300` で kill されても binding までの結果が残る)。
外側タイムアウトは 1 問 300 秒、並列度 3。実行環境:
`AC_CHARON=.tmp/charon/charon`、`XDG_STATE_HOME=/tmp/ac-ra2eval/state`。
Charon は #188 と同じ prebuilt nightly 資産。

### 1.2 「有用な自動上界」の運用定義(§12.3 に基づく)

ゲート判定を機械的に行うため、以下を「有用」とみなす:

- 対象はエントリ関数 `function <問題crate>::main` のスコープにおける
  時間プロキシ(`cost_kind` = `abstract_steps` / `iteration_count`)。
  `main` 配下のクロージャ(`::call_mut`/`::call_once` 等)は部分スコープ
  として別記し、ゲートの主判定には含めない。
- `derivation` が `exact` / `upper_bound` / `interval`(上界を支持)。
- `unresolved` に `cost_component` / `termination` のギャップがない
  (モデル化不能な費用・非停止経路を含まない=全体結果)。
- 値が自明でない: 数値上界が存在し 10^15 以下、または `unknown` 項を
  含まない記号式。

`derivation=unknown`、および `upper_bound` でも `unresolved` に
cost/termination ギャップを持つものは**部分結果**として扱い、有用には
数えない(§12.3「部分結果と全体結果を混ぜない」「未知や仮定付きの比率も
公開する」)。`bytes_peak` は全問 `lower_bound` のみで上界なし
(空間モデルは P3 範囲)のため本評価の対象外とした。

## 2. 結果サマリ

| 段階 | 結果 |
|---|---|
| Spec 取得(実 CLI `analyze spec build`) | **40/40** |
| 抽出(Charon .llbc → Program IR) | **38/40**(abc483_e, abc486_e 失敗) |
| I/O binding | std 28/28 `partial`、ext 10/12 `failed`、2 問は抽出失敗で未到達 |
| resource 解析 | 完了 26/40(中央値 29 ms、最大 81.3 s)、**タイムアウト 12/40**(300 s) |
| **有用な自動上界(main スコープ、厳密条件)** | **0/40** |
| **C/D ゲート(20 問中)** | **0/20 = 0%**(閾値 50% = 10 問)→ **不合格** |
| 参考: main が何らかの上界導出を返した問題 | 3/40(abc479_b, abc479_c, abc484_b。いずれも unresolved ギャップ付きの部分結果) |

**ゲート判定: FAIL。** C/D 20 問のうち有用な自動上界を持つ問題は
0 問で、50%(10 問)を大きく下回る。std-only C/D(17 問)でも 0 問。
§12.4 に基づく失敗分類と縮小・再実証の提案を §5・§8 に記す。

## 3. 40 問テーブル

「main 上界導出」は `function <p>::main` の時間プロキシ BoundResult の
`derivation` 集約値。`upper_bound` でも unresolved ギャップがあれば
部分結果であり「有用」列は ✗。resource 列は `analyze_program` の
wall time(タイムアウトは >300 s)。

| 問題 | I/O | 抽出 | Spec結合 | resource | main 上界導出 | 有用 | 失敗分類 |
|---|---|---|---|---|---|---|---|
| abc477_b | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc477_c | std | ✓ | partial | 0.16s | unknown | ✗ | binding→inference |
| abc477_d | std | ✓ | partial | 0.04s | unknown | ✗ | binding→inference |
| abc477_e | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc478_b | std | ✓ | partial | 0.01s | unknown | ✗ | binding→inference |
| abc478_c | std | ✓ | partial | 0.69s | unknown | ✗ | binding→inference |
| abc478_d | std | ✓ | partial | 76.04s | unknown | ✗ | binding→inference |
| abc478_e | ext | ✓ | failed | 0.09s | unknown | ✗ | binding+model |
| abc479_b | ext | ✓ | failed | 0.00s | upper_bound* | ✗ | binding+model |
| abc479_c | ext | ✓ | failed | 0.00s | upper_bound* | ✗ | binding+model |
| abc479_d | ext | ✓ | failed | 0.01s | unknown | ✗ | binding+model |
| abc479_e | ext | ✓ | failed | 81.34s | unknown | ✗ | binding+model |
| abc480_b | std | ✓ | partial | 0.12s | unknown | ✗ | binding→inference |
| abc480_c | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc480_d | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc480_e | ext | ✓ | failed | >300s | — | ✗ | inference/optimization |
| abc481_b | std | ✓ | partial | 0.01s | unknown | ✗ | binding→inference |
| abc481_c | std | ✓ | partial | 0.00s | unknown | ✗ | binding→inference |
| abc481_d | std | ✓ | partial | 0.05s | unknown | ✗ | binding→inference |
| abc481_e | ext | ✓ | failed | 0.02s | unknown | ✗ | binding+model |
| abc482_b | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc482_c | std | ✓ | partial | 0.08s | unknown | ✗ | binding→inference |
| abc482_d | std | ✓ | partial | 0.03s | unknown | ✗ | binding→inference |
| abc482_e | ext | ✓ | failed | >300s | — | ✗ | inference/optimization |
| abc483_b | std | ✓ | partial | 0.03s | unknown | ✗ | binding→inference |
| abc483_c | std | ✓ | partial | 0.19s | unknown | ✗ | binding→inference |
| abc483_d | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc483_e | ext | ✗ | — | — | — | ✗ | 抽出/frontend |
| abc484_b | std | ✓ | partial | 0.00s | upper_bound* | ✗ | binding→inference |
| abc484_c | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc484_d | ext | ✓ | failed | 0.01s | unknown | ✗ | binding+model |
| abc484_e | ext | ✓ | failed | >300s | — | ✗ | inference/optimization |
| abc485_b | std | ✓ | partial | 0.00s | unknown | ✗ | binding→inference |
| abc485_c | std | ✓ | partial | 1.87s | unknown | ✗ | binding→inference |
| abc485_d | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc485_e | std | ✓ | partial | 0.03s | unknown | ✗ | binding→inference |
| abc486_b | std | ✓ | partial | 0.00s | unknown | ✗ | binding→inference |
| abc486_c | std | ✓ | partial | 0.05s | unknown | ✗ | binding→inference |
| abc486_d | std | ✓ | partial | >300s | — | ✗ | inference/optimization |
| abc486_e | ext | ✗ | — | — | — | ✗ | 抽出/frontend |

`upper_bound*` = derivation は upper_bound を返すが `unresolved` に
`cost_component`/`termination` ギャップがあり部分結果(§1.2)。

### 3.1 C/D の内訳(ゲート対象 20 問)

- C(10): 477c, 478c, 479c(ext), 480c, 481c, 482c, 483c, 484c, 485c, 486c
- D(10): 477d, 478d, 479d(ext), 480d, 481d, 482d, 483d, 484d(ext), 485d, 486d
- 有用: **0/20**(std 0/17、ext 0/3)。参考までに「何らかの上界導出が
  返った」問題は C/D では 479c・479d・484d の ext 3 問のみで、
  いずれも部分結果。

## 4. S0 回帰: I/O 経路別の binding 結果

§12.2 P2 の「S0 全経路と R5 改名・匿名式・直接出力を必須回帰」に対し、
本標本で観測された I/O 経路の結合状態を層別に記録する。

### 4.1 std 群(mapapt 28 問、`read_to_string`+`split_whitespace` 系)

- binding status: **28/28 が `partial`**(complete/bound には 1 問も到達せず)。
- `bulk_reads`: 28/28 で一括読み取り(`read_to_string`)を 1 件認識。
  S0 基準経路の入口認識自体は機能している。
- mismatch 内訳(std 群・延べ): `trip_unverified` 87、
  `spec_tail_unconsumed` 37、`unexpected_consumption` 12、
  `discriminant_unverified` 2。
- 代表例(abc478_b): 最初の 2 トークンのみ symbol に結合され、
  ループの trip が Spec の個数制約(`add(int:-1,int:1,var:N)` 等)と
  照合できず `trip_unverified` で打ち切り。トレースが入力シンボルまで
  十分に伸びず、値依存のループ上界が検証されない。
- 帰結: スキャナ内部(`next`/`parse`/`en_delim` 等)は関数単位では
  `upper_bound` が出るが、`main` の費用式は入力値に依存する trip を
  `unknown` として畳み込み、`derivation=unknown` の巨大式
  (最大 `expr_full_len` ≈ 25 万文字、unknown 項含有)になる。

### 4.2 ext 群(paruma/mutekichi 12 問、proconio `input!` 等)

- binding status: 到達した 10 問すべて `failed`(abc483_e, abc486_e は
  抽出失敗で未到達)。`bulk_reads=0`。
- `input!` マクロ展開と proconio/itertools/ac-library の呼出が opaque
  I/O として扱われ、entry trace が Spec と結合できない。これは
  「proconio は選択可能な互換経路であり基準経路の代替ではない」
  (§0/S0)という設計上の既知の限界であり、S0 必須経路の不合格ではない。
  ただし結合失敗下でも resource 解析は小さな `upper_bound` を返すことが
  あり(479b, 479c, 484b, 484d 等)、`unresolved` の cost ギャップで
  部分結果と正しく標識されている点は健全性上評価できる。
- ext 群の「有用」判定は 0/12。proconio 互換経路の reader 要約
  モデル化は未実装であり、W2/モデル拡張の対象。

### 4.3 S0 回帰の総括

S0 基準経路(std のみ)は「入口の一括読み取り認識」までは動作するが、
**Spec 個数制約との trip 照合が実コードでほぼ成立せず**、binding が
全問 partial に留まる。この段階の不完全さが下流の inference で
`unknown` 費用に伝播し、有用な上界 0 件の主要因になっている。
§12.4 の「S0 の必須経路を満たさない場合は P2 を完了扱いにしない」
に照らし、P2 は未完了として扱うべき状態である。

## 5. 失敗分類(§12.4)

| 分類 | 問数 | 該当 |
|---|---|---|
| 抽出/frontend | 2 | abc483_e(LLBC 再帰上限超過: `recursion limit exceeded at line 1 column 7842082`)、abc486_e(charon コンパイル診断 3 件。mutekichi 側依存のワークスペース再構成差異が疑われる) |
| binding(+model) | 7 | ext 完了組: 478e, 479b, 479c, 479d, 479e, 481e, 484d — proconio 等の opaque I/O で entry trace 不成立 |
| binding→inference | 19 | std 完了組全て — binding partial(trip_unverified 主因)→ main 費用が unknown/部分上界に留まる |
| inference/optimization | 12 | タイムアウト組: 477b, 477e, 480c, 480d, 480e, 482b, 482e, 483d, 484c, 484e, 485d, 486d(うち ext 3 問は binding failed も併存) |

補足:

- タイムアウト組はいずれも resource 段(`analyze_program`)での
  非停止・爆発であり、抽出・binding までは完了している
  (中間 JSON に binding 結果が残る)。完了組の resource 時間は
  中央値 29 ms だが裾が重く、abc478_d 76 s・abc479_e 81 s を要した。
- CLI `ac analyze source` 経路にはタイムアウトがなく、実問題では
  650 秒超のブロック後に run registry 喪失を確認した。デーモン常駐で
  無制限にメモリを消費し得るため、resource-efficiency 方針上の
  運用リスクとして記録する(§6)。
- 推論規則・ライブラリモデル単位の更に細かい原因(BTreeSet/HashMap/
  BinaryHeap/VecDeque のコスト契約、ジェネリック+クロージャ、
  償却ヒープ等)は #122 §7 のリスクタグと対応するが、本評価の粒度では
  上記 4 分類に集約した。個別の規則修正は P3 の対象。
- 抽出段 2 件の事後調査(追記、PR #219): abc483_e は serde_json の
  再帰上限 128 を実 LLBC(深さ 138)が超過した製品側欠陥で、
  `Llbc` パースと lowering の生 `Value` パースを `serde_stacker`
  併用の無制限デシリアライズに変更して修正。abc486_e は同一入力
  (Cargo.toml/Cargo.lock/src 完全一致)・同一 charon・同一環境で
  再実行すると抽出〜resource まで完走し、評価時の charon 診断 3 件は
  再現不能。評価ハーネス側の一過性環境フレーク(cargo/rustc の
  リソース競合等)と判断し、製品修正は `CompileFailed` の `Display`
  に診断概要を残す可観測性改善のみ。stderr_tail はエラーに保持
  されていたがドライバが `to_string()` のみ記録したため失われた
  点も、診断が今後記録されるようになったことで解消。

## 6. 性能・メモリ

### 6.1 段階別時間(40 問、ウォーム `.llbc` キャッシュ含む実測)

| 段階 | min | 中央値 | max |
|---|---|---|---|
| snapshot | 0 ms | 0 ms | 351 ms |
| spec 再構成 | 6 ms | 18 ms | 814 ms |
| extraction(Charon+lowering) | 61 ms | 633 ms | 12,755 ms |
| interpret(binding 入力) | 0 ms | 3 ms | 18 ms |
| bind(Spec 結合) | 0 ms | 0 ms | 1 ms |
| resource(`analyze_program`) | 3 ms | 29 ms | 81,336 ms / >300 s ×12 |

- extraction の max は ext 側の `charon cargo`(依存クレート含む
  cargo プロジェクト)による。std 側中央値は約 0.6 s 前後。
- `.llbc` キャッシュ: 評価用 `XDG_STATE_HOME` 配下に **約 919 MB /
  40 問**(問題あたり 1.2–12.2 MB の LLBC に std/core/alloc 到達本体を
  含む、#188 §3 と同傾向)。問題ごとの独立キャッシュキーであり、
  共有部分の重複排除はない。コーパス規模では GB 級になる点は
  resource-efficiency 観点で記録に値する。

### 6.2 メモリ

- 完了組の代表 3 問(std)で `/usr/bin/time -l` 実測: peak RSS
  **107–126 MB**(ドライバ+解析、`.llbc` キャッシュヒット時)。
- タイムアウト中の観測値(ps 標本): abc477_b 約 **4.8 GB**、
  abc477_e 約 **3.7 GB**、abc479_e 約 **2.6 GB**(60–110 秒時点)。
  resource 段は式サイズ・探索状態が無制限に膨らみ、上界・下限・
  打ち切りのいずれもない。並列 3 実行で計 ~10 GB 超を観測した。
- CLI 常駐デーモン経路では同処理がタイムアウトなしに走るため、
  実運用でのメモリ暴走リスクはドライバ計測より深刻。

## 7. 実用受入スライスの確認状況

Issue の「実用受入: 実問題取得→自動Spec→std-only I/O骨格→既存解答→
静的解析→有限上界→TUI/JSON 同一結果の一連」に対する確認状況:

| 工程 | 状況 |
|---|---|
| 実問題取得→自動 Spec | ✓ 実 CLI `analyze spec build` で 40/40 |
| std-only I/O 骨格 | 本評価の対象外(P1/W2 範囲)。`ac analyze io` の骨格生成は未検証 |
| 既存解答→静的解析 | ✓ 38/40(ドライバ経路。CLI `analyze source` は §1.1 の理由で未完) |
| 有限上界 | ✗ 有用な上界 0/40 |
| TUI/JSON 同一結果 | 未検証(CLI source 解析が実問題で完了しないため) |

## 8. 結論と §12.4 提案

**P2 受入ゲートは不合格**(C/D 有用な自動上界 0/20 < 10/20)。
一方で失敗は一様ではなく、段階別に性質が異なる:

1. **binding/trip 照合の未成立が支配的**(std 28 問全て partial、
   `trip_unverified` 131 件)。ループ反復回数を Spec の個数制約と
   結び付ける検証が実コードの典型パターン(カスタムスキャナ経由の
   入力値→ループ境界)で機能していない。これは**修正可能な欠陥の
   可能性が高い**(照合ヒューリスティックと Spec count 式の対応付け、
   スキャナ API の trip 契約モデル)。
2. **resource 段の非停止・メモリ爆発**(12/40 が 300 s 超、最大
   ~5 GB)。式の無制限展開と打ち切り欠如は**構造的欠陥**であり、
   予算・ワイドニング・部分結果返却の実装が先決。
3. **ext/proconio の opaque I/O**(10 問 failed)は設計上の既知範囲。
   S0 必須経路ではないが、reader 要約モデルなしでは ext 群の
   上界は原理的に出ない。
4. **抽出 2 件**は個別対処可能(LLBC 再帰上限、charon 診断)。

§12.4「特定の修正可能な欠陥なら再実証し、構造的限界なら注釈
ベース解析や対応断片の縮小を提案する」に従い、以下を提案する:

- **再実証(優先)**: binding の trip 照合を強化し、std 群で
  `complete` binding と main の input-symbol 入り上界が出るかを
  同一コーパスで再測定する。成功しても resource 段の予算化
  (時間・式サイズ・メモリ上限と安全な打ち切り→部分結果返却)が
  前提。これらは「特定の修正可能な欠陥」であり、R1/R2 の自動化を
  維持したまま再挑戦できる。
- **縮小の検討**: trip 照合が本質的に困難と判明した場合、当面の
  対象を「ループ上界がリテラル/局所式で決まる断片」(例: 固定長
  走査、定数回ループ、B 問の単純構造)に限定し、値依存ループを
  Opaque/未対応と明示する縮小版 P2′ を提案する。自動化の要求を
  暗黙に放棄せず、対応断片を明示する形での縮小である。
- **中止判断の材料**: 上記再実証でも C/D 有用上界が半数未満なら、
  §12.4 に従い注釈ベース解析または断片縮小へ移行すべきである。
  現時点の 0/20 はその判断を早める強い証拠である。

なお、helper/ライブラリ関数単位では `upper_bound`/`interval` の
健全な部分結果が広く得られており(全 BoundResult 中
`upper_bound` 742・`interval` 212・`unknown` 168)、解析器の基盤自体は
部分結果を安全に返せている。問題は「エントリ費用への合成」が
成立しない点に集中している。

## 9. 再現方法と既知の限界

- 標本・対応表: #122 §1.3/§3/§4(ピン留め SHA)。コード本文は
  git 管理外 `.tmp/ra2-eval/refs/` にのみ存在(LICENSE なしの
  mapapt/mutekichi は再配布しない)。
- ワークスペース: `.tmp/ra2-eval/ws/<contest>/<problem>/` に
  `contest join` 済みの Cargo プロジェクトとして再構成し、参照
  ソースを `src/main.rs` に配置、外部依存は各参照リポジトリの
  ピン値で `Cargo.toml` に記述(paruma/mutekichi のプロジェクト構造を
  単一バイナリに平坦化した点は忠実性の限界)。
- ドライバ: `.tmp/ra2-eval/driver/`(`ra2-eval-driver`)。
  実行は `AC_CHARON`・`XDG_STATE_HOME` を設定し
  `timeout 300` 付きで全 40 問を並列 3 で実施。
  生データ: `.tmp/ra2-eval/results/driver/*.json`、
  Spec: `.tmp/ra2-eval/results/spec/`、集計スクリプト:
  `.tmp/ra2-eval/analysis/summarize.py`。
- 既知の限界:
  - 「有用」の定義(§1.2)は本評価での運用基準であり、設計書の
    最終的な判定基準ではない。部分結果を有用に数える緩い基準でも
    C/D は最大 3/20(ext の部分上界のみ)であり、結論は変わらない。
  - 参照解の正しさ(AC 判定)は未検証(#122 §5.4 と同じ留保)。
  - `upper_bound*` の unresolved ギャップの重さは問題ごとに異なり、
    「あと少しで有用」という問題もあり得るが、§12.3 の全体結果
    要件を満たさない以上はカウントしない。
  - タイムアウト 12 問は 300 s での打ち切りであり、理論上は
    有限時間で完了する可能性を排除しない(ただし CLI 経路の
    650 s 超ブロック実績から、実用上は非終了とみなすのが妥当)。
  - メモリ計測は代表値の標本であり、全問の peak RSS を網羅していない。

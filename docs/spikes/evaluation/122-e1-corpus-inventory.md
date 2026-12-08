# E1 机上棚卸し: 静的資源解析コーパス 40 問

Issue #122 / 親 Issue #117 / 設計書 `docs/requirements/static-resource-analysis-design-v0.2.1.md`(branch `117`, PR #128)§12.1 E1 の成果物。実測解析成功率ではなく、固定標本に対する机上見通しの証拠を記録する。

## 1. 標本の固定と再現方法

### 1.1 標本

- コンテスト: **ABC 477〜486 の直近開催 10 コンテスト**(2026-09-26 〜 2026-11-28 開催。`ac contest list` で確認)。
  - abc477 = UNICORN Programming Contest 2026、abc481 = SMBC Programming Contest #2 を含むが、いずれも通常の ABC 形式(A〜Ex)であることを問題ページで確認済み。
- 各コンテストの B/C/D/E、計 **40 問**。問題 ID は `abcNNN_x` 形式。
- **学習用**: abc477〜abc481(20 問)。**評価用**: abc482〜abc486(20 問)。設計書 §12.1 の「学習用と評価用を分離」に従い、コンテスト単位で分割した。E4 の抽出評価で評価用を盲検に使うことを想定する。

### 1.2 取得方法と取得日

- 取得日: **2026-11-29**(JST)。
- 問題文: `https://atcoder.jp/contests/abcNNN/tasks/abcNNN_x` をブラウザ UA 付き `curl` で取得。40/40 が HTTP 200 であることを確認済み(生 HTML は `.tmp/tasks/` に保存、git 管理外)。
- 参照コード: 以下の公開 GitHub リポジトリを `git clone --depth 1` で取得し、**HEAD コミットにピン留め**した。生ファイルは `.tmp/refs/` に保存(git 管理外)。

| 略号 | リポジトリ | ピン留め SHA | ライセンス | 取得コミット日時 |
|---|---|---|---|---|
| `mapapt` | https://github.com/mapapt/atcoder | `43351cb92aa837cdd736f217081f3d893f6619ba` | **LICENSE ファイルなし**(無許諾=全著作権留保。参照・リンクのみでコードは再配布しない) | 2026-11-28 |
| `paruma` | https://github.com/paruma/atcoder_rust | `7f9ffd12c53689fab46e0149f0b252f867a04631` | **CC0-1.0** | 2026-11-28 |
| `mutekichi` | https://github.com/mutekichi/atcoder_rust | `c67e86dd29540b9d0bf3e883f480789276d9a979` | **LICENSE ファイルなし**(同上) | 2026-11-28 |

- 問題文の著作権は AtCoder に帰属する。公開ページの閲覧のみで、アクセス制限の回避は行っていない。
- AtCoder の提出コードは匿名では閲覧できないため(提出一覧がログイン要求)、参照コードは「問題ごとの解答を公開している well-known な個人リポジトリ」から採った。正しさ(AC 判定)は各リポジトリの運用に依存し、本棚卸しでは未検証として扱う。

### 1.3 コードパス規約

表中の `src` 列はピン留め SHA 時点のリポジトリ内パス。全文 URL は `https://github.com/<repo>/blob/<sha>/<path>` で再構成できる。

- `mapapt`: `abc4xx/abc4<十の位>x/abcNNN/abcNNN_<L>/src/main.rs`(例: abc480_b → `abc4xx/abc48x/abc480/abc480_b/src/main.rs`)。各問題は独立 Cargo パッケージで `[dependencies]` は空。I/O はファイル内に埋め込まれた自作 `StdIo`(stdin 全文 `read_to_string` + `split_whitespace` + `parse`)を使う **標準ライブラリのみのコード**。
- `paruma`: `src/contest/2026/abcNNN/<L>/<L>.rs`。proconio の `input!` マクロ + `print_vec` 等の自作テンプレート + itertools / ac-library-rs / rustc-hash(FxHashMap)/ mylib を使う **外部クレート依存コード**。
- `mutekichi`: `src/abc/abc486/e.rs`。proconio + itertools 等の外部クレート依存コード。

## 2. 分類軸の定義

### 2.1 I/O 層別(§12.1「標準I/Oコードと外部クレートコードを層別化」)

- `std`: 標準ライブラリのみ(`std::io` の read_to_string/read_line + split_whitespace/parse、自作スキャナ)。S0 の基準経路に対応。
- `ext`: 外部クレートに依存(proconio の `input!`/`fastout`、ac-library-rs のセグメント木・SCC、rustc-hash、itertools、mylib 等)。proconio は「選択可能な互換経路」であり基準経路の代替ではない(§0 改訂の位置付け)。

### 2.2 参照コスト級(本棚卸しで定義した机上分類)

時間計算量について、参照解法を読んで独立に付けた漸近級。空間は `O(…)` で併記。

| 級 | 意味 |
|---|---|
| O(1) | 入力サイズに依らず定数(固定サイズ走査等) |
| O(N) / O(N+M) 等 | 入力要素数に線形 |
| O(N log N) | 整列・平衡木・ヒープ・二分探索を含む準線形 |
| O((N+Q) log N) 等 | クエリ型の対数付き |
| O(N·M·L) 等 | 入力値・文字列長を含む多重ループ(上界は問題制約依存) |
| O(N²) | 二重ループ・二次元 DP |
| O(N³) | 三重ループ(小さい N 前提) |
| O(2^N) | 部分集合・全列挙(N の上界が小さい前提) |
| 指数/未束縛 | ループ回数が入力・数学的条件に依存し、静的に有界級を付けにくいもの |
| 不明瞭 | 上記に単純分類できないもの(償却・再帰・ライブラリ内部依存) |

### 2.3 リスク分類タグ(§12.4・§13 のリスクを棚卸し用に圧縮)

- `ovf`: 整数幅・overflow(i32/u32/i64/usize の選択、`usize::MAX` センチネル、境界近い総和)。
- `term`: 終了性・ループ停止の証明が必要(`for i in 0..` の暗黙上界、`loop`、値依存の反復回数)。
- `opaque`: 未知呼出・外部クレート/マクロの内部(proconio `input!`、ac-library、mylib、ジェネリック+クロージャ)。
- `amort`: 償却計算量・stale エントリ・二重計上の可能性(ヒープの遅延削除、集合の反復中クリア等)。
- `hash`: HashMap/HashSet の期待コストと決定的最悪の区別(§7.4)。
- `recur`: 再帰深度・スタック(深い木・連鎖)。
- `proto`: 入出力プロトコル(複数ケース、特殊出力形式、末尾空白等)の結合ずれ。
- `cstr`: 問題制約の抽出・検証への依存(値域・上界がコスト級の前提)。
- `order`: 反復順序への依存(HashMap の走査順、SCC 番号順、タイブレーク)。
- `mem`: 空間計算量・MLE リスク(大きな DP 表・全入力保持)。
- `worst`: 参照解自体の最悪計算量が入力制約上で実用的でない可能性。

### 2.4 見通し評価

「適格な仮定の範囲で実用的解析規則の見通しがあるか」の机上評価。

- `◎` 既存規則の想定内(線形走査・単純整列・二分探索・定型 DP で、局所仮定のみで導出可能と読める)
- `○` 局所的な検証可能仮定 + 限定規則で見通しあり(例: HashMap は期待/最悪を分離して記録、BTreeMap 範囲クエリのコスト契約)
- `△` 追加の非自明な規則または外部契約が必要(償却ヒープ、powerset 反復、セグメント木契約、SCC+緩和順序、再帰+高階関数)
- `×` 現行の規則体系では見通しが立たない(指数的列挙、数学的停止性が非線形、参照解の最悪計算量が破綻)

## 3. 棚卸し表(学習用: abc477〜481)

src 列の略号は §1.3。`mapapt@43351cb`、`paruma@7f9ffd1`、`mutekichi@c67e86d`。

| 問題 | タイトル | src | I/O | 参照コスト(T / S) | 主要構成 | 必要な仮定 | リスク | 見通し |
|---|---|---|---|---|---|---|---|---|
| abc477_b | B - Standing Outliers | mapapt `abc4xx/abc47x/abc477/abc477_b/src/main.rs` | std | O(N log N) / O(N) | `(値,添字)` の sort + 隣接走査 | 整列契約、u32 差分の非負 | ovf(軽) | ◎ |
| abc477_c | C - Range Search Query | mapapt `…/abc477_c/src/main.rs` | std | O(\|S\|·\|T\| + Q log \|S\|) / O(\|S\|+Q) | 前処理で一致開始位置を BTreeSet に挿入、各クエリ `range` で存在判定 | \|T\|≤10(制約)、BTreeSet::range のコスト契約 | cstr, opaque(軽) | ○ |
| abc477_d | D - Masking Tape | mapapt `…/abc477_d/src/main.rs` | std | 最悪 O(N·Q)・実用上準線形 / O(N) | クエリを逆順に再生、tile/notile の 2 HashSet をトグル、色変更時に notile 全走査 | 色変更回数と集合サイズの償却関係(自明でない) | amort, hash, worst | △ |
| abc477_e | E - Wheel Distance | mapapt `…/abc477_e/src/main.rs` | std | O((N+E) log N) / O(N) | 自作 `Graph`(BTreeSet 辺集合)+ `dijkstra`(BinaryHeap 遅延)+ 累積和、Q クエリは O(1) | 多始点ダイクストラの初期条件、ジェネリック+クロージャの `update` のコスト | opaque, term, amort | △ |
| abc478_b | B - Topping | mapapt `…/abc478_b/src/main.rs` | std | O(N³) / O(1) | 三重ループ全列挙、`u64` 最大化 | N≤100 の制約がループ上界の前提(Tier2) | cstr, ovf(軽) | ◎ |
| abc478_c | C - Sort Subarray | mapapt `…/abc478_c/src/main.rs` | std | O(N) / O(N) | 反転区間の特定 + `partition_point` で境界計算 | permutation 性(A_i≤N の並び)を使わない単純走査であること | proto(出力 Yes/No) | ◎ |
| abc478_d | D - Range Set Insertion Query | mapapt `…/abc478_d/src/main.rs` | std | O((N+Q) log Q) / O(Q) | イベントを `(位置, 開閉, X)` に展開→sort→スイープ、HashMap で X 別カウント | 同一位置の開閉順序(sort が安定でない点を `(l,true)`/`(r,false)` で処理) | hash, order, term(軽) | ○ |
| abc478_e | E - lt and le | paruma `src/contest/2026/abc478/e/e.rs` | ext | O((N+Q) α) 相当 / O(N+Q) | SCC(ac-library `acl_scc`)で縮約→辺を HashMap で重複除去→`ans_group` を 1 パス緩和 | SCC の群番号がトポロジカル順であること、HashMap 反復順が結果に影響しないこと | opaque, order, term | △ |
| abc479_b | B - Longest Rainy Streak | paruma `src/contest/2026/abc479/b/b.rs` | ext | O(N) / O(N) | `dedup_with_count` で 'R' 連続長の最大 | proconio `input!` の消費契約(外部経路) | opaque | ○ |
| abc479_c | C - Bento Packing | paruma `src/contest/2026/abc479/c/c.rs` | ext | O(2^N · N) / O(2^N) | `powerset()` 全列挙 + filter_map で体積制約下の美味しさ最大 | N≤20 の制約が指数上界の前提 | opaque, cstr, worst | △ |
| abc479_d | D - Back and Forth Distance | paruma `src/contest/2026/abc479/d/d.rs` | ext | O((N+Q) log N) / O(N) | 2 本の `RangeMinSegtree`(ac-library)で各クエリ 4 経路の min | セグメント木の get/range_min コスト契約、sentinel 1e12 の挿入 | opaque, ovf(i64 加算) | △ |
| abc479_e | E - Cut and Add | paruma `src/contest/2026/abc479/e/e.rs` | ext | O(N) / O(N) | 木の重心 + 辺→添字 HashMap + 根付き木 DP | `rec` の再帰深さが N=2e5 に達し得る(スタック) | recur, opaque, proto(出力形式) | × |
| abc480_b | B - Invalid Vote | mapapt `…/abc480_b/src/main.rs` | std | O(N·M·L) / O(N) | 全 (候補,投票) 組で編集距離≤1 判定の三重ループ | 文字列長 ≤10、N,M≤100 の制約 | cstr | ◎ |
| abc480_c | C - Self-Stopping Shower | mapapt `…/abc480_c/src/main.rs` | std | O(N log N) / O(N) | `BinaryHeap<Reverse>` で時刻昇順にボタンを消化し必要回数を加算 | ヒープが時刻順に出ること、`k,c` の除算切上げ | ovf(軽:u32) | ◎ |
| abc480_d | D - Concatenation of Prefixes | mapapt `…/abc480_d/src/main.rs` | std | O(N + Q log N) / O(N) | 二重累積和 + `blen` 二分探索で各クエリ O(log N) | `i64` 総和が 1e18 級に達し得る(境界近い) | ovf, term(軽) | ○ |
| abc480_e | E - Product-Bounded AP | paruma `src/contest/2026/abc480/e/e.rs` | ext | 指数/未束縛(数学的に N≤1e18 までループ) / O(1) | `for a0 in 1..`/`for d in 1..`/`for n in 3..` の三重ループ + `bin_search`、`checked_mul` で積打ち切り | ループ終了が積の単調性と `checked_mul` の None 化に依存(非線形) | term, opaque, worst | × |
| abc481_b | B - Polyline | mapapt `…/abc481_b/src/main.rs` | std | O(N) / O(1) | 折れ線の上下変化で y=K を跨ぐ区間を計数 | 有理数座標を整数の大小のみで処理する問題構造への依存(解釈が必要) | cstr | ◎ |
| abc481_c | C - Bank Accounts | mapapt `…/abc481_c/src/main.rs` | std | O(Q·L) 期待 / O(Q) | `HashMap<String,usize>` で名前→ID 寄せ | ハッシュ期待コストの区分(§2.2 の derivation=estimate 相当) | hash | ○ |
| abc481_d | D - Autopilot | mapapt `…/abc481_d/src/main.rs` | std | O(N+M) / O(N) | 0-1 BFS(VecDeque、コスト0辺は前・1辺は後)+ `BTreeSet` 隣接 | 0-1 BFS の正当性(辺重み 0/1)、`usize::MAX` 未到達センチネル | term, ovf(軽) | ◎ |
| abc481_e | E - Most Brilliant Starry Sky | paruma `src/contest/2026/abc481/e/e.rs` | ext | O(ΣN log N) / O(ΣN) | テストケースごとに偏角ソート + 二分探索で最大同一直線集合 | `outer_product`(i128?)のオーバーフロー、ソートキー `argcmp` | ovf, opaque | △ |
| abc482_b | B - Blank Bingo | mapapt `…/abc482_b/src/main.rs` | std | O(1) / O(1) | 5×5 固定走査 | なし(固定サイズ) | — | ◎ |

## 4. 棚卸し表(評価用: abc482〜486)

| 問題 | タイトル | src | I/O | 参照コスト(T / S) | 主要構成 | 必要な仮定 | リスク | 見通し |
|---|---|---|---|---|---|---|---|---|
| abc482_c | C - Band Count | mapapt `…/abc482_c/src/main.rs` | std | O((N+Q) log N) / O(N) | H,W≤1e9 を BTreeMap で座標圧縮→累積和→`range` クエリ | 圧縮後の順位対応、BTreeMap::range のコスト契約 | opaque(軽) | ◎ |
| abc482_d | D - Wannabe Zombie | mapapt `…/abc482_d/src/main.rs` | std | O(N) / O(1) | 各 k の答えを隣接差の式で閉形式、`u64` 除算 | X が偶数・狭義単調の制約(式の前提) | ovf(軽:u64) | ◎ |
| abc482_e | E - Diameter Endpoint Colors | paruma `src/contest/2026/abc482/e/e.rs` | ext | O(N + Σ色)≈O(N) / O(N) | 木の直径(mylib `tree_diameter_no_weight`)→BFS 距離→色別部分木カウント | mylib 関数群のコスト契約、BFS の訪問順 | opaque, order | × |
| abc483_b | B - Flip Card Stack | mapapt `…/abc483_b/src/main.rs` | std | O(ΣK_i) / O(N) | VecDeque の回転シミュレーション(表裏反転) | K_i≤N≤100, Q≤100 → ΣK_i≤1e4 の制約依存上界 | term, cstr | ◎ |
| abc483_c | C - Second Choice Election | mapapt `…/abc483_c/src/main.rs` | std | O((N+M) log(N+M)) 償却 / O(N+M) | 候補ごとに遅延 BinaryHeap、stale エントリを pop で読み飛ばし | stale エントリの総 pop 回数が push 回数で抑えられる償却論法 | amort, hash, term | △ |
| abc483_d | D - Glitchy Robot | mapapt `…/abc483_d/src/main.rs` | std | O(N) / O(N) | 後ろからの累積 min/max で符号反転後の到達範囲を更新 | i64 の累積(±1e9×2e5=2e14 で安全) | ovf(確認済) | ◎ |
| abc483_e | E - Typo Pairs | paruma `src/contest/2026/abc483/e/e.rs` | ext | O(N·M²) / O(N·M²) | `*` ワイルドカード版を HashMap(FxHashMap)で集計、M≤6 でパターン数限定 | M≤6 の制約、`[u8;6]` キーのハッシュ | opaque, hash, cstr | ○ |
| abc484_b | B - Nineball | mapapt `…/abc484_b/src/main.rs` | std | O(K log K) / O(K) | sort + 先頭確認のみ | K≤9 | — | ◎ |
| abc484_c | C - Move One Card | mapapt `…/abc484_c/src/main.rs` | std | O(N) / O(N) | `sub`(最初の相違位置)を高々数回呼ぶ | `for i in 0..` がスライス長で暗黙終了すること | term | ◎ |
| abc484_d | D - Move One Card Left | paruma `src/contest/2026/abc484/d/d.rs` | ext | O(N) / O(N) | HashMap<i64,usize> で重複値の出現回数を差し引き計数 | proconio `input!` 消費契約(外部経路) | opaque, hash | ○ |
| abc484_e | E - Subsegment Sum Finder | paruma `src/contest/2026/abc484/e/e.rs` | ext | O(N log N) / O(N) | 累積和 + `FenwickTreeSparseMultiset`(mylib)で区間内個数を順次計数 | フェニックの count_in_range/insert コスト契約、i64 累積和(≤3e17) | opaque, ovf(境界) | △ |
| abc485_b | B - Faucets and Drains | mapapt `…/abc485_b/src/main.rs` | std | O(N·M) / O(N) | 行/列の 'x' 探索、解が一意の制約を利用 | 文字列入力を `String` で受け `chars()` 反復 | proto(軽) | ◎ |
| abc485_c | C - Different Neighbor | mapapt `…/abc485_c/src/main.rs` | std | O(N) / O(N) | 同色連続区間を前計算し各点の最近異色距離を min で算出 | `usize::MAX` を「なし」センチネルに使用 | ovf(軽) | ◎ |
| abc485_d | D - ABC\|ABC\|ABC | mapapt `…/abc485_d/src/main.rs` | std | O(N) / O(1) | 三種そろい区間の両端を前後走査で特定し、スライド窓で積算 | `ans` が N² 級(usize で安全圏) | term(loop+break 構造) | ◎ |
| abc485_e | E - Colorful Route | mapapt `…/abc485_e/src/main.rs` | std | 指数的(全パス DFS+訪問集合) / O(N) | `sub` が再帰的に全単純パスを列挙し最小コストを返す | パス列挙が停止すること(vis で戻る)は証明可能だが回数は指数的 | recur, worst, term | × |
| abc486_b | B - Player Substitution | mapapt `…/abc486_b/src/main.rs` | std | O((N+M) log N) / O(N) | `BTreeSet` で出場選手集合を更新 | BTreeSet::remove/insert コスト契約 | opaque(軽) | ◎ |
| abc486_c | C - Skip Lighting | mapapt `…/abc486_c/src/main.rs` | std | O(N log N) / O(N) | 'o' 位置を BTreeSet に入れ、貪欲に k 刻みで除去 | 各外側反復が最低 1 要素を除去→高々 N 回、内側の失敗走査は O(N) | term, amort | ○ |
| abc486_d | D - Monsters | mapapt `…/abc486_d/src/main.rs` | std | O(N²) / O(N²) | `dp[lv][i]` の二重ループ DP(N≤6000) | dp 表が (N+1)×N×usize ≈ 288MB(N=6000) — MLE 境界 | mem, ovf(usize::MAX センチネル) | ○ |
| abc486_e | E - Increasing Walk | mutekichi `src/abc/abc486/e.rs` | ext | O(M log M + M·?) / O(M) | コスト値を座標圧縮し降順に辺を処理、`max_costs` DP + BTreeMap で遅延更新 | 圧縮順序と辺処理順の対応、BTreeMap の反復 | opaque, order | △ |

## 5. 集計

### 5.1 I/O 層別

| 層 | 問題数 | 内訳 |
|---|---|---|
| std(標準ライブラリのみ) | **28** | mapapt 全 28 問 |
| ext(外部クレート) | **12** | paruma 11 問 + mutekichi 1 問(abc486_e) |

- C/D 20 問の内訳: std 17 問、ext 3 問(abc479_c, abc479_d, abc484_d)。

### 5.2 参照コスト級の分布(40 問)

| 級 | 問数 | 例 |
|---|---|---|
| O(1)〜線形(O(N)/O(N+M)/有界反復) | 16 | 482_b, 483_d, 485_c, 485_d, 481_d, 479_e(再帰)等 |
| 準線形(O(N log N)/O((N+Q) log N)・償却含む) | 13 | 477_b, 480_c, 482_c, 483_c, 486_b 等 |
| 入力値・制約依存の多重ループ | 5 | 478_b(O(N³)・N≤100), 480_b, 483_b(ΣK_i), 483_e(N·M²), 485_b |
| O(N²)(時間+空間) | 1 | 486_d(DP 表) |
| 指数的列挙・全探索 | 2 | 479_c(O(2^N)・N≤20), 485_e(指数的パス列挙) |
| 未束縛・最悪爆発の疑い | 2 | 480_e(数学的ループ境界), 477_d(最悪 O(N·Q)) |
| 要追加規則で分類保留 | 1 | 486_e(圧縮+コスト別 DP、準線形寄り) |

### 5.3 C/D ゲート評価(暫定基準: 20 問中 60%以上)

見通し `◎`/`○` を「適格な仮定の範囲で実用的解析規則の見通しあり」、`△`/`×` を「見通しなし/非自明規則が必要で保留」として集計。

| 区分 | ◎ | ○ | △ | × | ◎+○ |
|---|---|---|---|---|---|
| C(10 問) | 5(478c,480c,482c,484c,485c) | 3(477c,481c,486c) | 2(479c,483c) | 0 | **8** |
| D(10 問) | 4(481d,482d,483d,485d) | 4(478d,480d,484d,486d) | 2(477d,479d) | 0 | **8** |
| **計** | 9 | 7 | 4 | 0 | **16/20 = 80%** |

- 暫定基準 60%(12/20)に対し **80%** で机上見通しは成立。ただし以下の留保を明記する:
  - `△` の 4 問はいずれも「不可能」ではなく「追加規則が必要」: 479c は powerset 反復+2^N 上界、483c は償却ヒープの stale 読み飛ばし、477d は償却困難で最悪 O(N·Q)、479d は ac-library セグメント木契約。
  - ext 3 問(479c,479d,484d)は proconio `input!` の消費契約を「選択可能な互換経路」としてモデル化できた場合のみ見通しに算入。S0 基準経路(std のみ)では対象外。
  - 477d は解析規則自体は存在するが導出される上界が O(N·Q) と弱く、「有用な上界」の判定は P2 の実測評価に委ねる。
  - E 問題は見通し `×` が 4 問(479e 再帰深度、480e 数学的停止性、482e ライブラリ多相、485e 指数的 DFS)。E4/E5 や P3 の優先度付けに使える失敗分類として記録した。

### 5.4 標本の偏りと限界(正直な申告)

- **参照コードの著者偏り**: mapapt は 1 作者のテンプレート(STD の `StdIo` 埋め込み)に統一されており、「std-only だが別スタイル」(直接 `stdin().read_line`、`split_whitespace` インライン、iterator 消費)の多様性は本標本では薄い。paruma 側は proconio+itertools のモダンな記法に偏る。R5(名前・スタイル非依存)の検証には別途多様なコードが必要。
- **ライセンス**: mapapt/mutekichi は LICENSE 未宣言。パブリックな閲覧・リンクのみでコード本文は本リポジトリに複写していないが、再利用時は各自の判断が必要。paruma は CC0-1.0 で問題なし。
- **正しさ未検証**: 参照解が実際に AC かは未確認(paruma の abc486_e はスタブ `println!("{}", -2)` で、mutekichi 版に差し替えた経緯を §6 に記録)。
- **取得不能だったもの**: AtCoder 公式解説の Rust コード(公式解説は主に C++)、他人の提出コード(匿名では閲覧不可)。本標本は「個人の公開解答リポジトリ」に依存する。
- **時点依存**: 標本は 2026-11-29 時点の HEAD。問題ページ・リポジトリは更新され得るため、再現にはピン留め SHA を使うこと。

## 6. 取得上の問題と対処記録

- `paruma` の `src/contest/2026/abc486/e/e.rs` はコンテスト直後で未実装のスタブ(`let ans = -2_i64;`)だったため、参照コードとして不適と判断し、`mutekichi/atcoder_rust` の `src/abc/abc486/e.rs`(proconio+itertools、実装あり)に差し替えた。差し替え先も AC 未検証。
- `mapapt` は abc479・abc484_d/e を未収録(作者が未挑戦と思われる)。その 3 問は paruma で代替し、層別が ext に寄った。これは「標準I/Oコードが存在しない」のではなく「本標本の参照ソースに std 版が無い」だけである点に注意。
- AtCoder の問題ページは CloudFront 経由で UA 無し curl が 403 になるため、ブラウザ UA を付けて取得した。`/contests/*/submissions` は 302 でログインへリダイレクトされ、匿名ではコードを取得できないことを確認した。

## 7. 後続への示唆(E2 以降)

- S0 基準経路(std のみ)の実対象としては、本標本の 28 問がそのまま使える。特に `mapapt` の `StdIo` は「全入力を `read_to_string` で一括保持→`split_whitespace` で遅延 `parse`」という典型的な独自スキャナで、§6.2 の入力カーソル/reader 要約の良い試験台になる。
- `BTreeSet`/`BTreeMap` の `range`・`partition_point`・`BinaryHeap`・`VecDeque`・再帰 DFS・ジェネリック+クロージャ(E477_e)が頻出し、P2 の「限定ループ・関数・iterator の自動解析」の対象構造をそのままカバーする。
- `HashMap`/`HashSet` が 8 問(477d,478d,481c,481d,483c,484d,485e,486c)に出るため、期待/最悪の分離(§7.4)は必須機能。
- 値依存コスト(483_b の ΣK_i、480_e の数学的ループ境界)と償却(483_c,477_d,486_c)は「入力値に依存するコスト式」(R1)の試金石になる。
- proconio `input!` は 12 問で共通の入口パターンであり、互換経路として 1 つの reader 要約をモデル化すれば横断的に効く。

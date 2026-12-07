# Spike 11: AHC 公式ツール形式と評価契約

- Issue: #11(P0 スパイク)
- 調査日: 2026-11-29
- 位置づけ: ADR-0004「外部エンジンへの委譲」の AHC 評価部分の調査結果。
  Heuristic Engine の実行契約を設計するための入力であり、委譲先の最終選定は
  本書を根拠に別 ADR で行う。

## 1. 調査対象と方法

実際に配布されたツール ZIP を取得・展開して構造とソースを確認した。
対象は直近の短期・長期コンテストを中心に、形式差をカバーするため古い
コンテストも含めた。ツール ZIP のダウンロード URL は各コンテストの
タスクページ(`https://atcoder.jp/contests/<contest>/tasks/<task>`)に
掲載され、`https://img.atcoder.jp/<contest>/<random>.zip` 形式である。
Windows 用には別途 `<random>_windows.zip`(コンパイル済み `.exe`)がある。

| コンテスト | 期間・形式 | 問題形式 | スコア形式 | 確認した ZIP |
| --- | --- | --- | --- | --- |
| AHC001(2020) | 短期・非インタラクティブ | batch | 絶対(合計) | `ded8fd3366b4ff0b0d7d053f553cdb84.zip` |
| AHC016(2024) | 短期・インタラクティブ | interactive | 相対(最高点比) | `d5f3c281.zip` |
| AHC069(2026-07) | 長期(10 日)・インタラクティブ | interactive | 相対(最高点比) | `AdcJXWH4.zip` |
| AHC073(2026-10) | 短期(4 時間)・非インタラクティブ | batch | 絶対(合計・暫定のみ) | `A21qfZSs.zip` |
| AHC074(2026-10/11) | 長期(10 日)・インタラクティブ・2 部門 | interactive | 絶対→順位スコア | `YAAu43G9.zip` |

AHC075 は 2026-11-29 開催開始直後でツール未公開のため対象外。
形式の経年変化を見るため AHC001〜016 も確認したが、後述の通り
「Cargo プロジェクトとして配布される Rust 製ツール」という大枠は
2020 年から変わっていない。

## 2. ツール ZIP の共通構造

5 件全てで同じ骨格を持つ。

```text
<random>.zip
└── tools/
    ├── Cargo.toml / Cargo.lock   # クレート名は一律 "tools"、edition 2024 が新しい
    ├── README.md (旧コンテストは README.txt / README.ja.txt)
    ├── README.html               # README の HTML 版(ahc001 以降)
    ├── seeds.txt                 # 暫定テスト用 seed の u64 リスト(0..99 が典型)
    ├── in/0000.txt .. in/0099.txt # seed=0-99 の事前生成入力(100 件)
    └── src/
        ├── lib.rs                # 入力構造体・generate/parse_input/parse_output/evaluate
        ├── vis.rs                # 可視化共通部品
        └── bin/
            ├── gen.rs            # 入力ジェネレータ CLI
            ├── vis.rs            # スコア算出 + vis.html(SVG)生成 CLI
            └── tester.rs         # ある場合のみ。対話型の公式ローカルテスタ
```

観測された差分:

- **tester.rs の有無**: 非インタラクティブ問題では tester が無く、
  スコアは `vis` が `Score = N` を標準出力に出す形で取る
  (AHC073)。インタラクティブ問題では `tester` が解答プログラムを
  子プロセスとして対話的に駆動し、スコアを**標準エラー出力**に出す
  (AHC016/069/074)。
- **gen.rs の CLI 差**: 現行は `gen <seeds.txt> [-d dir] [-v]`。
  AHC001 は `gen < seeds.txt`(標準入力)で世代が古い。
  対応オプション(`GenOption`)はコンテスト毎に lib.rs 側で定義される。
- **in/ の命名**: ファイル名は seed 値ではなく **seeds.txt 内の
  行番号の 4 桁ゼロ埋め**(`{:04}.txt`)。`in/0000.txt` は seeds.txt
  1 行目の seed に対応する。seed 値自体は u64 で任意(システムテスト
  用 seeds.txt はコンテスト終了後に sha256 付きで公開される)。
- **in/ の内容(対話型)**: 公開部だけでなく**全ターンのクエリを含む
  完全なトランスクリプト**が入っている。tester がこれを読み、
  公開部→各ターンのクエリを順に解答プログラムへ送る。
  解答プログラムが直接 `in/*.txt` を読む設計ではない。
- **依存**: proconio / rand / rand_chacha / itertools / clap /
  svg / rand_distr。Cargo.lock 同梱でバージョンは完全固定
  (`=x.y.z` 指定)。edition 2024 は AHC073/074、過去は 2021。

## 3. 評価契約(バイナリ単位)

各バイナリは `cargo run -r --bin <name>` または `cargo build --release`
後の `target/release/<name>` として使う。終了コードと出力の扱いは
以下の通り(ソース確認済み)。

### gen(入力生成)

- 入力: seeds.txt(u64 を 1 行 1 個)、`-d` で出力先(既定 `in/`)
- 出力: `in/{行番号:04}.txt` に入力本文を書き出す。stdout には
  `-v` 指定時のみ CSV メタ情報
- 失敗: seeds.txt が無い/パース不能 → メッセージを stderr に出し
  exit 1
- 契約上の注意: 生成は `generate(seed, &GenOption)` で、
  GenOption は現行テンプレートでは空。コンテストによっては
  パラメータ固定用オプションが lib.rs に実装されている

### tester(対話型のみ存在)

- 起動: `tester <command> [args...] < in.txt > out.txt`
  tester 自身の stdin に**入力ファイル全文**を渡す
- 解答プログラム: tester が spawn し、stdin/stdout をパイプで中継。
  解答側の stdout はそのまま tester の stdout(= out.txt)へ流れる
- スコア: 正常終了時 `Score = <整数>` を**標準エラー出力**に出す
- 異常系:
  - 出力形式違反・範囲外 → エラーメッセージ + `Score = 0`(stderr)、
    解答へ `-1` を送って終了
  - 解答が異常終了 → `Your program terminated abnormally` +
    `Score = 0`、tester は exit 1
  - 対話完了後の余分な出力 → エラー扱い
  - EOF/途中終了 → `Your program has terminated unexpectedly` 等
- **実行時間・メモリは一切計測・強制しない**。TLE/MLE はローカルでは
  検出されない(公式ジャッジ側のみ)。長時間ハングへの対策は
  呼び出し側の責任

### vis(スコア算出 + 可視化)

- 起動: `vis <in.txt> <out.txt> [--no-vis] [-t TURN] [--html FILE]`
- スコア: `Score = <整数>` を**標準出力**に出す
- 異常系: パース失敗・規則違反 → エラー内容を出力した後
  `Score = 0`。**exit コードは 0 のまま**(ファイル入出力失敗時のみ 1)
- `vis.html` に SVG 可視化を書き出す。`--no-vis` でスコアのみ
- 対話型では vis は「記録された出力ログ」に対する再採点・可視化
  用途で、tester の対話実行の代替にはならない

### 共通の失敗理由の分類(実行契約が保持すべきもの)

| 分類 | 検出場所 | 観測されるもの |
| --- | --- | --- |
| 入力/出力パースエラー | lib.rs `read()`/`parse_*` | `Parse error` / `Out of range` / `Unexpected EOF` |
| 規則違反(合法範囲内だが不正) | `State::apply`/`evaluate` | 操作回数超過・盤外移動・不可視紙の移動等、コンテスト固有メッセージ |
| 異常終了・途中終了 | tester/lib exec | `terminated unexpectedly` / `terminated abnormally` |
| 余分な出力 | `finish_output` | `Extra output after the last turn` |
| TLE/MLE | **ローカルツールは検出しない** | ジャッジ側のみ。製品側でタイムアウト管理が必要 |

## 4. スコア形式の分類

問題文の「得点」節から読み取れる軸。ローカルツールが返すのは常に
**絶対スコア(整数)**であり、相対評価はコンテスト側の仕組み。

| 形式 | 例 | ローカルで分かること |
| --- | --- | --- |
| 絶対・合計(最大化) | AHC073: Σ per-case score | 合計値のみ。順位は不明 |
| 絶対・合計(最小化) | AHC074: Σ(2KE+T)→順位スコア | 同上 |
| 相対(最高点比) | AHC016/069: `round(1e9 × 自得点/最高点)` | 他参加者の最高点が必要で**ローカルでは計算不可**。自得点の大小のみ有効 |
| 順位スコア | AHC074: `round(1e9 × (1 - r/n_submit))` | 同上。r は他参加者依存 |
| 部分点あり | AHC073: V<M なら V+1 | 不正出力はケース WA=0 で提出全体 0(短期)か、ケース単位 0(長期)かが問題文依存 |

スコアの値域: 符号付き整数(i64)を取り得る(AHC069 は所持金で負になり得て
`max(X,0)` に丸める)。pahcer の `NonZeroU64`・「正の整数のみ」仮定は
この点で不十分。0 以下を WA 扱いする慣行はツール・慣用パーサ共通だが、
コンテストにより「0 点の有効解」があり得るかは問題文依存のため、
「Score = 0」は invalid と同一視せず verdict の Err/Ok を区別して保持
すべき(後述 §7)。

## 5. 対話型(reactive)プロトコルの差分

非対話型: `solver < in.txt > out.txt` の一方向。評価は出力ファイルに
対して vis/tester が行う。

対話型の差分:

1. **起動主体が tester に移る**。解答プログラムは tester 経由でのみ
   正しく駆動できる(自分で in ファイルを読んでもクエリ列は分かるが、
   公式の対話手順・検証・`-1` 通知・余分出力検査は tester が担う)。
2. **プロトコルはコンテスト固有**。事前情報→クエリ→応答の順序、
   flush 要件(AHC074 は「各出力の末尾で改行し flush しないと TLE
   になり得る」と明記)、`-1` による即時終了、ターン毎の操作回数上限
   (≤2K)など、lib.rs の `interact`/`exec` に実装される。
3. **入出力の中継**: tester が解答の stdout を自分の stdout に中継
   するため、out.txt には解答側の発話のみが残る(ジャッジからの
   送信は含まれない)。記録としては `Output.sent` に送信列も保持
   されるがファイルには出ない。
4. **部分失敗の扱い**: 対話途中の規則違反はその場で `-1`+`Score=0`。
   「何ターン目で失敗したか」はエラーメッセージ(turn N 等)に含まれる
   ものと含まれないものがある → 実行契約はエラーテキストを失敗理由
   としてそのまま保持するのが安全。
5. **時間計測がないため、対話の応答遅延も無制限**。製品側タイムアウト
   が唯一の防御。

## 6. 部門制(division)

2026-10-26 付の公式アナウンス
(`https://atcoder.jp/posts/long-ahc-divisions-2026_en`)と AHC074 の
Division ページで確認した現行ルール:

- **長期 AHC は 2 部門同時開催**: Human Only(生成 AI 原則禁止)と
  With AI(生成 AI 自由、ただし非公開モデル/他者提供ハーネスは不可)。
- **短期 AHC は 2 部門制を採らない**。AHC073(2026-10)の告知では
  「短期コンテストでは生成 AI の利用が一部の例外を除き禁止」とあり、
  実質 Human Only 相当の扱い。
- **部門選択**: 初回提出前に必須。未選択者は Human Only の順位表に
  表示される。Human Only → With AI への切替はコンテスト毎の期限
  (AHC074 では開始 48 時間後)まで一方向のみ可能。With AI → Human
  Only は不可。
- **順位・レート**: 順位表は部門別。相対評価は同一部門内の提出のみで
  計算。レートは部門混合の新方式(AHC Rating System ver.3)で、
  部門毎の順位と人数から算出。
- **With AI 部門の GP30**: 終了後 1 週間以内に Editorial タブへ
  AI 利用の解説投稿が条件。

製品への影響: 部門はローカル評価の入力ではないが、提出・順位・
レート予測(H-09)・証跡の文脈としてセッションが保持すべき属性
(要件 §4-5「部門を扱う」と整合)。部門選択は Web フォーム操作で、
提出 API とは別経路と見られる(未検証、§9)。

## 7. 既存ツール評価: pahcer / ahc_tools

### pahcer(terry-u16/pahcer)

- Rust 製 CLI。`cargo install pahcer`、crates.io 公開。v0.4.0。
- ライセンス: MIT OR Apache-2.0 デュアル。star 136、最終 push
  2026-04-16(活動はあるが AHC シーズン中心)。
- 仕組み: `pahcer init` が言語×対話×OS 別テンプレートから
  `pahcer_config.toml` を生成。`compile_steps`/`test_steps` の
  汎用パイプラインで、非対話は「解答実行→`vis` で採点」の 2 段、
  対話は「公式 `tester` 経由で解答実行」の 1 段。スコアは
  `score_regex`(既定 `(?m)^\s*Score\s*=\s*(?P<score>\d+)\s*$`)で
  出力から抽出。
- 実験管理: `pahcer/json/result_*.json` + `best_scores.json` +
  `summary.md` + `pahcer run -t` の Git タグ。Optuna 連携サンプル付き。
- 限界: コンテストのディレクトリ規約(cargo-compete 様)と設定生成に
  強く依存。スコアを `NonZeroU64` と仮定(0=WA、負数・i64 不可)。
  実行時間は計測するが TLE 強制なし。結果ストアは独自ファイル形式で
  製品の Experiment/Trial モデルとは別物。状態が `./pahcer/` と
  Git タグに分散し、デーモン管理の実験モデルと統合できない。

### ahc_tools(toast-uz/ahc_tools)

- Python 3.11 製。`eval.py` が本体、`setup.py` が環境構築、
  `get_standings.py` が順位表連携。star 8、最終 push 2026-11-10。
- ライセンス: MIT。
- 仕組み: `../target/release/tester` の有無で対話/非対話を自動判定し、
  `../target/release/vis`(または `score`)で採点。ray で並列化。
  `Score = N` を stderr/stdout から検索(末尾側優先)。0 以下は WA 扱い
  で方向別の既定値に置換。`/usr/bin/time -l` でメモリ計測
  (macOS 依存)。`Comment =` 行で特徴量を吸い上げ、ahc_standings
  互換のダッシュボード HTML を生成。Optuna 対応(環境変数
  `AHC_PARAMS_*`、enqueue_trial、枝刈り)。
- 限界: Python+ray という製品と異なる実行系への依存。cargo-compete
  様のディレクトリ規約と `FEATURES`/`LANGUAGE` の手編集が前提。
  タイムアウトは固定値(TIMEOUT=30s)。結果は独自形式+ahc_standings
  連携で、やはり製品の実験モデルとは統合できない。

### 能力別の採否(ADR-0004 の観点)

| 能力 | pahcer | ahc_tools | 判定 |
| --- | --- | --- | --- |
| 公式ツールの取得・ビルド(H-01) | 非対応(init はローカル前提) | setup.py が tools の cargo build を肩代わり | いずれも取得・版管理・ハッシュ記録はしない → **build-own** |
| 並列評価実行(H-03) | 汎用 step パイプラインで実施 | ray で実施 | 並列化自体は C-06 ジョブ管理の責務。ツール側の実行モデルはコンテスト規約に固定 → **build-own**(公式バイナリを子プロセスとして呼ぶ) |
| 実験・候補・比較(H-04/H-05) | 独自 JSON/summary/タグ | 独自結果+standings 連携 | 製品責務(ADR-0004)。参考実装として読む → **build-own** |
| パラメータ探索(H-07) | Optuna サンプル | Optuna ネイティブ | 将来フェーズ。env 経由パラメータ注入の先例として参照 → **build-own** |
| スコア抽出 | regex `Score = N` | 末尾ログから `Score` 検索 | 契約として採用可。ただしネイティブ adapter では不要(§8) |
| 可視化(H-06) | vis バイナリ呼出 | vis バイナリ呼出 | 公式 vis をそのまま利用 → **use-as-is(公式ツール)** |

「wrap」(pahcer/ahc_tools をライブラリ的に呼ぶ)は、両者とも
CLI+ファイル規約前提の設計で、製品のセッション/ジョブモデルへ
状態を還流させる術がなく、状態管理の分断(不変条件 §4-6)を生む。
「port」も実行系(Python+ray)と規約前提が製品と合わない。
結論として **runner は自前で薄く実装し、評価意味論は公式ツール
(バイナリまたはソース)に委譲する**のが妥当。pahcer/ahc_tools は
「コンテスト規約の吸収方法」「スコア抽出 regex」「Optuna 連携」
「Σlog(1+score) 等の集計指標」の参考実装として扱う。

## 8. Heuristic Engine 実行契約への設計入力

### 8.1 ツールセット(EvaluationToolset)の構成要素

1 コンテスト問題毎に以下を版付きで保持する:

- 取得元 URL・ZIP の SHA-256・展開物のハッシュ
- ツール種別: `{gen, tester?, vis, score?}` の有無と役割
- プロトコル: `batch` / `interactive`(reactive)
- スコア方向: `max` / `min`(問題文から人手/パーサで確定)
- スコア形式: `absolute` / `relative-reference`(相対はローカルでは
  自得点の記録に留め、公式相対値は取得しない)
- 暫定/システムテストの区別と seeds.txt の版
- ビルド済みバイナリのパスとツールチェーン情報(rustc/cargo バージョン)

### 8.2 評価実行(Trial)の入出力契約(提案)

- **batch**: `solver < in/{seed}.txt > out/{trial}.txt` を子プロセスで
  実行 → `vis in out`(または tester があれば tester 経由)で採点。
  あるいは公式 tester を介さず vis 直叩き。スコアは stdout の
  `Score = <i64>` をパース。Err 時は `Score = 0` + エラー行。
- **interactive**: `tester <solver command> < in/{seed}.txt >
  transcript.txt` を実行。スコアは tester の stderr の
  `Score = <i64>`。exit 1 または `Score = 0` は invalid。
  transcript は vis への入力にもなる。
- **タイムアウト/メモリ**: 公式ツールは強制しないため、製品の
  ジョブ管理(C-06)が問題文の Time/Memory Limit を読んで強制する。
  計測値(経過時間・ピークメモリ)は環境差があるため H-05 の比較で
  条件差として表示する要件と整合。
- **失敗理由**: `Parse error`/`Out of range`/規則違反メッセージ/
  `terminated`/`Extra output`/タイムアウト(製品側)/TLE・MLE
  (製品側判定)を分類して Trial に記録。公式メッセージは
  コンテスト固有なので**生テキストを保持**し、分類は既知パターンの
  前方一致に留める。
- **部分再開**: seed×candidate の直積を Trial として永続化すれば
  中断再開は自然に実現できる(H-03 の要求)。

### 8.3 2 段階の統合レベル(アダプタ選択肢)

| レベル | 内容 | 長所 | 短所 |
| --- | --- | --- | --- |
| A: サブプロセス委譲 | 公式 gen/tester/vis バイナリを子プロセスで呼び、`Score = N` をパース | 公式ツールをそのまま使え、言語非依存・Windows バイナリも可 | regex 依存・プロセス起動コスト・`Score = 0` の Ok/Err 区別に注意 |
| B: ネイティブ adapter | 公式 tools の `lib.rs` をコンテスト毎にクレート化して `evaluate`/`exec` を直接呼ぶ | 型付き verdict(`Result<i64,String>`)、高速、対話プロトコルを正確に再現可能 | コンテスト毎のアダプタコード生成が必要、Rust ツールチェーン必須、公式コードの改変は不可(そのままビルド) |

推奨: **A を共通契約とし、B をオプション最適化**として設計する。
A だけで H-01〜H-03 の実用要件は満たせる。B は評価スループットが
問題になった段階(P3 強化)で検討する。AHC 公式ツールが Rust 製で
ある以上、製品( Rust )から subprocess で呼ぶ構成は親和性が高い。

### 8.4 コンテスト固有アダプタが必要な差分一覧

| 差分 | 具体例 | アダプタの責務 |
| --- | --- | --- |
| プロトコル | batch(AHC073)vs interactive(AHC074) | tester の有無検出、interactive 時は tester 経由実行 |
| gen CLI 世代差 | `gen seeds.txt`(現行)vs `gen < seeds.txt`(AHC001) | gen 呼び出し規約の吸収 |
| スコア方向 | max/min | 集計・比較時の大小判定 |
| スコア形式 | 絶対合計/相対(最高点比)/順位スコア | ローカルは絶対値記録に留め、相対値は「自得点」と明記 |
| 不正出力の重さ | 短期: 1 ケース不正で提出全体 0 / 長期: ケース単位 0 | Trial の invalid をケース単位で記録(集計時に問題文ルール適用) |
| スコア値域 | i64・負値あり得(AHC069) | `Score =` パースを i64 で、0=invalid と同一視しない |
| seeds の管理 | 行番号=ファイル名、seed=u64 任意値 | SeedSet は「seeds.txt の行」と「seed 値」の対応を保持 |
| 対話の flush/ターン制約 | AHC074 の flush 必須・操作上限 | tester に委譲(自前プロトコル実装はしない) |
| 部門 | Human Only / With AI | セッション属性として記録(評価自体は不変) |
| ツールのビルド | Cargo.lock 固定・edition 差・rustup 更新要請 | ツールセット毎に `cargo build --release`、失敗時は windows zip またはエラー |
| vis の有無・役割 | スコア専用 vis / 対話ログの再採点 vis | vis は採点と可視化の両用途を区別 |

### 8.5 runner 推奨(ADR への入力)

- **並列評価の再実装はしない**(ADR-0004)。公式 tester/vis/gen を
  子プロセスとして呼ぶ薄い実行層を製品のジョブ管理(C-06)上に置く。
- **実験・スナップショット・スコア比較・候補選択・提出紐付けは
  製品が持つ**。pahcer/ahc_tools の結果ストアは参考に留め、
  Trial/Experiment モデルは製品側で定義する。
- **スコア意味論は公式コードに委譲**するのが最も忠実。
  サブプロセス+`Score =` 抽出を既定とし、必要なら lib.rs 直リンク
  (レベル B)を後付けできる構造にする。
- **タイムアウト・メモリ・TLE 判定は製品側で実装**する
  (公式ツールは面倒を見ない)。
- pahcer/ahc_tools は「使わない」が結論。ただし両者の
  score_regex・Optuna 連携・集計指標(log10 平均、Σlog(1+score))・
  ahc_standings 連携は H-05/H-07/H-09 の設計参照として価値がある。

## 9. 既知の未知・要人間確認

- AHC075(2026-11-29 開始)のツール形式は未確認。形式が安定しているか
  継続観察が必要。
- 部門選択の Web フォーム操作が提出 API と同一経路かは未検証。
  C-07(提出)の設計時に確認が必要。
- 公式ツールのライセンス表記は ZIP/README に明示がなく、
  コンテスト利用目的の配布物として扱う。製品への同梱・再配布は
  行わず、実行時取得(H-01)の範囲に留めるのが安全。
- `Score = 0` が「有効だが 0 点」のケースであり得るかは問題文依存。
  現状の観測では vis/tester は invalid 時も `Score = 0` を出すため、
  スコア値だけでは Ok/Err を区別できない。レベル B か、エラー行の
  有無で区別する必要がある。
- 相対評価の分母(全参加者中の最高点/順位)はローカルで原理的に
  計算不可。H-05 の「比較」は自得点・自ベスト・ベースライン比較に
  限定されることを明記すべき。
- Windows 向けは `_windows.zip` の `.exe` があるが、中身の更新頻度・
  対応コンテスト範囲は未確認。

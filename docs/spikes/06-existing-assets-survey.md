# Spike 06 — 既存資産・競合ツール調査と移行/委譲マトリクス

- Issue: rebuildup/ac#6(P0 スパイク §6-1)
- 調査日: 2026-11-29
- 対象要求: `docs/requirements/product-requirements.md` §6、
  `docs/requirements/quality-acceptance.md` §6-1、基本文書 §2.2-2.3
- 方法: 公開リポジトリの GitHub API メタデータ、Greasy Fork / 公式
  サイトの公開情報、`rebuildup/ac-test`・`rebuildup/atcoder-kit` の
  ソース確認(`.reference/` に shallow clone)。実機の Tampermonkey
  構成は対象外(未確認のまま記録)。

## 1. 既存ツール調査マトリクス

凡例(判定): **参考**=設計・実装の参照のみ、**連携**=外部ツールとして
利用継続、**移植**=コード/意味論を ac へ移す、**置換**=ac が同等機能を
内製し不要化、**不採用**=対象外。

| ツール | 言語 | ライセンス | 保守状況(2026-11-29時点) | AtCoder 依存メカニズム | ac での判定 |
| --- | --- | --- | --- | --- | --- |
| [cargo-compete](https://github.com/qryxip/cargo-compete) | Rust | Apache-2.0 | 最終 push 2024-06。機能は動くが更新は緩やか。2025-05 頃の AtCoder 側変更(REVEL_SESSION cookie)で認証系が揺らぐ報告あり | ブラウザ経由ログインでセッション cookie 保存。サンプル/システムテストを YAML 保存、`cargo compete test/submit` で実行・提出 | **置換**(C-04 の中核)。testcase YAML スキーマとテスト実行意味論は ac-test 経由で継承候補。コンテスト workspace 構造・`compete.toml` 運用は移行設計の入力 |
| [atcoder-cli](https://github.com/Tatamo/atcoder-cli) | TypeScript | BSD-3-Clause | 最終 push 2023-03。実質保守停止 | cookie ベースの login/download/submit | **参考**のみ。認証・提出フローの旧実装例 |
| [online-judge-tools (oj)](https://github.com/online-judge-tools/oj) | Python | MIT | 最終 push 2024-05。コミュニティで緩やかに保守 | 汎用 OJ。AtCoder は api-client 経由。サンプル DL・テスト・submit | **参考**。サンプル取得・diff/テストランナーの設計参照。AtCoder 専用化のため直接利用はしない |
| [atcoder-tools](https://github.com/kyuridenamida/atcoder-tools) | Python | MIT | 活発(最終 push 2026-11)。旧 `online-judge-tools/atcoder-tools` 系の継続系 | 問題ページ HTML 解析、cookie login、提出・DL | **参考**。問題文/サンプル DOM 解析と提出フォーム処理の実装例。保守が活発な点は注目 |
| [AtCoder Problems](https://github.com/kenkoooo/AtCoderProblems) | TypeScript | MIT | 活発(最終 push 2026-07) | 非公式サービス。推定難易度・レートを kenkoooo.com API で提供。AtCoder サイトへの依存はクライアント側 | **連携/参考**。難易度・推定レートの非公式情報源(C-08, A-07, H-09)。atcoder-difficulty-display・ac-predictor もこの系統に依存 |
| [ac-predictor](https://github.com/key-moon/ac-predictor) | TypeScript(+Python crawler) | リポジトリにライセンスファイルなし(Greasy Fork 版スクリプトは MIT 表記) | 活発(最終 push 2026-05)。Greasy Fork 版 v2.0.12 | Userscript/拡張機能。順位表 JSON + `data.ac-predictor.com` の事前計算 APerf に依存(外部通信あり) | **参考**。順位・レート予測の計算方式(APerf, パフォーマンス推定)の参考(P3, C-08)。「外部事前計算データへの依存」という設計上の教訓も記録 |
| [AtCoder Clans](https://github.com/kato-hiro/AtCoderClans) | 文書中心+一部スクリプト | MIT | 活発(最終 push 2026-11) | リンク集・非公式ツールカタログ。AtCoder への直接依存なし | **参考**。機能発見ハブとして継続参照。収録スクリプトの個別評価は Tampermonkey 節へ |
| [pahcer](https://github.com/terry-u16/pahcer) | Rust | Apache-2.0 | 活発(最終 push 2026-04) | AHC 向けテストランナー。seed 指定で Generator/Tester を実行しスコア集計。AtCoder への通信依存なし | **連携/移植候補**。H-03 評価実行の有力参考実装。Rust 製で ac への統合・fork が現実的。詳細比較は AHC 公式ツール形式スパイク(§6-6)と併せて実施 |
| [ahc_tools](https://github.com/toast-uz/ahc_tools) | Python | MIT | 活発(最終 push 2026-11) | AHC 実験管理: seed 管理・並列実行・結果集計・可視化連携 | **参考**。実験管理(H-04)・並列評価の概念モデル参考。Python 依存のため ac 本体には組み込まず、必要なら外部ツール連携 |
| [OBS Studio](https://github.com/obsproject/obs-studio) | C/C++ | GPL-2.0 | 活発(最終 push 2026-11) | 録画ソフト。AtCoder 非依存 | **連携**(C-09, P4)。録画エンジンは委譲方針どおり。OBS WebSocket/CLI 制御・セッション関連付けはスパイク §6-7 で検証 |

### 補足

- cargo-compete の YAML testcase スキーマ(`type/timelimit/match/cases/
  extend`)は ac-test がそのまま書き出しており、ac-test 移植(Issue #26)
  の出力互換先としても機能する。ac 独自形式にするか cargo-compete
  互換を維持するかはワークスペース設計(C-04)で決める。
- `atcoder-tools` の旧 org リポジトリ(`online-judge-tools/atcoder-tools`)
  は現在 404。実質的な保守系は `kyuridenamida/atcoder-tools`。
- AHC runner の方向性: ac は Rust 製なので **pahcer を第一参考実装**
  とし、ahc_tools の実験管理モデルを H-04 の設計入力にするのが妥当。
  どちらも「外部委譲で済ませず ac が状態を所有する」製品境界(決定文書
  §2)に合わせ、評価ジョブの管理主体は ac 側に置く。

## 2. `rebuildup/ac-test` 仕様メモ(Issue #26 の入力)

調査対象: `.reference/ac-test`(HEAD は shallow clone 時点の master)。
構成は 3 要素: `ac-test.user.js`(Tampermonkey)、`src/main.rs`
(axum bridge)、`README.md`。

### 2.1 全体フロー

1. Tampermonkey が `https://atcoder.jp/contests/*/tasks/*` で
   `ac-test.user.js` を実行(document-idle + 250ms 遅延)。
2. 表示中ページの問題文 DOM からサンプル・入力形式・制約を抽出。
3. `GM_xmlhttpRequest` で `http://127.0.0.1:27121/testcases` に JSON POST。
   AtCoder への追加リクエストは一切送らない。
4. bridge(Rust)が `--root`(既定 `..`)配下の `contest/` ディレクトリを
   検証し、`testcases/<alias>.yml` に cargo-compete 互換 YAML を上書き
   保存。コンテスト dir が無ければエラー(自動作成しない)。
5. 右下のステータス表示(`ac-test: N samples + M stress` 等)。

### 2.2 DOM 抽出意味論

- **サンプル**: `h2/h3/h4` 見出しが `入力例|Sample Input N` /
  `出力例|Sample Output N` に一致するものを走査し、直後の最初の `<pre>`
  を対応付ける。入力と出力が両方揃った番号のみ採用し `sampleN` と命名。
  テキストは改行正規化(CRLF→LF、NBSP→空白、Unicode の −–—×≤≥… を
  ASCII 相当に変換)。
- **制約**: `h2/h3` 見出し名が `制約|Constraints` に一致するセクションを
  探し、後続兄弟要素(`h2/h3` まで)の `<li>` または行テキストを収集。
- **入力形式**: 同様に `入力|Input` セクションの `<pre>` を取得。

### 2.3 入力形式パース(Level 1 のみ)

`<pre>` を行ごとに token 化し、LaTeX 装飾(`\(\)`、`$`、`\ldots`、`{}`、
`\_`)を除去して 2 種類だけ認識:

- **スカラー行**: 全 token が識別子(`[A-Za-z][A-Za-z0-9_]*`)。
  例: `N M`。
- **一次元整数配列行**: `A_1 A_2 ... A_{N}` 形。`...` の前後が
  `X_1`/`X_2`/`X_<長さ変数>` で同一接頭辞のとき配列と認識し、
  `lengthVar` に長さ変数名を保持。例: `A_1 A_2 ... A_N` → 長さ `N`。

上記以外(文字列、二次元、順列、`...` を含む非配列行など)は
`schema unsupported` として生成自体をスキップ。

### 2.4 制約パース

正規化後の各行を 3 形態で解釈:

- `l <= X <= r`(単一変数の範囲)
- `l <= X,Y <= r`(カンマ区切り複数変数)
- `X <= r`(上限のみ)

`canonicalVar` で `A_{i}`→`A_i`、`\_`→`_` 等を正規化。
`1 <= A_i <= N` のような**別変数依存の上限**を保持し、生成時に
スカラー値から解決する。数値は `10^{k}`、`\times`、既知変数参照を含む
安全な整数式のみ評価(`Function` による式評価、safe integer のみ)。

### 2.5 生成ケース(固定シード・保守的)

スキーマの全スカラー変数・配列長変数に上下限が必要。欠ける・式が
safe integer でない・min>max なら生成スキップ。

- モード: `min` / `near-min`(min+1) / `near-max`(max-1) /
  `max` / `random-max`(構造サイズは最大、要素は範囲内疑似乱数)
- 乱数: xorshift32。seed = `0xac7e57 ^ task.length ^ mode.length`
  → 問題(task 名)とモードで決定的、再現可能。
- 配列長は 2,000,000 超でそのケースを捨てる。
- 生成ケース名は `generated-min` 等 5 種。

### 2.6 YAML 出力(cargo-compete 互換)

`testcases/<alias>.yml`。alias は task 名から `{contest}_` 接頭辞または
末尾 `_x` を除去して小文字化。contest/task は `[A-Za-z0-9_-]` のみ。

```yaml
# <問題URL>
---
type: Batch
timelimit: 2s        # ページの Time Limit を抽出、既定 2s
match: Lines

cases:
  - name: sample1
    in: |
      ...
    out: |
      ...
  - name: generated-min
    in: |
      ...            # out は意図的に省略

extend: []
```

- サンプルケースは `in`/`out` 両方を block scalar で出力。
- 生成ケースは `out` を**省略**。cargo-compete の `Case.out` は optional
  であり、正解不明でも TLE/RE/panic の実行検査ができる。出力比較は
  行わない(=「no-expected-output = run-check only」の実装根拠)。
- サンプルが 0 件なら保存自体をエラーにする。

### 2.7 bridge の運用条件

- bind は `127.0.0.1` のみ、port 既定 27121(`--root`/`--port` で変更)。
- エンドポイント: `GET /health`、`POST /testcases`。
- 保存先 root は `cargo-compete` コンテスト群と同階層に `ac-test/` を
  置く配置を想定(既定 `--root ..`)。

### 2.8 ac への移植で引き継ぐべき点 / 置き換える点

- **引き継ぐ**: Level 1 の入力形式認識規則、境界値+固定シード生成、
  保守的スキップ、有効入力を保証できない形式は生成しない不変条件
  (product-requirements §4-2)、期待出力なし=実行検査のみの意味論。
- **置き換える**: DOM 抽出は ac の問題データ取得(C-03)に置き換える
  のが本筋。bridge(別プロセス+localhost HTTP+Tampermonkey)は
  「操作と状態管理の分断」にあたるため廃止方向。生成エンジン自体は
  純粋関数として Rust に移植可能(JS の構造をほぼそのまま写せる)。
- **要決定**: testcase の保存形式を cargo-compete YAML 互換に留めるか、
  ac 独自スキーマ+アダプタにするか(C-04 ワークスペース設計と一体)。

## 3. `rebuildup/atcoder-kit` の構成と参照方法

調査対象: `.reference/atcoder-kit`(HEAD `27c79d7`, 2026-11-09)。

### 3.1 構造

- `atcoder/` — 環境・ルールの記録: `環境とツール.md`(cargo-compete /
  ac-test / Tampermonkey の役割分担)、`Tampermonkey.md`(14件の導入記録)、
  `利用ルール.md`(生成AIルール・コード出典の扱い)、`README.md`。
- `rust/` — 言語別知識集:
  - `template.rs` — 提出テンプレート。GitHub Actions
    (`signed-template.yml`)が公開済みコミット SHA を埋め込んだ
    ヘッダー(`// github.com/rebuildup/atcoder-kit/tree/<12桁SHA>`)
    と末尾 `Notes / refs` を自動生成する「出典ヘッダー」方式。
  - `templates/` — `contest.rs`/`line_input.rs`/`proconio.rs`/`abc.rs`
    の手書きテンプレート原本。
  - `スニペット.md` + `snippets/rust.json` — エディタ展開用スニペット
    (接頭辞→コード)の一覧と機械可読データ。
  - `アルゴリズム/`・`基礎/`・`実践/` — 分野別 Markdown 知識。
  - `src/` — 参考実装 `.rs`(prefix_sum, gcd_lcm 等)。
- `参考資料.md` / `収録方針.md` / `学習状況.md` — 共通資料。

### 3.2 ac からの参照方法の提案(C-10 との整合)

- 製品要求どおり「独自ライブラリ化せず Git 側に責務を残す」。
  ac は **固定コミット(短縮 SHA)で外部参照**し、template.rs の
  ヘッダーが実例となる pin 方式を踏襲する。
- 提出コードへの出典表示は `利用ルール.md` の対応表に従う:
  キット内コードはリポジトリリンク1本、キット外コピーは個別 URL。
  ac の提出機能(C-07)はこのヘッダー規約をテンプレート生成に組み込める。
- スニペット(`rust.json`)はエージェント/エディタ連携の入力として
  そのまま利用可能。ac がスニペット展開機能を持つ場合のデータ源候補。
- 注意: リポジトリに標準ソフトウェアライセンスは未設定
  (`Data use: unrestricted` はデータ方針の表示)。コードのコピー利用は
  利用ルールと個別確認に従う。

## 4. Tampermonkey 14件の分類

出典: `atcoder-kit/atcoder/Tampermonkey.md`(2026-10-18 導入記録、
表示名・有効/無効のみ確認済み)。配布元は Greasy Fork / GitHub の
公開情報から照合。**実機の Tampermonkey 状態・版・有効状態は未確認**
(スコープ外)。版・作者は Greasy Fork 公開メタデータ時点の値。

| # | 表示名 | 配布元(確認できた範囲) | 版/作者 | 暫定分類 | 根拠 |
| --- | --- | --- | --- | --- | --- |
| 1 | ac-predictor | Greasy Fork #369954 / key-moon/ac-predictor | v2.0.12 / keymoon / MIT | **移行** | 順位・レート予測要件(C-08, A-07, H-09)。外部データ依存のため ac 側で計算主体を持つかは P3 で判断。スクリプト自体は継続利用も可 |
| 2 | ac-predictor-minimal | Greasy Fork #386999 / ac-predictor/minimal-feature | / keymoon | **不要** | ac-predictor の機能限定版で排他関係。両方有効は想定外。#1 に統合 |
| 3 | AtCoder Dropdown Tasks | Greasy Fork #529085 | 2026-07-04 / magurofly / CC0 | **代替済み** | 問題選択・移動は ac の問題一覧/CLI・TUI で代替可能。ブラウザ補助としての価値は残る |
| 4 | AtCoder Easy Test v2(記録時無効) | Greasy Fork #433152 / magurofly/atcoder-easy-test | v2.16.2 / magurofly / MIT | **代替済み** | ブラウザ内サンプルテスト(Wandbox/paiza.io/AtCoderコードテスト経由)。ac のローカルテスト(A-02)で上位互換 |
| 5 | AtCoder Submission User Colorizer | Greasy Fork #397710 | v1.3(2024-03) / morio_prog / CC0 | **代替済み** | 提出一覧のレート帯色分け。ac の提出・結果表示(C-07)で代替可能 |
| 6 | AtCoder → cargo-compete testcase bridge | **未確認**(Greasy Fork に同名なし) | — | **未確認** | ac-test.user.js(`@name ac-test`, v0.1)と同一か改名・別実装か不明。ac-test 移植(#26)で吸収される可能性が高い。実機で `@name`/`@namespace`/送信先の確認が必要 |
| 7 | atcoder-difficulty-display | Greasy Fork #397185 / hotarunw/atcoder-difficulty-display | v2.1.0 / hotarunw / MIT | **代替済み** | AtCoder Problems API の難易度表示。ac の問題データ・難易度機能(C-03, A-07)で代替。非公式情報源の出典管理が前提 |
| 8 | atcoder_all_open | Greasy Fork #387471 | v1.0.9 / hotman | **代替済み** | 全問題一括オープン(ブラウザ操作・popup 制限あり)。CLI-first 方針では問題一覧の CLI 取得で代替 |
| 9 | AtCoderLanguageButtons | Greasy Fork #421663 | / magurofly | **不要** | 言語切替ボタン。提出言語選択は ac の提出機能(C-07)が担うためブラウザ側補助は不要 |
| 10 | AtCoderPerformanceColorizer | Greasy Fork #371693 | v1.0.5 / satanic0258 / MIT | **代替済み** | 成績表のパフォーマンス色分け。順位・成績分析(C-08, H-09)で代替 |
| 11 | AtCoderResultNotifier | Greasy Fork #371225 / satanic0258 | v1.0.6(2023-06) / satanic0258 / MIT | **移行** | WJ 結果通知の要件は残る。ac の通知機能(C-02 系, P3)へ要件として移行。実装は ac 側 |
| 12 | AtCoderStandingsAnalysis | Greasy Fork #398439 / RTnF | v0.2.1(2020-07) / RTnF / CC0 | **移行** | 順位表 JSON 集計(正解率・ペナ率・内部レート分布)。最終更新が古いが要件は有効。ac の順位分析で再実装 |
| 13 | New AtCoder Perf Graph | Greasy Fork #586685 | 2026-08-03 / kirameku | **移行** | レーティング+パフォーマンスグラフ(AHC対応)。成績可視化要件として ac 側で再構成(H-06 関連) |
| 14 | 解説ぜんぶ見る | Greasy Fork #416554 | / w0mbat | **代替済み** | 解説一括表示。ac の問題データ取得・閲覧機能(C-03, A-01)で代替可能 |

### 分類サマリ(暫定)

- **移行: 4件** — ac-predictor, AtCoderResultNotifier,
  AtCoderStandingsAnalysis, New AtCoder Perf Graph
  (いずれも要件は残るが実装は ac 側で再構成)
- **代替済み: 7件** — Dropdown Tasks, Easy Test v2, Submission User
  Colorizer, difficulty-display, all_open, PerformanceColorizer,
  解説ぜんぶ見る
- **不要: 2件** — ac-predictor-minimal(重複), AtCoderLanguageButtons
  (提出機能に吸収)
- **未確認: 1件** — cargo-compete testcase bridge(恐らく ac-test。
  Issue #26 / #37 で実機照合)

### 未確認事項(実機・配布元)

- 実機 Tampermonkey の各スクリプトの `@name`/`@namespace`/版/有効状態、
  自動更新設定、`@connect` 等の権限。
- 「AtCoder → cargo-compete testcase bridge」が `ac-test.user.js` の
  改名版か別実装か。Greasy Fork 上に同名スクリプトは見つからず、
  ローカルファイル導入または ac-test の旧版の可能性。
- ac-predictor 系が外部 `data.ac-predictor.com` へ通信する点は
  プライバシー・可用性の観点で ac 側機能への移行動機になる。

## 5. 移行/委譲/置換マトリクス(まとめ)

| ac 側の機能 | 由来資産 | 方針 |
| --- | --- | --- |
| ワークスペース・提出・テスト実行(C-04, C-07, A-02) | cargo-compete | **置換**。YAML スキーマとテスト意味論は ac-test 経由で継承検討 |
| ケース生成・保存(A-03, #26) | ac-test | **移植**。Level 1 生成意味論を Rust へ。DOM 抽出は C-03 に置換、bridge 廃止 |
| ライブラリ・テンプレート・出典(C-10) | atcoder-kit | **連携(固定コミット参照)**。独自ライブラリ化しない |
| 順位・レート予測・成績分析(C-08, A-07, H-09, P3) | AtCoder Problems, ac-predictor, Clans, StandingsAnalysis, Perf Graph, PerformanceColorizer | **参考+一部移行**。非公式情報源は出典明記。計算方式は ac-predictor/Clans 収録スクリプトを参考 |
| AHC 評価実行(H-03, H-04) | pahcer, ahc_tools | **参考実装= pahcer 優先**。状態管理は ac が所有。実験管理モデルは ahc_tools 参考 |
| 録画・証跡(C-09, P4) | OBS Studio | **連携**。エンジンは OBS、制御・関連付けは ac(スパイク §6-7) |
| 通知(C-02 系, P3) | AtCoderResultNotifier | **移行**(要件のみ。実装は ac) |
| 難易度・解説など問題周辺表示 | difficulty-display, 解説ぜんぶ見る, Dropdown Tasks, all_open, Submission/Language 系 | **代替済み/不要**。ac の CLI/TUI/問題データ機能で代替。実機確認後に Tampermonkey から撤去判断(#37) |

## 6. Known unknowns / Human actions needed

- **実機 Tampermonkey 構成の照合が未実施**(本スパイクのスコープ外)。
  Issue #37(Tampermonkey 移行)着手時に、各スクリプトのエディタで
  `@name`/`@namespace`/配布元 URL/版を確認し、本表の「未確認」を
  更新すること。特に #6 bridge の実体確認が ac-test 移植(#26)の前提。
- cargo-compete の現行認証方式(REVEL_SESSION cookie 運用)と
  AtCoder 仕様変更への耐性はスパイク §6-3(提出)と併せて実機検証が必要。
- ac-predictor の外部データ API(`data.ac-predictor.com`)の継続性・
  利用条件は未確認。ac が同等機能を持つ場合の代替可否は P3 で判断。
- pahcer / ahc_tools の詳細な機能比較(対応する公式ツール形式、
  対話型対応、スコア契約)はスパイク §6-6(AHC 公式ツール形式)と
  一体で実施するのが効率的。
- Greasy Fork は Cloudflare 配下で API 直接取得不可。版・更新日の
  確定値はブラウザでの目視確認を推奨。

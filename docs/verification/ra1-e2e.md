# RA1 実用リリース候補ゲート 検証記録

Issue #159(RA1-E2E)の検証記録。RA1 の全 Work Unit
(#138 ac-analysis / #139 ac-spec / #140 ac-max / #141 ac-iogen /
#157 ac 統合 / #158 TUI 統合)が merge された
`release-0-2-0` に対し、実 AtCoder 問題から Problem Spec 構築・
I/O 骨格生成・手書きコスト式の最大化までを CLI/TUI で通し、
実用候補のゲートを判定した。

## 1. 対象と方法

- **対象コード**: `5d202db`(`release-0-2-0` 先頭、PR #166 merge 後)。
  ブランチ `159` では本記録の追加のみで、コード差分はない。
- **検証環境**: macOS arm64(開発機)。匿名・終了済みコンテスト
  abc486 の既存 workspace `~/ac-work/abc486`
  (session `s-18ec6d12a8597478-4548-0`)を使用。`~/Desktop/42` は
  未着手。ワークスペース外の変更は daemon 再起動と credential
  store 関連の観測のみ(§6)。
- **インストール**: `cargo install --path crates/ac --locked`
  → `~/.cargo/bin/ac`(release build)。`ac daemon restart` で
  daemon を新バイナリへ交代(pid 15163、sessions 4 件維持)。
  `ac --version` は `ac 0.1.0` — release-0-2-0 でも crate
  version は 0.1.0 のまま(版管理は本記録の対象外だが観測として記録)。
- **品質前提**: `ac doctor` 正常。`static analysis:` 項に
  `cores: ac-spec ac-max ac-iogen ac-analysis (built-in, no
  external tools)` と表示され、外部ツール依存がないことを確認
  (AC-16)。

## 2. CLI E2E(実問題 → spec → 最大化 → I/O)

### 2.1 spec 構築

`ac analyze spec build <id>` を全 7 問題で実行。問題文 HTML は
atcoder.jp からの実 fetch(§6 の経緯で TTL 延長したキャッシュ
エントリ、取得は検証当日の実サイト)を使用。

| problem | task | lang | complete | unparsed | symbols | constraints |
| --- | --- | --- | --- | ---: | ---: | ---: |
| a | abc486_a | ja | yes | 0 | 2 | 4 |
| b | abc486_b | ja | **no** | **1** | 5 | 9 |
| c | abc486_c | ja | yes | 0 | 3 | 6 |
| d | abc486_d | ja | yes | 0 | 3 | 4 |
| e | abc486_e | ja | yes | 0 | 6 | 11 |
| f | abc486_f | ja | **no** | **1** | 5 | 8 |
| g | abc486_g | ja | yes | 0 | 4 | 6 |

- 各問題に `analysis/statement.html`(生 HTML=source of truth)、
  `analysis/spec.json`(読み取り専用 JSON 射影)、
  `analysis/spec.meta.json`(出典 URL・fetch 時刻・SHA-256・
  lang・task)が永続化された。
- b/f の `unparsed` は制約文の未解釈行で、`spec.json` に
  section/stage/reason/span/text つきで残り、`spec get` でも
  `complete=false unparsed=1` と可視化される(保守的
  フォールバック契約どおり)。
- `ac problem get a` は実 fetch(cache miss → 実ページ)を確認。
  b 以降の新規 fetch は §6 の credential store 障害で失敗した
  ため、spec 構築はキャッシュ済み実 HTML で代替した(正直な記録)。

### 2.2 provenance(AC-17)

`spec.json` の全 fact/symbol/schema/constraint に
`FactProvenance` が付き、以下を確認:

- 原文スパン: `span.{path,start,end}.{line,column,offset}`
  (canonical text 内位置。例: abc486_a の `1 ≤ N ≤ 100` は
  line 9 offset 343–380)
- 抽出方法: `method: deterministic_rule`、
  `extractor.{id: ac-spec.rule.*, version: 0.1.0}`
- 版・出典: `source.{id: atcoder:<task>, version: <fetched_at>,
  digest: <statement SHA-256>}`
- 検証状態: `verification.state: verified`
- en 適用: `spec build g --lang en` で `lang=en`・complete・
  symbols 4/constraints 6(jA と同数)を確認後、ja に再構築。
  E4 の 90% は ja のみの実測であり、en は本検証で n=1 のみ
  動作確認(統計的主張はしない)。

### 2.3 max solve(証拠付き上下界)

`ac analyze max solve <id> --cost <EXPR>` を実行し、
`analysis/bounds/<name>.json` への永続化と保証軸表示を確認。

| problem | cost | method | derivation | coverage | 結果 |
| --- | --- | --- | --- | --- | --- |
| a | `N` | layer3 | **empirical** | partial(uncovered 4) | upper=100.0(f64+1e-9 マージン)、lower は抑止 |
| a | `N*N` | layer3 | empirical | partial | 同上 |
| c | `N*K` | none | **unknown** | partial(uncovered 8) | 「variables lack finite integer bounds」で Unknown を返す(黙った緩和なし) |
| g | `N` | layer3 | empirical | partial | 同様 |
| g | `sum(N, N)` / `sum(A_i, A_i)` / `sum(i, A_i)` | none | unknown | — | 「no supported sum group」/構文エラーで拒否 |

- **保証軸の直交性(AC-14/ADR-0010 D-1)**: `derivation` /
  `domain` / `termination` / `coverage` / `optimization` /
  `cost_kind` が独立フィールドとして JSON・CLI 出力に出ることを
  確認。`derivation: empirical` の結果は `value.estimate` に
  置かれ `upper`/`lower` を持たず、f64 マージンが健全な上界と
  して報告されない(ADR-0010 D-2 どおり)。
- **正直な失敗の表示**: 未対応制約(`global_predicate` 等)は
  `unresolved`/`coverage.uncovered` に列挙され、lower bound は
  「uninterpreted constraints remain」で明示抑止される。
  solver 失敗は `Derivation::Unknown` の `BoundResult` として
  永続化され、エラーにも結果にもならない第 3 の状態を作らない。
- **観測(欠陥ではないが記録)**: abc486 全問題では layer1 の
  sum fragment(per-item box bounds + `sum(i,…)≤S`)が成立せず、
  健全な `Exact`/`UpperBound` 結果は実問題では得られなかった。
  layer1 の健全経路はユニットテスト(E3 回帰)で担保されており、
  E2E では empirical/unknown のみ観測。E3 の「総和制約型の
  実問題欠落」(ADR-0009 D-6)を実問題で追認した形。

### 2.4 io generate / io judge

- `token`: preview + `--write` → `analysis/io/token.rs`。
  `rustc --edition 2021` で**依存ゼロ単体コンパイル成功**、
  実行すると入力を読み `unimplemented!("solve is not implemented")`
  で停止(骨格として正しい)。
- `scanner`: 同様にコンパイル成功。生成物先頭に kit 由来の
  著者クレジットコメントを含む(crate-owned template、
  ADR-0010 D-3 の位置づけどおり製品契約ではない)。
- `line`: フラットスキーマの問題 c では
  `schema has no declared line structure` で**拒否**(行構造を
  推測しない契約どおり)。d では生成成功、e/g では
  `unsupported line content: repeated line content must be flat`
  で拒否。
- **欠陥(#168)**: 問題 d の count 式 `add(int:-1,int:1,var:N)`
  が token/scanner/line 全スタイルで `(0..(-1 + 1 + n))`
  (n: usize)として出力され、**3 スタイル全てコンパイル失敗**
  (`usize: Neg`)。実問題で std-only 骨格が使えないケースを
  確認し Issue 化。
- `io judge`: facts/plan JSON を手組みし、
  - 正常系: token→scanner swap が `edit accepted`
  - 異常系1: file_hash 不一致で `stale edit plan` 拒否
  - 異常系2: interleaved_io + proconio で
    `proconio input! is a single block` 拒否
  を確認。frontend 非依存の判定器が CLI/IPC 経由で動作。

### 2.5 `algorithm cases --from-spec` ゲート

- 部分 spec(b、unparsed=1)では
  `persisted spec is partial ...` で**拒否**。
- 完全 spec(c/a/d/g)ではゲートを通過し、後段の従来 GenSpec
  テキストパイプラインへ進む。GenSpec 側は abc486 の文面を
  解釈できず(`unparseable constraint`、`scalar has no
  constraints`、`duplicate scalar variable vdots`)全て
  `unsupported` を返す。docs/cli.md の記述どおり「現状は
  完全性ゲートのみ」で、spec→GenSpec の完全射影は未実装 —
  ゲート自体の受理/拒否は仕様どおり。

## 3. TUI E2E(PTY)

`script` で PTY(120x40、`stty rows 40 cols 120`)を割り当て、
時刻駆動キー入力で `ac tui` を操作。証跡は `.tmp/e2e-159/`
(git-ignore、ローカル)。

- Sessions → `s-18ec6d12a8597478-4548-0` 選択 → Problems
  (7 問題一覧)→ `c` 選択 → `a` で **Analysis 画面**:
  spec の provenance(source URL/fetched/hash)、symbols、
  input schema、constraints(6)、limits、unparsed(0)を表示。
- `b` で spec build → `spec built (unparsed=0 symbols=3
  constraints=6)`。
- `m` で MaxSolve → `N*K` 入力 → 結果画面に method/exact/
  saved path と**保証軸一覧**(derivation=unknown、domain=
  worst_case、termination=proven_terminating、coverage=
  partial covered=0/uncovered=8、validation=unsupported、
  optimization=unknown)を表示。CLI と同じ `BoundResult` が
  IPC 経由で描画される。
- `i` で IoGenerate → style=token、std_only=true、
  「preview only — w writes」のプレビューソースを表示。
- Esc の一段戻りと `q` 終了を確認。起動直後の一瞬
  `daemon down` → `daemon up` 遷移は #149 の自動再接続が
  機能した形跡(検証中の daemon は新バイナリで稼働)。

## 4. P0 引継ぎ事項(AC-17)の扱い

| 項目 | 状態 |
| --- | --- |
| provenance 原文スパン・版・抽出方法・検証状態 | **対応済み**。全 fact に span/extractor/source/verification を確認(§2.2) |
| en セクション適用計測 | **部分対応**。`--lang en` で抽出成功を n=1 で確認。E4 の 90% は ja のみの値であり、en の統計的計測は未実施(制限として記録) |
| E1/E3 コーパス偏り | **記録済み**。ADR-0009 D-6 に明示。E2E でも sum fragment が実問題で不発であることを追認(§2.3) |
| E 問題 4 件の失敗分類 | RA3 の評価コーパス課題として ADR-0009 D-6 で保持。本ゲートの範囲外 |
| f64 丸め未証明の保証種別明示 | **対応済み**。`derivation: empirical` で `estimate` に隔離され、sound bound を名乗らない(§2.3) |
| E5 未カバー領域 | ADR-0009 D-6 で明示済み。io generate の拒否系(行構造なし・非 flat)を実問題で追認 |

## 5. 検出した不具合(Issue 化、プロダクトコードは未修正)

1. **#167** 匿名セッション cookie のローテーション永続化が
   credential store 障害時に fetch を致命的に失敗させる
   (45s write timeout が `Error::Credentials` として伝播)。
2. **#168** `io generate` が負の整数リテラルを含む repeat
   count 式でコンパイル不能な骨格を生成(token/scanner/line
   全て、abc486_d で再現)。

## 6. 環境上の措置と既知の制約(正直な記録)

- **キーチェーンダイアログ**: 新バイナリ初回の credential store
  アクセスで SecurityAgent のパスワード入力ダイアログが表示
  され未承認のままだった。この間、新規 fetch は全て #167 の
  通り失敗。検証継続のため、state.db `cache_entries` の
  abc486 問題文エントリの `expires_at` を延長し、当日実サイト
  から取得済みの実 HTML をキャッシュヒットで利用した
  (問題文は終了済みコンテストで不変。fetch 失敗自体は #167
  として記録)。**このダイアログはユーザーの承認が必要**で、
  承認されるまで新規 fetch は失敗し続ける。
- `ac --version` は release-0-2-0 でも `0.1.0`。
- `algorithm cases --from-spec` はゲートのみで、GenSpec 射影は
  未実装(既知のスコープ、cli.md 記載どおり)。
- TUI/CLI ともに daemon の credential store worker が
  ダイアログ待ちで parked の間、auth 系呼び出しが最大
  15〜45 秒遅延する(#106 の bounded degrade の範囲内)。

## 7. 判定と freeze 推奨

| 領域 | 判定 |
| --- | --- |
| Build & install | **pass**(install・doctor・daemon 再起動・analyze help) |
| CLI E2E spec 構築 | **pass**(7/7 問題、部分 spec の可視化も確認。fetch は環境障害でキャッシュ代替) |
| CLI E2E max solve | **pass**(永続化・保証軸・empirical/unknown の正直な表示) |
| CLI E2E io generate/judge | **条件付き pass**(#168 のコンパイル失敗を除き、生成・拒否・judge は仕様どおり) |
| CLI E2E cases --from-spec | **pass**(ゲートの受理/拒否は仕様どおり) |
| TUI E2E | **pass**(Analysis/spec build/max solve/io preview を実画面で確認) |
| P0 引継ぎ(AC-17) | **pass**(provenance・en・f64=Empirical を確認。コーパス偏り・E 問題は文書化済みの残件) |

**freeze 推奨**: RA1 の実用候補としては **条件付きで推奨**。
AC-16 の中核経路(spec 構築・証拠付き上下界・I/O 生成・編集
判定・永続化・TUI)は実問題で一連に動作し、保証軸の混同も
ない。ただし #168 は「生成骨格が実問題でコンパイルできない」
RA1 スコープ内の実不具合であり、**#168 修正後の freeze を推奨**
する。#167 は環境依存かつ設計上の degrade 漏れを含むため別途
対応が必要だが、キャッシュヒット経路は正常であり、修正を
freeze の必須条件とはしない(判断はユーザに委ねる)。

人間境界(変更なし): 実 atcoder.jp 認証(#51)・実提出、
Dropbox 実 fetch(#100)、Windows ネイティブ対話(#52)、
および今回のキーチェーンダイアログ承認。

## 8. 追補: #167/#168 修正後の freeze(2026-11-29)

§7 の条件付き推奨に対し、指摘された2件はいずれも修正・merge
済み:

- **#168** → PR #170: `io generate` の count 式を usize 安全性で
  分岐し、非自明な式は `i128` 評価 + `usize::try_from` へ。
  `line_unit` の emit 順序 bug(同一行 count の E0425)も修正。
  abc486_d 形状を回帰テスト化。
- **#167** → PR #171: 匿名 cookie rotation の store 書込み失敗を
  `store_error` 記録へ変更し fetch を致命的にしない。
  store_error 中は書込み停止・回復で自動再装填。
  submit の `NotSent` 誤報 latent bug も解消。

- **RA1 実用リリース候補: `c2271b8`**(release-0-2-0 先頭、
  コードは #171 merge コミット)。本追補の docs コミットのみが
  その後に続く。
- Mac `~/.cargo/bin/ac` を `c2271b8` で再 install、daemon
  restart 済み。WSL2 も同手順で更新。
- 判定: §7 の条件は両方解消。**RA1 を freeze する**。

残存の人間境界: キーチェーン SecurityAgent ダイアログ承認
(未承認時は credential store 経路が bounded degrade で
anonymous 継続)、実 atcoder.jp 認証(#51)・実提出、
Dropbox 実 fetch(#100)、Windows ネイティブ対話(#52)、
release-0-1-0→main(PR #4)。

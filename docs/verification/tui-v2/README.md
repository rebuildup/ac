# TUI v2 実レンダラキャプチャ索引(Issue #457)

T07 統合受入に先立つ、TUI v2 全 surface の実レンダラ PNG 一式。
**視覚合格は宣言しない**。独立した画像レビューのための証跡であり、
レビュー実施と合否判定は本索引の範囲外とする。

## 対象コード

- `code_sha`: `4f64aea60c9783eebeee3f7e8d1ac009d7b7243c`(branch `457` head。
  manifest 各行の `code_sha` と一致。scenario/harness の今回差分は
  Rust コードを含まず、証跡 commit に同梱される)
- `binary_sha256`: manifest の `binary_sha256` フィールド参照
  (`target/debug/ac`、debug build — `profile` フィールド参照)
- 解析系 scenario は pinned Charon(`AC_CHARON` または PATH 解決、
  manifest の `charon` フィールド参照)を使用。`charon: sleep|fail`
  は deterministic な running/failed 状態を作る stub、`charon: none`
  は未導入状態を作る
- `# watch_ms: 0` は daemon の source-save watcher を無効化する
  (`AC_ANALYZE_WATCH_MS=0`)。`prep: stale` が書き換えた durable
  record を watcher が heal しないよう、join spawn 時と replay 時の
  両方へ伝播する

## 構成

- `120-36-dark/` `120-36-light/` `120-36-terminal/`(terminal は
  `tui-theme=terminal` ANSI fallback)、`80-24-dark/` `60-20-dark/`
  `100-30-dark/` — 各 53 scenario 分の PNG
- `manifest.jsonl` — 1 行 1 キャプチャ。`file` / `sha256` /
  `scenario` / `size` / `theme` / `state` / `fixture` / `charon` /
  `asserts` / `description` / `repro` / `code_sha` / `binary_sha256` /
  `profile` / `verify` / `run_id`。`# assert@<label>:` の checkpoint
  assert は manifest の `asserts` には含まれず、同一 run の journal
  frame 番号が `verify` フィールドに記録される

### freeze の範囲(第3回レビュー comment-7545717704 後の局所ゲート)

manifest が certify するのは **journal gate を通過して再取得した
117 件のみ** である。内訳は review-3 の局所再提出ゲート対象:

- `alg/analysis/*` 8 scenario 全サイズ — 実 Charon 成功/失敗/stale/
  running/blocked の状態分離と数値 bound(Max `estimate 1e5`)
- `alg/submit-confirm` / `alg/submit-dialog` / `alg/submit-preview` —
  VR07 の preview→confirm→receipt checkpoint
- `alg/problem-b`(docked band のみ) + `alg/problem-picker`
  (Compact/Narrow の Ctrl+B picker)
- `alg/home` `alg/statement` `alg/submissions` `alg/clipboard`
  `alg/tests/ce` — 全 config
- `alg/tests/detail` `heur/pop/overview` `heur/pop/evaluation` —
  120x36 dark(残 config は legacy、最終 freeze で全件化)
- `heur/pop/compare` `heur/pop/holdout` — AHC の誤到達していた
  Compare/holdout を対象 ID 付きで全 6 config 再取得

残りの PNG は前回 freeze(`605dc12` / code `c2ff415`)由来の legacy で、
manifest 行を持たず本候補の証明には使わない。局所ゲートの独立
レビュー通過後、最終 freeze で全 scenario を journal gate 付きで
再取得し manifest を全件化する。

寸法は JetBrainsMono Nerd Font 14px・padding 0 で校正済み
(120x36 → 1108x586px、80x24 → 748x408px、60x20 → 572x334px、
100x30 → 928x497px)。

## シナリオ成立の検証

状態検証は **撮影と同一実行** に紐付く。`run.sh` は `AC_TUI_JOURNAL`
で TUI に計装し、描画された全 frame の route/overlay/link と画面
grid を journal に記録する。VHS 完了後、`verify-state.sh` が同じ
journal を評価する — 別 PTY の replay ではない。

- `# assert:` — **最終 frame** に全文字列が存在すること
- `# assert@<label>:` — tape 中の `Checkpoint <label>` 以降、
  scenario 記述順の部分列として各 assert が単一 frame に bind する
  こと(preview/confirm/receipt 等の遷移途中状態を検証)

検証に失敗した capture は PNG も manifest 行も生成しない
(`VERIFY-FAIL` で work dir を保持)。manifest の `verify` /
`run_id` フィールドが検証結果と journal を紐付ける。

`assert.sh` は開発用の別 PTY replay ツールとして残るが、受入証拠と
しては使わない — journal gate が正本である。

assert は画面 text の存在確認であり、視覚品質の判定ではない。

### 検証器の負例(selftest)

`verify-state.sh --selftest` は誤受入の再現を回帰化する:
prepare 画面を compare 成功と誤認、running を finished と誤認、
checkpoint の順序逆転、空 journal — 全て reject されることを確認済み。

## 再現方法

```sh
scripts/tui-capture/run.sh <scenario> <120x36|80x24|60x20|100x30> <dark|light|terminal>
scripts/tui-capture/run.sh --list    # scenario 一覧
scripts/tui-capture/run.sh --verify  # manifest 全件の SHA-256 再検証
scripts/tui-capture/assert.sh <scenario>...  # 開発用 replay(受入証拠ではない)
```

前提: `vhs` 2.x(VHS は `Hide` 使用時に 0 フレームになる既知不具合が
あるため tape では未使用)、`ffmpeg`、fixture transport
(`scripts/scenarios/fixtures` = ALG、`scripts/tty-evidence/fixtures/ahc`
= AHC、空 dir = offline)。各 scenario は `# state:` / `# fixture:` /
`# charon:` / `# prep:` / `# auth:` メタ行で初期状態を宣言する。

- `# prep: heuristic` — `prep-heuristic.sh` が実 CLI 操作
  (toolset prepare → seeds define → experiment define → eval →
  compare → promote)で populated state を構築し、capture 毎に複製する
- `# auth: fixture` — fixture session credential を import し、
  submit preview/send が認証済み経路を通る
- `# charon: 1` — pinned Charon による実解析を待機する scenario

キー列は `scripts/tty-evidence/tui/v2alg.exp` `v2heur.exp`
`v2status.exp` の検証済み手順に対応する。

## シナリオ一覧

| scenario | 内容 | state | fixture |
|---|---|---|---|
| `entry/home` | Home 初回 surface(anonymous・session 無し) | `empty` | alg |
| `entry/home-offline` | Home・fixture transport 不通の offline/error 状態 | `empty` | bad |
| `entry/discover` | Discover コンテスト一覧 + 詳細 pane | `empty` | alg |
| `entry/status` | Status surface(anonymous account + sessions) | `empty` | alg |
| `entry/palette` | コマンドパレット(query 入力済み) | `empty` | alg |
| `entry/help` | Help overlay(action registry、F1/`?` alias) | `empty` | alg |
| `auth/browser` | Auth overlay・ブラウザ認証(主経路) | `empty` | alg |
| `auth/paste` | Auth overlay・cookie paste モード | `empty` | alg |
| `join/step1` | Join wizard Title step | `empty` | alg |
| `join/step2` | Join wizard Participation step | `empty` | alg |
| `join/step3` | Join wizard Workspace step | `empty` | alg |
| `join/review` | Join wizard Review step | `empty` | alg |
| `join/confirm` | Join confirm dialog(対象・participation・workspace を明示、VR03) | `empty` | alg |
| `join/done` | Join wizard 全段 checkpoint trace → workspace 遷移(VR03) | `empty` | alg |
| `alg/home` | Home(joined practice session が Recent に存在) | `joined\|main.rs` | alg |
| `alg/statement` | Algorithm Statement tab | `joined\|main.rs` | alg |
| `alg/tests/pass` | Algorithm Tests tab・全 case PASS | `joined\|main.rs` | alg |
| `alg/tests/wa` | Tests tab・wrong answer(first-diff FAIL) | `joined\|main-wrong.rs` | alg |
| `alg/tests/re` | Tests tab・runtime error verdicts | `joined\|panic.rs` | alg |
| `alg/tests/tle` | Tests tab・time limit verdicts | `joined\|tle.rs` | alg |
| `alg/tests/ce` | Tests tab・compile error(CE verdict label) | `joined\|ce.rs` | alg |
| `alg/tests/detail` | Tests tab・選択 case の detail(input/expected/actual/stderr、VR05) | `joined\|main-wrong.rs` | alg |
| `alg/analysis/source` | Analysis Source sub・実 Charon run finished + conclusion/extract(VR06) | `joined\|main.rs` | alg |
| `alg/analysis/spec` | Analysis Spec sub・auto spec.build 後の実 spec 抽出 | `joined\|main.rs` | alg |
| `alg/analysis/max` | Analysis Max sub・bound solve job | `joined\|main.rs` | alg |
| `alg/analysis/io` | Analysis IO sub・generation preview | `joined\|main.rs` | alg |
| `alg/analysis/source-running` | Source sub・auto pipeline 実行中(stub charon sleep) | `joined\|main.rs` | alg |
| `alg/analysis/source-failed` | Source sub・run failed(stub charon fail) | `joined\|main.rs` | alg |
| `alg/analysis/source-blocked` | Source sub・Charon 未導入で blocked | `joined\|main.rs` | alg |
| `alg/analysis/source-stale` | Source sub・実 report 上の stale record(watch off) | `joined\|main.rs` + `prep:stale` | alg |
| `alg/submissions` | Algorithm Submissions tab(anonymous・履歴空) | `joined\|main.rs` | alg |
| `alg/submit-preview` | submit preview → auth-required notice(VR07) | `joined\|main.rs` | alg |
| `alg/submit-confirm` | fixture auth で submit preview → confirm(sha256+bytes 明示)→ 送信 → receipt checkpoint(VR07) | `joined\|main.rs` + `auth:fixture` | alg |
| `alg/submit-dialog` | submit confirm dialog 単体(VR07 中間状態) | `joined\|main.rs` + `auth:fixture` | alg |
| `alg/clipboard` | Statement tab・clipboard target picker | `joined\|main.rs` | alg |
| `alg/problem-b` | Algorithm workspace・sidebar 経由の problem 切替(docked band のみ) | `joined\|main.rs` | alg |
| `alg/problem-picker` | 同上・Compact/Narrow band の Ctrl+B picker 経由 | `joined\|main.rs` | alg |
| `heur/home` | Home(joined heuristic session が Recent に存在) | `joined-ahc` | ahc |
| `heur/overview` | Heuristic Overview tab・empty state | `joined-ahc` | ahc |
| `heur/toolset-form` | Heuristic Prepare toolset form | `joined-ahc` | ahc |
| `heur/seeds` | Heuristic Seeds tab・empty state(toolset 未準備) | `joined-ahc` | ahc |
| `heur/seed-form` | Heuristic Seed define form | `joined-ahc` | ahc |
| `heur/evaluation` | Heuristic Evaluation tab・empty state | `joined-ahc` | ahc |
| `heur/compare` | Heuristic Compare tab・empty state | `joined-ahc` | ahc |
| `heur/submissions` | Heuristic Submissions tab | `joined-ahc` | ahc |
| `heur/submit-preview` | populated submit preview → confirm overlay | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/overview` | populated Overview(toolset ready・experiment x1・eval completed・solver2 promoted) | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/seeds` | populated Seeds(seed set 1-20 展開済み) | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/evaluation` | populated Evaluation(completed 40/40・challenger solver) | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/compare` | populated Compare(candidate 比較) | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/submissions` | populated Submissions(candidate 名 + verdict 主導、内部 UUID 非表示) | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/submit` | populated fixture submit → confirm(sha256+bytes)→ 送信 → 履歴 accepted(VR07) | `joined-ahc` + `prep:heuristic` + `auth:fixture` | ahc |
| `heur/pop/holdout` | populated holdout eval(x1-holdout completed、eval-kind seed set) | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/promote` | Compare で challenger 選択 → promote confirm → baseline 切替 trace | `joined-ahc` + `prep:heuristic` | ahc |

## VR01–VR08 対応表(再レビュー comment-7536296371 是正後)

| VR | 内容 | 対応 | 主な証跡 scenario |
|---|---|---|---|
| VR01 | Home 等で無関係な sidebar 操作を出さない / footer の `Ctrl+p Commands` 重複 / Connected と reconnecting notice の同時表示 / link notice の残留 | 実装済(sidebar は Algorithm/Heuristic route 限定、footer は global hint を右側 1 箇所へ集約、link notice は Connected 継続で TTL 失効 + 矛盾文言を render 時抑制) | `entry/home`, `alg/home`, `heur/home` |
| VR02 | Discover 検索 field の role label / 狭幅で detail・Join ops へ到達不能 | 実装済(`in contests` label、detail pane 下端に次操作 hint を pin) | `entry/discover`(80x24/60x20 含む) |
| VR03 | Join の操作回数 trace / wizard→workspace 遷移証跡 / confirm が対象を示さない | 実装済(confirm は `Join <slug> · <participation> · <workspace>` を明示、`join/done` が title→participation→review→confirm→done を同一 run の checkpoint で検証) | `join/done`, `join/confirm` |
| VR04 | Statement meta が title/問題文と重複 / 日本語字間 | 実装済(meta は workspace context 行と重複する problem/limits を除去し `url` のみ残す。日本語の字間は CJK 全角幅の仕様であり描画 bug ではない — `width::width` は `unicode-width` で 1 文字 2 cell を正しく計上) | `alg/statement` |
| VR05 | Tests の CE が error 重複に見える / 狭幅で ops・detail へ到達不能 / Submit が context action でない | 実装済(CE は `cases not run` を明示し summary を抑制、72 未満で kind 列を落とし metric 列を確保、footer rank で Run→Submit を先頭化) | `alg/tests/ce`, `alg/tests/detail`, `alg/tests/*` |
| VR06 | 実 Charon 解析の成功・条件付き・Unknown・stale・running・failed を分離 scenario + value-bound assert で証明 | 実装済 — auto `spec.build` → watcher queue → `source.analyze.state` が durable record と live run phase を reconcile して `analysis` verdict(none/unknown/stale/fresh/running/queued/failed/cancelled/timed_out)を返し、Source sub が state 行 + per-resource conclusion + extraction provenance を描画 | `alg/analysis/*` 8 件 |
| VR07 | submit の次操作 notice 全幅 / preview・confirm・receipt の checkpoint assert / submission table の列境界 / heur preview の hash・language | 実装済(confirm/preview は pinned `sha256`+`byte_length`+language を明示、submission table は `data_table` で列分離、auth 失敗 notice は sign-in 手順を bound 表示。checkpoint assert で preview/confirm/receipt を同一 run 検証) | `alg/submit-confirm`, `alg/submit-preview`, `heur/pop/submit`, `heur/submit-preview` |
| VR08 | Help 主キー `?`/`F1` 表記揺れ / Help 導線 | 実装済(主キー F1・`?` alias、Home row も F1 表記、Help quick start を Get problem フローへ更新) | `entry/help`, `entry/home` |
| AHC | compare/evaluation の truncation / baseline 識別 / promote・submit・detail ops の狭幅到達 / submission history の ID→name / holdout・promote trace | 実装済(`data_table` の gap 計算修正で右端列 clip を解消、Evaluation/Compare に `(baseline)` marker、submission history は candidate+verdict+日時主導、prep が eval-kind seed set で `x1-holdout` completed を構築、`pop/promote` が confirm→baseline 切替を checkpoint 検証) | `heur/pop/*` 8 件 |

## 未検証・外部ゲート(本証跡の範囲外)

- 実 AtCoder アカウントでの `ac login` / TUI Sign in(credential を
  取り扱えないため全 scenario anonymous/fixture のみ)
- Chrome Web Store 公開経路の extension 導入(ADR-0018 で追跡)
- Dropbox token 環境での system case 実 download
- heuristic populated state は fixture transport 上の実 CLI 操作で
  構築(`prep:heuristic`)。eval は fixture scorer 40/40 で完走するが、
  実 contest 規模の toolset/Evaluation 時間は対象外

# TUI v2 実レンダラキャプチャ索引(Issue #457)

T07 統合受入に先立つ、TUI v2 全 surface の実レンダラ PNG 一式。
**視覚合格は宣言しない**。独立した画像レビューのための証跡であり、
レビュー実施と合否判定は本索引の範囲外とする。

## 対象コード

- `code_sha`: `57840200bf636d81290666612400dc2dfbcfc7d7`
  (branch `457`、PR #463 + PR #467 の merge 済み統合候補)
- `binary_sha256`: `76eb4212a9de8c17b124dd6ce6b643284db826013399be817722a8ae396ef0b2`
  (`target/debug/ac`、debug build — manifest の `profile` フィールド参照)
- 解析系 scenario は pinned Charon(`AC_CHARON` または PATH 解決、
  manifest の `charon` フィールド参照)を使用
- freeze 後の HEAD `03da64d` は `ac-daemon`/`ac-services` の
  store root 絶対パス化の Windows CI 修正のみで、TUI 描画コードに
  差分はない。等価性は HEAD binary での再撮影 4 scenario
  (`entry/home`, `alg/analysis/io`, `heur/pop/overview`,
  `alg/tests/ce` @120x36 dark)で確認: 画面 text assert は全件
  green。PNG 差分は全画素の 0.3〜1.5% で、ほぼ全てが ±1〜2 RGB の
  アンチエイリアス noise、残りも cursor/選択強調の描画タイミングに
  起因する局所差分であり、文字・状態の内容差は確認されなかった

## 構成

- `120-36-dark/` `120-36-light/` — 全 scenario、計 90 枚
- `80-24-dark/` — 全 scenario、計 45 枚
- `60-20-dark/` `100-30-dark/` — resize stress、各 45 枚
- `120-36-terminal/` — `tui-theme=terminal`(ANSI fallback)、45 枚
- `manifest.jsonl` — 1 行 1 キャプチャ。`file` / `sha256` /
  `scenario` / `size` / `theme` / `state` / `fixture` / `charon` /
  `asserts` / `description` / `repro` / `code_sha` / `binary_sha256` /
  `profile`

寸法は JetBrainsMono Nerd Font 14px・padding 0 で校正済み
(120x36 → 1108x586px、80x24 → 748x408px、60x20 → 572x334px、
100x30 → 928x497px)。

## シナリオ成立の検証

各 scenario の `# assert:` 行は `scripts/tui-capture/assert.sh` が
実ターミナル replay で検証する(最終画面の text に全 assert 文字列が
存在すること)。本 freeze では全 scenario の assert が green。
assert は画面 text の存在確認であり、視覚品質の判定ではない。

## 再現方法

```sh
scripts/tui-capture/run.sh <scenario> <120x36|80x24|60x20|100x30> <dark|light|terminal>
scripts/tui-capture/run.sh --list    # scenario 一覧
scripts/tui-capture/run.sh --verify  # manifest 全件の SHA-256 再検証
scripts/tui-capture/assert.sh <scenario>...  # 画面 state assert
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
| `join/confirm` | Join confirm dialog(VR03 sized overlay) | `empty` | alg |
| `alg/home` | Home(joined practice session が Recent に存在) | `joined\|main.rs` | alg |
| `alg/statement` | Algorithm Statement tab | `joined\|main.rs` | alg |
| `alg/tests/pass` | Algorithm Tests tab・全 case PASS | `joined\|main.rs` | alg |
| `alg/tests/wa` | Tests tab・wrong answer(first-diff FAIL) | `joined\|main-wrong.rs` | alg |
| `alg/tests/re` | Tests tab・runtime error verdicts | `joined\|panic.rs` | alg |
| `alg/tests/tle` | Tests tab・time limit verdicts | `joined\|tle.rs` | alg |
| `alg/tests/ce` | Tests tab・compile error(CE verdict label) | `joined\|ce.rs` | alg |
| `alg/tests/detail` | Tests tab・選択 case の detail(input/expected/actual/stderr、VR05) | `joined\|main-wrong.rs` | alg |
| `alg/analysis/source` | Analysis Source sub・job state + report | `joined\|main.rs` | alg |
| `alg/analysis/spec` | Analysis Spec sub・spec build 後 | `joined\|main.rs` | alg |
| `alg/analysis/max` | Analysis Max sub・bound solve job | `joined\|main.rs` | alg |
| `alg/analysis/io` | Analysis IO sub・generation preview | `joined\|main.rs` | alg |
| `alg/submissions` | Algorithm Submissions tab(anonymous・履歴空) | `joined\|main.rs` | alg |
| `alg/submit-preview` | submit preview → auth-required notice(VR07) | `joined\|main.rs` | alg |
| `alg/submit-confirm` | fixture auth で submit preview → confirm → 送信 → 履歴 receipt | `joined\|main.rs` | alg |
| `alg/clipboard` | Statement tab・clipboard target picker | `joined\|main.rs` | alg |
| `alg/problem-b` | Algorithm workspace・sidebar 経由の problem 切替 | `joined\|main.rs` | alg |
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
| `heur/pop/submissions` | populated Submissions(履歴空・submit 前) | `joined-ahc` + `prep:heuristic` | ahc |
| `heur/pop/submit` | populated fixture submit → confirm → 送信 → 履歴 receipt(solver2) | `joined-ahc` + `prep:heuristic` + `auth:fixture` | ahc |

## VR01–VR08 対応表

| VR | 内容 | 対応 | 主な証跡 scenario |
|---|---|---|---|
| VR01 | Home 等で無関係な sidebar 操作を出さない | 実装済(sidebar を Algorithm/Heuristic route 限定化) | `entry/home`, `alg/home`, `heur/home` |
| VR02 | Discover 詳細の notice 省略なし全文表示 | 実装済(2 行折返し分割) | `entry/discover` |
| VR03 | Confirm dialog を内容サイズ化 | 実装済(`layout::confirm_rect`) | `join/confirm` |
| VR04 | Statement meta を breadcrumb と重複しない 3 行へ圧縮 | 実装済 | `alg/statement` |
| VR05 | case detail に Input/Expected/Actual/Stderr/failure、CE-primary verdict | 実装済(build 失敗時は CE label を明示) | `alg/tests/detail`, `alg/tests/*` |
| VR06 | 自動 job の current/stale/running/blocked 表示 | 実装済 — auto 解析 pipeline(PR #467)は本統合候補に merge 済み。problem 選択時の auto `spec.build` → watcher queue → `source.analyze.state` IPC で Analysis tab に state/conclusion を描画 | `alg/analysis/*` |
| VR07 | submit 失敗時の次操作 + キー表示 | 実装済(daemon reason を 48 字に bound し sign-in hint を保証) | `alg/submit-preview`, `heur/submit-preview` |
| VR08 | Help 主キーを F1 化(`?` alias 維持) | 実装済 | `entry/help` |

## 未検証・外部ゲート(本証跡の範囲外)

- 実 AtCoder アカウントでの `ac login` / TUI Sign in(credential を
  取り扱えないため全 scenario anonymous/fixture のみ)
- Chrome Web Store 公開経路の extension 導入(ADR-0018 で追跡)
- Dropbox token 環境での system case 実 download
- heuristic populated state は fixture transport 上の実 CLI 操作で
  構築(`prep:heuristic`)。eval は fixture scorer 40/40 で完走するが、
  実 contest 規模の toolset/Evaluation 時間は対象外

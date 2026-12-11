# OpenCode TUI 実観察記録(T01 設計証拠)

TUI v2 設計の参照実装として OpenCode TUI を実端末(PTY)で観察した記録。
観察日: 2026-12-04。対象: `opencode` v2.4.4(mise `github:anomalyco/opencode@2`)。
参照文書: <https://opencode.ai/docs/cli/tui/> /
<https://opencode.ai/docs/cli/keybinds/> /
<https://opencode.ai/docs/cli/config>。

## 観察方法と再現条件

- `expect` で疑似端末を割当、`stty rows 36 cols 120` で `opencode` を起動。
- OpenTUI(opencode の renderer)は起動時に端末 capability を問い合わせるため、
  観察ハーネスが実端末相当の応答を返した(後述「再現手順」)。
- 画面再構成は `scripts/tty-evidence/vt100dump.rs` を使用。同期出力
  (`ESC[?2026h/l`)と絶対座標書き込みを含むため、再構成結果は最終グリッドの
  近似であり、部分書き込みの残像が端に出ることがある。レイアウト・順序・
  寸法の証拠としては有効。
- 生の端末出力(typescript)を `*.raw` として併置し、色・属性の一次証拠とした。

## 観察した画面(120×36)

| ファイル | 状態 | 操作 |
|---|---|---|
| `home.txt` | Home(セッション入力画面) | 起動直後 |
| `palette.txt` | Command palette | `ctrl+p` |
| `menu.txt` | Open menu(最近の session/project) | `ctrl+o` |
| `session-new.txt` | Home と同一(新規 session は Home が兼ねる) | `ctrl+x` `n` |
| `sidebar.txt` | Home(空 session では sidebar に実質差なし) | `ctrl+x` `b` |
| `workspace.txt` | Session workspace(既存 session を open) | menu で Enter |
| `workspace-sidebar.txt` | Session workspace + sidebar | `ctrl+x` `b` |

## 構造上の観察(設計への対応)

- **chrome は上端 header ではなく下端 status bar**。`workspace.txt` 最終行は
  左に `~/work/video-editor-concept:396`(project:path:branch 相当)、右に
  `15.1K · $0.00  ctrl+p commands`。ac v2 の「上端1行 header + 下端1行
  footer」構成とは異なり、OpenCode は文脈(対象名)を下端左、状態・
  shortcut を下端右に置く。ac は画面契約の header/footer を維持しつつ、
  「対象コンテキストを常時識別できる」要件を footer/header の対象名で満たす。
- **Home は中央寄せの単一 column**。logo(ASCII art)→ 入力 card → 下端
  status bar。session 一覧は独立画面ではなく `ctrl+o` の modal「Open」に
  集約され、Sessions / Projects の2 section を持つ。検索欄が先頭、
  `esc` ヒントが dialog 右上。ac の Home recent contests + Discover への
  分離はこの「一覧は picker、一次操作は Home」と同型。
- **palette は中央 modal**。「Search commands」見出し、右上 `esc`、
  section(Suggested / VCS …)ごとの action 行は `┃` accent gutter +
  action 名 + 右端 key hint。ac の palette 契約(query→matching actions、
  key/title 表示)と一致。OpenCode は action を section 分けするが、
  ac は context 優先順位付けを採用(画面契約 §3 palette)。
- **sidebar は右側の補助 pane**(`ctrl+x b` で toggle、leader=`ctrl+x`)。
  幅は内容依存(実測 ~38 cells @120列)。session title(bold)→ Context
  (tokens/spent)→ MCP 接続状態の順で、選択・進捗ではなく「対象の属性」
  を出す。ac の sidebar は「問題/実験の選択と進捗」に限定する契約
  (screen-contract §1)であり、OpenCode の属性表示とは役割が異なる点に
  注意。ac は契約どおり選択リスト型を維持する。
- **入力 card は左 `┃` accent border + 下辺 `╹▀▀…`**、内部に placeholder
  と mode/model 行。ac は modal/入力欄のみ枠を許容する契約(§2)なので、
  この「入力欄だけ枠」の発想は一致する。
- **メッセージ面は全面利用・罫線なし**。user prompt は `┃` gutter +
  surface(#141414)背景で識別し、assistant 本文は gutter なし。
  「全領域の枠囲いをしない」ac 契約と整合。
- **状態色は semantic ではなく model/status の文字**(`Build · GLM-5.3-Flash ·
  22h 42m`)。ac は AC/PASS/WA 等の状態を色+ラベル併記する契約で、こちらが
  より厳しい(§2)。OpenCode の「色を絞り文字で状態を示す」抑制は採用する。

## テーマ実測値(raw escape から採取)

OpenCode 既定 dark テーマ(opencode 内蔵、端末 truecolor):

| 用途 | RGB | ac v2 token 対応 |
|---|---|---|
| canvas 背景 | `#080808` | canvas |
| user msg / sidebar 面 | `#141414` | surface |
| 入力 card 面 | `#202020` | surface(+1段) |
| 本文 | `#FFFFFF` | text |
| muted/placeholder | `#808080` | muted |
| dim 補助 | `#343434`/`#525252` | divider/muted 間 |
| accent(gutter/選択) | `#7699FE` | accent |
| hover/強調面 | `#474747` 系 | selection |

ac v2 の theme token(screen-contract §2)は OpenCode の値を複製せず、
semantic role(canvas/surface/selection/text/muted/divider/accent/
success/error/warning/unknown)を維持したまま ac 独自の規範値を使う。
terminal-default は ANSI 16色 fallback、RGB 端末のみ RGB 出力(§2)。

## キーバインド観察

- `ctrl+p`: command palette(全 action 検索)
- `ctrl+o`: Open menu(最近の session/project、検索付き)
- `ctrl+x` = leader。`ctrl+x b` sidebar、`ctrl+x n` new session、
  `ctrl+x l` session list、`ctrl+x q` exit
- `ctrl+c` / `ctrl+d`: exit
- `esc`: dialog close
- theme 切替の既定 keybind は `none`(設定で有効化)。ac は palette からの
  theme 切替を契約化済み(§5)で、OpenCode 既定より発見性が高い。

## 差分・未解決事項の正本への反映

- OpenCode の「下端 status bar 中心」構成は採用しない。ac は
  screen-contract §1 の「上端1行 header + 下端1行 footer」を維持する
  (対象名・接続状態を header、主要 action + Ctrl+P を footer に配置)。
  これは契約で既に確定済みであり、観察結果との矛盾ではなく「参照した
  構造のうち採用した部分/しない部分」の記録である。
- ac の sidebar は OpenCode の属性 pane ではなく選択/進捗 pane。
  情報の役割分担は両者で異なることを確認済み。設計変更不要。
- OpenCode は session 起点が chat prompt であり競技ドメインを持たない。
  ac の Home → Discover → workspace の競技フローは ac 独自要件であり、
  OpenCode に対応画面はない(模倣対象外)。

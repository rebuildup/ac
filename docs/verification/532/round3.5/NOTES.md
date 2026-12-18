# Round 3.5 — 標準/縮退の情報配置統一

対象: `abc487/c`（WA・spec あり・Charon blocked）を実 daemon + 実 PTY で撮影。
バイナリ: `release-0-5-0` @ `40dab84`（PR #555 `140399a`）、
`/Users/rebui/ac-work/cp/.tools/bin/ac`、daemon pid 56482。

## 変更内容

縮退バンド（50×18）の bar/body を「各 fact はどちらか一方にのみ置く」モデルへ統一。

- Target: identity+source を bar 行へ統合し本文行を廃止（絶対パス/URL は従来どおり detail 側）
- Analysis: bar が `blocked · spec✓ · 2 sym · 1 unpars…` を担い、本文は制約行のみ
  （status/error/spec-incomplete/`== constraints ==` 見出しの重複を解消）
- Test: bar は `fresh` のみ、verdict 行・fails・`lim …`・case 行は本文に一度だけ
  （round3.4 では bar `0p/0e of 2 · max 209ms` と本文 verdict が重複していた）
- Submissions: bar が `auto off · req comparable`、本文は `no submissions yet` のみ
  （round3.4 では同一文言が bar/body に二重、計3重だった）
- 標準バンド（80×24）の描画経路は不変。`need_heights` に floors を追加したのみ。

## 証跡

- `wa-c-50x18.{png,txt}` — Proof 条件の主対象。無操作で以下を確認:
  - 数値制約 3 件: `1 <= N <= 500` / `1 <= A_i <= 1000000` / `1 <= j <= 1000000`
    （`all_inputs_integer` は 4 行目の predicate）
  - テスト判定: `2 cases · 0 pass · 2 fail · max 209ms · 1.8MiB` + `fails … WA(dL1)`
  - 時間/メモリと制限: verdict 内 `209ms · 1.8MiB` + `lim 2000ms / 1.0GiB` + case 行
  - 提出状態: `auto off · req comparable` + `no submissions yet`
- `wa-c-80x24.{png,txt}` — 非退行確認。テキストは round3.4 の `wa-c-80x24.txt` と
  diff ゼロ（標準バンド不変）。

## 比較（round3.4 50×18 との対応）

| fact | round3.4 | round3.5 |
| --- | --- | --- |
| unit identity | bar `abc487/c` + body `abc487/c · src/c.rs` | `▸ abc487/c · src/c.rs` 1 行 |
| analysis state | bar + `spec ready · analysis blocked` + error + `spec incomplete` + 見出し | bar `blocked · spec✓ · 2 sym · 1 unpars…` + 制約行 |
| test verdict | bar `0p/0e of 2 · max 209ms` + 本文 verdict（重複） | 本文 verdict のみ |
| submit | bar `… · no …` + `submit auto off…` + `no submissions yet`（3 重） | bar state + `no submissions yet` |

## 追補 — ineligible Submit の body 重複解消（`dce256e` / PR #557）

`local-check` @ 50×18 の実画面レビューで、Submit が ineligible（local work
unit）な場合に bar `n/a — local work unit` と body `submit n/a — …` が
同一 fact を二重表示していることを確認。原因は `need_heights` の floor が
`wants[i].max(1)` で want=0 でも body 1 行を強制していたこと。

- `need_heights`: floor を `floors[i].min(wants[i])` に変更し、starved
  経路でも `want == 0` をスキップ。標準バンドは全 want ≥1 で不変
- `test_want`: report 無し経路で `draw_tests` が必ず出す message 行を
  無条件計上（従来 `.max(1)` が隠していた want/draw 不整合）
- `pass-localcheck-50x18.{png,txt}`: 修正後、Submit は bar 1 行のみ

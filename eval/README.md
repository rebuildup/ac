# AC-19 corpus evaluation (#390)

AC-19「有用な上界」の厳密評価を Git から再現するための固定コーパスと
評価ハーネス。評価対象はチェックアウト中のブランチの `ac-resource`
であり、結果はブランチ間で比較可能。

## 構成

- `corpus-map.txt` — 40 タスクの一覧。`<task_id> <io_kind> <repo>
  <relpath>`。`<io_kind>` は I/O 系統の明示分類（`std` / `ext`、
  ext = proconio 等の外部 IO クレート）。`<repo>` は採点対象
  ソースの出自（mapapt / paruma / mutekichi）であり、I/O 分類には
  使わない。
- `refs.tsv` — 参照ソリューション repository の URL と固定コミット
  SHA。`corpus/<task_id>/` に展開済みの入力（`Cargo.toml`、
  `src/main.rs`、`analysis/statement.html`、`analysis/spec.meta.json`）
  がコミットされているため、評価自体にネットワークは不要。
- `corpus/<task_id>/` — タスクごとの problem_dir。`ac-eval run` に
  そのまま渡せる。
- `statement.html` は AtCoder の問題文、`spec.meta.json` は取得元
  URL・`fetched_at`・`content_hash` を記録したプロvenance sidecar。

## 再現手順

```sh
cargo build -p ac-eval

# 全タスク実行（AC_CHARON にピン留めした Charon バイナリを指定）
AC_CHARON=/path/to/charon eval/run.sh /tmp/ac19-results 4

# 集計（ac19 厳密ゲート・inclusive・io_bind・独立参照との比較）
cargo run -p ac-eval -- summarize eval/corpus-map.txt \
  /tmp/ac19-results <label> /tmp/ac19-out
```

個別タスクは `cargo run -p ac-eval -- run eval/corpus/<task_id>
<task_id> <out.json>` で実行できる。`ac-eval run` は
`ac analyze source` と同じライブラリパイプラインを段階計測付きで
再現し、`<out.json>` に bounds・binding・所要時間を書く。

## AC-19 判定規則（正本）

`ac-eval summarize` の `ac19` 判定は以下を全て要求する。いずれか
欠けた場合は計上しない（評価値低下は許容し、基準は緩めない）。

- binding 適格性: `status` が failed/unsupported でなく、spec
  一致 binding が 1 件以上あること（AC-19 の failed/zero-binding
  opaque 除外）。
- 導出: `exact` / `upper_bound` / `interval`。
- 非 vacuous（`lower == upper == 0` を除く）、非自明
  （数値 hi ≤ 1e15、または 'unknown' を含まない記号式）。
- `cost_component` / `termination` の unresolved なし、
  unresolved/evidence に opaque/unmodeled touch なし。
- 入力由来: `variables` の**全要素**が `variable_spans` に span を
  持ち、その span が spec 一致 binding の `entry_call_span` に一致
  すること。`variables` に無い余分キー、span 欠損、未 bind の
  consume site（選択判別子等）由来は verified としない
  （`unbound` として区別）。変数なし（定数上界）は由来自明として
  扱うが他条件は同じ。
- 仮定: 全て discharged（未検証仮定は失格）。
- 独立参照比較: タスク×`cost_kind` ごとの手導出参照
  （`summarize.rs` の `reference()`、問題制約とソースから導出、
  解析器出力を参照にしない）が存在し、判定が `confirmed` または
  `symbolic` であること。規則:
  - 数値 hi が 1e15 以下（信頼できる数値）: 参照数値があれば
    `hi <= ref` で `confirmed`、超過で `exceeded`。参照数値が
    無い資源量（例: abstract_steps）では `unverified`。
  - hi が非有限・欠落・1e15 超（飽和 artifact、AC-19 の退化規則）:
    清浄なパラメトリック式（定数でなく 'unknown' 無し、変数が
    spec 相関 verified）なら `symbolic`。それ以外は `unverified`。
  - 参照エントリ自体が無い量は `no_reference` で計上しない。
  - 参照値は無条件の硬い閾値ではなく、宣言した問題制約 domain・
    保証（worst-case upper）・資源量の上での独立上界である。

## 固定母集団と完全性

- C/D ゲートの分母は manifest の C/D タスク集合で固定（20）。
  結果欠損は除外せず失敗として計上する。
- manifest は 40 タスク・C/D 20・task_id 一意・suffix が
  b/c/d/e・io_kind が std/ext であることを検査し、違反または
  結果欠損がある評価は `eval_complete=false` で
  `gate_cd_ac19_pass=false` となる。

## 注意

- `refs.tsv` の SHA は評価時点で固定したものであり、上流の更新を
  取り込む場合は SHA と `corpus/` の内容を同時に更新する。
- `analysis/spec.json`・`analysis/bounds/` は評価の出力であり
  コミット対象外。`spec.meta.json` の `content_hash` が
  `statement.html` の同一性を保証する。

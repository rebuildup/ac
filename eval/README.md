# AC-19 corpus evaluation (#390)

AC-19「有用な上界」の厳密評価を Git から再現するための固定コーパスと
評価ハーネス。評価対象はチェックアウト中のブランチの `ac-resource`
であり、結果はブランチ間で比較可能。

## 構成

- `corpus-map.txt` — 40 タスクの一覧。`<task_id> <repo> <relpath>`。
  `<repo>` は採点対象ソースの出自（mapapt / paruma / mutekichi）で、
  I/O バインド系統の分類に使う。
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

## 注意

- `refs.tsv` の SHA は評価時点で固定したものであり、上流の更新を
  取り込む場合は SHA と `corpus/` の内容を同時に更新する。
- `analysis/spec.json`・`analysis/bounds/` は評価の出力であり
  コミット対象外。`spec.meta.json` の `content_hash` が
  `statement.html` の同一性を保証する。

# RA2-6c: collect adapter chain 修正の効果測定(driver-300)

#289 RA2-6c の第 2 段階。[分類記録](289-ra2-6c-binding-mismatch-classification.md)
で特定した `spec_tail_unconsumed` ×26 の根本原因(collect adapter chain
の入力読み落とし)を #300 / PR #301 で修正し、同一コーパスで再測定した
記録。

## 修正内容(要約)

- `Extra` に `iter_range: Option<(Prov, Prov)>` を追加し、`Range` 起点の
  アダプタチェーン(`map`/`filter` 等)を通じて innermost `Range` の
  provenance を伝播。`skip_while`/`take_while` は data-dependent のため
  伝播しない。
- `apply_collect` が `Map<Range, Closure>` 型を検出し、シム関数を解釈して
  `nodes_read_input` が真の場合のみ `Repeat` ノードを合成。trip は
  `start == Prov::Const` のときのみ採用。
- 純粋 collect(例: `(0..n).map(|i| i*i)`)は従来経路へフォールスルーし、
  幻の `Repeat` を出さない(回帰テスト `pure_collect_map_gains_no_phantom_repeat`)。

## driver-300 再測定結果

同一ハーネス(driver-289 と同一 40 タスク・同一 spec/statement)で
`results/driver-300` を採取。

| mismatch kind | driver-289 | driver-300 |
| --- | --- | --- |
| `spec_tail_unconsumed` | 26 | 13 |
| `trip_unverified` | 4 | 1 |
| `discriminant_unverified` | 2 | 2 |
| 合計 | 32 | 16 |

- 解消した 16 タスクは全て mismatch 0。`binding.status` は
  `opaque_reads` 残存のため `partial` のまま(正直な評価を維持)。
- `trip_unverified` も 3 件解消(abc477_e / abc480_d / abc486_b)。
  collect 修正が repeat trip の `Exact` 検証まで通した。
- summarize ゲートは不変(incl 10/20、ver 0/20)。`useful_ver` には
  引き続き RA2-6b(spec 相関検証)が必要で、binding 改善だけでは
  AC-19 ゲートは動かない。

## 残り 16 mismatch の分類

### ext/proconio 系 13 件(`binding: failed`)

abc478_e, abc479_b/c/d/e, abc480_e, abc481_e, abc482_e, abc483_e,
abc484_d/e, abc486_e。代表例(abc479_b)は paruma 流
`input! { n: usize, xs: Chars }` マクロで、proconio の入力取得が
マクロ展開 + 独自 scanner 経由のため ac-binding の contract 体系に
載らず、読み取りイベント自体が trace に現れない。個別の
`spec_tail_unconsumed` はその結果。RA2-6d の判断対象
(W2 再評価 or §12.4 断片縮小)。

### std 系残 3 件(`binding: partial`)

- **abc482_b** `trip_unverified` + `spec_tail_unconsumed`:
  `for i in 0..5 { io.next_string() }` が固定長 5 回の行読み。
  プログラム側 `Repeat{5}` が spec 上の非 repeat 位置に着地し、
  さらに scalar 4 件が未消費。spec 抽出形状(行読みの表現)と
  プログラム構造のずれが根本で、binding 単独では解けない可能性が高い。
- **abc477_d / abc482_c** `discriminant_unverified`:
  `for _ in 0..q { match t { 1 => read x, _ => read c } }` 型。
  choice(2 arms)の discriminant を consume したが、どの arm が
  選ばれたかを値レベルで検証できていない。`if`/`match` 分岐読みの
  trace 表現が必要な独立機能。

## 結論

- collect adapter chain は std mismatch の 81% を占める単一根本原因
  だったが、修正で消えたのは 16/32 件。残りは (a) ext の proconio
  opaque I/O 13 件(RA2-6d 判断待ち)、(b) spec 形状ずれ 1 件、
  (c) discriminant 検証 2 件の 3 系統に分解できた。
- binding `partial`→`matched` への残り距離は主に RA2-6d の ext
  判断と discriminant/spec-shape の 2 機能に依存する。

## 参照

- PR #301(`300: bind collect adapter chains that read input per element`)
- `crates/ac-binding/src/interpret.rs` `apply_collect` /
  `adapter_collect_repeat` / `iter_range`
- `crates/ac-binding/tests/binding.rs` `collect_map_binds_per_element_reads` /
  `pure_collect_map_gains_no_phantom_repeat`
- 集計元: `.tmp/ra2-eval/results/driver-300/*.json`(git 管理外)、
  対比 `results/driver-289/*.json`

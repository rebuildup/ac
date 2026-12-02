# RA2-6c: binding mismatch 分類(driver-289 コーパス)

#289 RA2-6c の第 1 段階。driver-289(同一コーパス 40 問・release-0-4-0
系パイプライン)の `binding.mismatches` を全件分類し、修正可能な上位
パターンの根本原因をコードレベルで特定した記録。

## 集計

| kind | 件数 | 該当 task |
| --- | --- | --- |
| `spec_tail_unconsumed` | 26 | std/paruma/mutekichi 計 26 task(下記一覧) |
| `trip_unverified` | 4 | abc477_e, abc480_d, abc482_b, abc486_b |
| `discriminant_unverified` | 2 | abc477_d, abc482_c |

binding status は std 28 件中 `partial`/`failed` が大半、ext(proconio
系)12 件は全件 `failed`(opaque I/O、RA2-6d の判断対象)。

## パターン 1: `spec_tail_unconsumed` ×26 — collect adapter chain の入力読み落とし

**全 26 件のソースに `.collect(` / `collect::<` が存在する**ことを確認
(機械集計)。典型形は

```rust
let a: Vec<u32> = io.collect(n);   // (0..n).map(|_| self.next()).collect()
```

### 根本原因

`crates/ac-binding/src/interpret.rs` の `apply_collect`:

```rust
if arg0_ty.is_some_and(|t| {
    contract::type_contains_pub(t, "core::ops::range::Range")
        || contract::type_contains_pub(t, "alloc::vec::Vec")
}) {
    // pure materialization → return None(消費イベントを出さない)
}
```

`type_contains_pub` はジェネリクス引数を再帰的に走査するため、
`Map<Range<usize>, Closure>` のような **adapter chain も「Range を含む」
と判定され pure 扱い**になる。しかし `map` の closure が `self.next()`
のように要素ごとに入力を読む場合、実際の読み取りは iterator の
`call_mut`(例: `b::collect::call_mut`)内部の loop で行われる。

`Iterator::collect` は `ContractKind::Collect` の外部コントラクトとして
処理され内部関数は inline されないため、**要素ごとの `str.iter.next`
consume とそれを囲む `Repeat` trace node が trace に一切現れない**。
結果として spec 側の `Schema::Repeat`(count `add(-1,1,var:N)` ≡ N)が
消費されず committed tail として `spec_tail_unconsumed` になる。

裏付け: abc481_b の `io_summaries` で `b::main` の `token_consumes` は
2(n, k のみ)、`b::collect::call_mut` に `token_consumes: 1` が別関数
として計上されている — trace 側からは不可視。

### 修正の方向(未実装)

`apply_collect` で adapter chain(`Map`/`Filter`/`Enumerate` 等、closure
が入力を読みうる層)を含む collect を pure 扱いしないこと。完全な修正は
iterator protocol の inline(call_mut/next の解釈)か、少なくとも
「adapter 付き Range collect → `TraceNode::Repeat` + trip provenance +
要素 consume」を合成する経路が必要。trip は `apply_into_iter` の
`range_iters` 機構が `into_iter` 経由のみ記録する現状に対し、Range を
直接 iterator として使う形への拡張も要る。

**単純な narrowing(exact match のみ pure)は不可**: closure が入力を
読まない `(0..n).map(|i| i*i).collect()` まで Opaque 化し、現在
matched の問題を退行させる。closure/call_mut の入力読み有無を判定する
仕組みが先に必要。

## パターン 2: `trip_unverified` ×4 — 2 亜種

- **trip provenance が `Input{event}` のまま count と照合できない**
  (abc477_e, abc480_d, abc486_b): `check_trip` は spec count が
  affine で単一変数(`add(-1,1,var:N)` ≡ N)に帰着し、trip 側の
  provenance がその変数に bind 済みの event 1 個と一致することを要求
  する。trip が `Input{event:1}` 形で返る場合、event→symbol の
  binding が count 変数と結びついていない(別変数由来 or 未束縛)。
- **spec position is not a repeat**(abc482_b): プログラム側 loop の
  位置に spec 上 repeat がない。spec 抽出とプログラム構造のずれ、
  または別パターンの読み残しが先行している可能性。

## パターン 3: `discriminant_unverified` ×2

abc477_d / abc482_c: choice(2 arms)の discriminant を consume したが
値の検証がない。`if`/`match` による分岐読みで、どの arm が選ばれたかを
trace が値レベルで追えていない。頻度が低く優先度は低い。

## 結論と次アクション

- std mismatch 32 件の **26 件(81%)が単一根本原因**(collect adapter
  chain の入力読み落とし)に帰着。ここを潰せば binding `partial` の
  大半が `matched` に近づき、RA2-6b(spec 相関)の前提が整う。
- ext 群 12 件は proconio opaque I/O で別系統(RA2-6d、#146 W2 再評価
  または §12.4 P2′ 断片縮小の判断対象)。
- 本パターンの修正は独立 issue として切り出し、driver-289 同一
  コーパスで `spec_tail_unconsumed` 件数の before/after を計測する。

## 参照

- `crates/ac-binding/src/interpret.rs` `apply_collect`(collect 判定)
- `crates/ac-binding/src/contract.rs` `type_contains_pub` / `ContractKind::Collect`
- `crates/ac-binding/src/bind.rs` `remaining_parts` / `check_trip`
- 集計元: `.tmp/ra2-eval/results/driver-289/*.json`(git 管理外)

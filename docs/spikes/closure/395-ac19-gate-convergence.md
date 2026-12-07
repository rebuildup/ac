# AC-19 有用上界ゲート収束記録(driver-391b-prov)

#390/#391/#395 の一連の作業で、固定コーパス(E1 標本 40 問)に対する
AC-19 厳密評価が **C/D ゲート 10/20(閾値達成)** に到達した記録。
`289-ra2-6-convergence.md` の driver-327 時点(C/D `useful_corr` 4/20
未達)からの差分を正本化する。

## 最終計測(driver-391b-prov、head `dbe4e77`)

| 指標 | driver-391b-pin | driver-391b-prov |
| --- | --- | --- |
| AC-19 strict | 14/40 | **17/40** |
| inclusive(lenient) | 23/40 | 23/40(非退行) |
| C/D gate strict | 7/20 | **10/20(閾値達成)** |
| C/D gate inclusive | 13/20 | 13/20 |
| binding | matched 35 / partial 5 | 同左 |

strict 新規合格: `abc477_d`, `abc479_d`, `abc484_d`(いずれも d 類)。
inclusive は不変で、既存合格の非退行を確認済み。

## この区間で入れた仕組み(PR #399〜#402)

- **#399** drain-trip の健全化: body が要素を再追加し得るループでは
  有限の対数的 trip を捏造せず unbounded/`may_diverge` へ退化
  (`usize::MAX` 前提の除去)。
- **#400/#401** ADR-0014 + `SExpr::Log2`: BinaryHeap push/pop、
  BTreeMap/BTreeSet 点演算・`entry` API・indexing、
  `binary_search`/`partition_point` を `per_level * log2(len) +
  per_level` で課金。`Log2` は `Var`/`Const` 引数に限定し、複合引数は
  従来の線形課金へ fallback(弱めない)。
- **#402** 第三者クレート契約の pin: `Cargo.lock`(曖昧な複数 version
  名は除外)と `Cargo.toml` の `=x.y.z` 完全一致 req を
  `ac-llbc-extract` が抽出し、`library_contract_state` が sysroot
  または非 `unknown` version で discharge。lib 名は `name`・
  `_`→`-`・`-rs` strip/付与の候補で照合。
- **#402** `RangeInclusive`(`si..=ei`)の反復・`from_iter` collection
  のモデル化: `into_iter_value` で inclusive→exclusive 変換し、
  `charge_consuming_adapter` で課金、追跡済み `AllocInfo::vec_like`
  を生成(重複除去集合に対する健全な過剰近似)。
- **#402** callee 変数の origin 再 anchor: `var_arg_deps` 未記録の
  変数は、多引数呼出で実引数全体を dep 集合とみなし、全引数が単一の
  content origin に一致した場合にそこへ再 anchor する
  (`solve(n, &xs)` 内部変数が入力 read span に到達)。単一引数呼出は
  除外 — 受け手のみの呼出(`io.next(&mut io)` 等)はそれ自体が consume
  event であり、call span が binding entry なので arg origin への
  置換は退化となるため。
- **#402** `BindingReport.entry_call_spans`: spec symbol に bind
  されない consume(choice 判別子 `t`、over-read 等)を含む**全**
  consume event の entry call span を dedup して報告。provenance
  相関は「変数 origin が入力 read 箇所に到達するか」を問うもので、
  判別子 read も正当な入力依存であるため、symbol binding の有無と
  独立に全 consume site を入口集合へ含める。

## 残存ギャップ(次の候補)

- **集約コンテナの content origin**: `VecDeque::new()` 等で生成し
  `push` で内容が入るコンテナは、生成 call span が content origin
  として残り、`for e in v` の要素変数(`abc483_b sym13`)が entry に
  到達しない。push/insert 時に alloc 単位の origin 集合を更新する
  機構が必要(複数 origin の曖昧性処理を含む)。
- **添字・初期化子 span への anchor**: `c[0]`・`let mut x = 0` の
  ような部分式 span に残る変数(`abc485_c sym11`、`abc478_c sym24`)。
  `index_apply`/`callback_apply` 結果への receiver origin 継承が
  未配線の経路が残る。
- **再帰呼出結果**: `sub(...)` のような再帰 direct call の返り値に
  由来する変数が call span に anchor される(`abc484_c` 5 件)。
  `summary_of` 不在時の unknown 結果に対する provenance 伝播の強化が
  必要。
- Heap/BTree drain の償却会計(total pops ≤ total pushes)は
  ADR-0014 で明示的に deferred。`abc481_d` の 0-1 BFS は別途
  unmodeled/opaque が残る。


## 評価方法

- ドライバ: `.tmp/ra2-eval/driver-391b`(worktree `ac.391b` の
  `391` ブランチをパス依存で build)。
- 実行: `bin/run-391b-prov.sh`(corpus-map.txt 全 40 task、
  `AC_DEBUG_OPAQUE=1`、並列 4)。
- 集計: `analysis/summarize-ac19.py driver-391b-prov` →
  `summary-ac19-driver-391b-prov.json` / `ac19-driver-391b-prov.md`。
- 判定規則は `quality-acceptance.md` AC-19: binding matched、
  derivation ∈ {exact, upper_bound, interval}、非 vacuous・非自明、
  cost_component/termination unresolved なし、opaque/unmodeled なし、
  全変数 origin が entry call span に join、assumption 全 discharge。

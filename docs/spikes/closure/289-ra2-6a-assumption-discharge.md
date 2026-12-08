# RA2-6a: sysroot ライブラリ契約の discharge 実装と再測定(Issue #289)

- 日付: 2026-12-01
- 関連: Issue #289(RA2-6)、先行記録
  `docs/spikes/analysis/257-ra2-final-candidate-reevaluation.md`(厳密 AC-19
  0/20 の確定と未達構造の特定)、設計書
  `docs/requirements/static-resource-analysis-design-v0.2.1.md`
  §2.4(仮定の状態遷移と Tier 1)、要件表 AC-19
  (`docs/requirements/quality-acceptance.md`)
- 対象: `release-0-4-0` 系統、branch `289` @ `9872aa7`

本書は RA2-6a — Tier 1 `EnvironmentContract` 仮定への pinned
contract 根拠の供給と `ContractPinned` discharge の実装 — の証拠
記録である。あわせて同一コーパス・同一ドライバ系での再測定結果と
#257 との差分を記録する。RA2-6b(spec 相関)・6c(binding 残件)・
6d(ext 群の判断)は本書の範囲外であり、厳密 AC-19 の残ブロッカーと
して §5 に整理する。

## 1. 実装内容

`library_contract:*` 仮定は ac-resource のライブラリコストモデルが
「pinned std contract に基づく」として発行する Tier 1 仮定である。
これまで全件 `state=unverified` で、eligibility 証拠
(`environment_pinned` / `contract_confirmed`)も discharge 根拠も
供給する経路がなかった。

変更は 2 クレート:

- `ac-llbc-extract`: `Extractor::extract_program` が lowering 直後に
  `pin_sysroot_library_versions` を適用し、sysroot crate
  (`alloc` / `core` / `std`)の `CallTarget::External.library.version`
  を `charon::TOOLCHAIN_VERSION`(`nightly-2026-11-25`)に書き換える。
  LLBC スキーマは crate ごとの版を持たないため、artifact を生成した
  toolchain 文字列が唯一の版 identity である。Charon probe は
  `toolchain-version` の pin 不一致を `CharonVersionMismatch` で
  fail させるため、この版は検証済みである。第三者 crate と
  `library: None` の target は `unknown` のまま残る。
- `ac-resource`: `library_contract_state(path)` を追加し、仮定発行の
  7 箇所すべてで `state` をこれに委譲する。path の第 1 セグメントが
  sysroot crate なら `Discharged { basis: ContractPinned }`、それ以外
  (proconio・num-traits・`llbc.*` 疑似パス等)は `Unverified` を維持
  する。discharge の根拠は「契約版が toolchain pin で固定されている」
  ことであり、契約モデル自体の正しさは `ac-resource` の contract
  test 群(`tests/contract.rs`、実 Charon lowering 済み fixture を
  対象)が担保する既存構造をそのまま使う。残存義務(capacity 増加
  方針は std contract の対象外、等)は従来どおり `residuals` に列挙
  される。

`env:pointer-width` 仮定(report.rs、`bytes_peak` のみに付随)は
`Unverified` のままとした。target arch を機械的に pin する公開済み
judge profile が存在せず(#13 spike は schema と builtin fallback
まで)、64-bit を「環境で確認済み」とは記録できないためである。
時間軸の有用判定は `bytes_peak` を対象としないため、本仮定は
厳密 AC-19 の時間軸評価に影響しない。

## 2. 測定方法

- ドライバ: `.tmp/ra2-eval/driver-289/`。`driver-257` の
  `src/main.rs` をそのまま複製し、Cargo.toml の path 依存を現行
  リポジトリ(`crates/*`)へ向けて `cargo build --release`。
  pipeline(spec 再構成 → SourceSnapshot → `extract_program` →
  `interpret_program`/`bind_trace` → `analyze_program`)は
  driver-257 と同一。
- コーパス: `.tmp/ra2-eval/bin/corpus-map.txt` の 40 問、
  `ws/` スナップショット、`.llbc` キャッシュ温存のまま全問 rc=0。
- 集計: `analysis/summarize-289.py`(summarize-257.py の結果
  ディレクトリ差し替え版)で `summary-289.json` を生成。

## 3. 結果

### 3.1 仮定状態の内訳(driver-289、全 bound 合算)

| predicate kind | state | 件数 |
|---|---|---|
| `library_contract` | `discharged` / `contract_pinned` | 11,664 |
| `library_contract` | `unverified` | 1,521 |
| `pointer_width` | `unverified` | 1,050 |

`unverified` に残る `library_contract` は第三者 crate
(proconio 180、num-traits 18、num-integer 6 等の `library` パラメータ)
と `llbc.*` 疑似パスであり、pin された契約が存在しないため正しく
未検証のままである。報告上の `library` パラメータは sysroot で
`{crate}:nightly-2026-11-25`、第三者で `{crate}:unknown` を示す
(従来は sysroot も一律 `unknown`)。

### 3.2 #257 との差分

- BoundResult multiset: 40/40 問で、仮定 `state` と `library` パラメータの
  版文字列を正規化すれば **完全一致**。コスト結論・導出・unresolved・
  evidence に変化なし(res_ms のみ計測系のばらつき)。
- 有用判定: `useful_incl` 10/20(C/D = 50%)、`useful_ver` 0/20、
  vacuous main-scope 0 — いずれも #257 と同一。機械条件ゲートは
  非退行で維持。
- 個別候補の `assumption_states` は `['discharged', 'unverified']`
  の混在となり、sysroot 契約への依存は解消された一方、第三者 crate
  契約を含む bound は依然として条件付きである。

## 4. 解釈

RA2-6a の実装目標 — 「pinned toolchain/library contract version の
eligibility 証拠を供給し、contract test を根拠とする
`ContractPinned` discharge」— は達成した。sysroot の標準
ライブラリ契約は toolchain pin により版が固定され、discharge
可能な仮定として報告されるようになった。

ただし厳密 AC-19 の `useful_ver` は 0/20 のままである。discharge
は「仮定が検証済みである」ことを示すが、AC-19 が別途要求する
spec 相関(`SymbolicBound.variables` と問題 Spec の照合)と独立
参照上界比較は RA2-6b 以降の作業であり、かつ bound が第三者 crate
契約を含む限り `unverified` 仮定が残存する。したがって 6a は
厳密 AC-19 達成の必要条件の一つを解消した段階であり、単独では
判定を動かさない — これは #289 の想定内の逐次収束である。

## 5. 残ブロッカー(RA2-6b–d への引き継ぎ)

- **spec 相関(6b)**: `variables` (symN)を spec の入力制約へ写像する
  検証経路が未実装。binding が `partial`/`failed` のままでは原理的に
  検証不能であり、6c の binding 改善と連動する。
- **binding 残件(6c)**: std 群 `partial` の mismatch 32 件
  (`spec_tail_unconsumed` 26、`trip_unverified` 4、
  `discriminant_unverified` 2)、ext 群 12/12 `failed`。
- **ext 群(6d)**: proconio 等 opaque I/O の W2(#146)再評価、または
  §12.4 の P2′ 断片縮小提案。
- **`env:pointer-width`**: judge profile に target arch を持たせる
  schema 拡張と ac-resource への環境注入が必要。`bytes_peak` のみの
  仮定であり時間軸評価を阻害しないため優先度は低い。

## 6. 結論(ドラフト)

RA2-6a は受入条件の「同一コーパス再測定と #257 との差分記録」を
満たす:機械条件ゲート(C/D 50%)を維持し、sysroot `library_contract`
仮定 11,664 件が `discharged/contract_pinned` へ遷移したことを
BoundResult 単位で確認した。`useful_ver > 0` は本項の射程外であり、
残件は 6b–d に引き継ぐ。

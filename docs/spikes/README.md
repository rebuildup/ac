# P0 技術スパイク結果 index

P0 スパイク(Issue #6〜#14)の成果物。各 findings は
`docs/spikes/<group>/<issue>-<slug>.md`(<group> は platform / spec / evaluation / analysis / closure)。結論の正本反映は ADR を参照。

| Issue | 成果物 | 結論(要約) | ADR/後続 |
| --- | --- | --- | --- |
| #6 | `platform/06-existing-assets-survey.md` | cargo-compete置換、atcoder-cli保守停止、atcoder-tools参考、pahcer/ahc_toolsは参照実装。ac-test仕様確定 | #26, #37 の入力 |
| #7 | `platform/07-auth-flow.md` | Turnstile CAPTCHAでパスワード自動ログイン不可。REVEL_SESSION CookieのみOS資格情報ストアへ。ブラウザ認証→import | C-01 実装、#21 |
| #8 | `platform/08-submission-flow.md` | POST submit契約・言語ID動的取得・status/json追跡・冪等性なし→照合設計 | #21 |
| #9 | `platform/09-official-data-fetch.md` | standings/submissionsはログイン必須化。公開REST APIなし。robots disallow→オンデマンド限定 | #19, #34 |
| #10 | `platform/10-daemon-architecture-comparison.md` | H-A オンデマンド型デーモン採用(実測) | **ADR-0003 Accepted** |
| #11 | `platform/11-ahc-tool-formats.md` | AHCツール=Cargo crate、batch/interactive 2系、部門制確認。runner=公式バイナリ子プロセスの薄い自前 | **ADR-0004 更新**、#29〜#33 |
| #12 | `platform/12-recording-feasibility.md` | OBS+obs-websocket v5 採用。本機OBS未導入→人間の初期設定前提 | **ADR-0004 更新**、#38 |
| #13 | `spec/13-judge-profile.md` + `spec/13-judge-profile-schema.md` + `spec/judge-profile.schema.json` | judge-profile/v1 スキーマ・CI集約パイプライン確定。language_idは認証検証待ち | **ADR-0004 更新**、#19 |
| #14 | `platform/14-multi-os-boundary.md` | WSLはデーモンをLinux側、録画/clipboardのみWindows helper。Phase1=macOS+Linux | ADR-0006 Proposed |
| #122 | `evaluation/122-e1-corpus-inventory.md` | 静的資源解析 E1: ABC477–486 の B/C/D/E 40問を棚卸し。std 28 / ext 12、C/D の机上見通し 16/20(80%)で暫定基準60%を充足 | #117 系、設計書 v0.2.1 §12.1 |
| #124 | `evaluation/124-e3-numeric-maximization.md` | 静的資源解析 E3: 数値最大化の層1代数+joint-R/層2 LP/層3 B&B を32ケースで比較。誤上界0・1秒以内100%・joint-Rで非単調凸のgap 3.0x→厳密 | #117 系、§12.4 断片別規則の評価材料 |
| #126 | `evaluation/126-e5-io-generation.md` | 静的資源解析 E5: kit 固定版3標準経路をreader基盤にstd-only骨格を生成し単体rustcビルドを確認。R5小フィクスチャで消費順・出力構造が全スタイル一致、編集負例10件を安全に拒否 | #117 系、S0 達成・§9 生成/編集境界の実証 |
| #139 | `evaluation/139-ra1-1-problem-spec.md` | RA1-1: `ac-spec` クレートで Problem Spec DSL・式canonical化・決定的layer1/2抽出を製品化。40問コーパスで ja 97.5%/en 95.0% complete、誤確定0(監査で prose 誤爆を修正)、provenance スパン実装。GenSpec 投影は設計のみ | RA1-1、§4 schema/§12、ADR-0010 |
| #202 | `analysis/202-ra2-5-corpus-evaluation.md` | RA2-5: 固定コーパス40問の実測評価。Spec 40/40・抽出38/40・resource完了26/40(12問300s timeout)だが、mainスコープの有用な自動上界は 0/40(C/D 0/20)で P2 ゲート不合格。失敗は binding の trip 照合未成立・resource 段の非停止/メモリ爆発・proconio opaque に分類。§12.4 に基づく再実証/縮小提案を記録 | #202、P2 受入、§12.2–12.4 |

## 人間アクションが必要な検証(統合時に確認)

- 実ログイン + `REVEL_SESSION` import(#7 checklist)
- 許可対象での実提出1回 + 言語ID実測(#8 §7)
- OBS 導入 + obs-websocket 有効化 + 画面収録権限(#12)
- Windows/WSL 実機での ADR-0006 検証(#14 §7)

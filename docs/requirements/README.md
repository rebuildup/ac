# Requirements — 正本 index

このディレクトリは製品要求の正本である。会話履歴や個人メモに依存せず、
ここの文書だけから要求・設計・受入条件を再構成できることを目的とする。

## Source documents (原文保存)

| File | 役割 |
| --- | --- |
| `atcoder-integrated-environment-plan.md` | 製品構想・要求整理 v0.1(基本文書) |
| `atcoder-architecture-review-decisions.md` | 第三者レビュー後の設計決定(優先文書) |

**優先順位**: 2文書が矛盾する場合は `atcoder-architecture-review-decisions.md`
(以下「決定文書」)を優先する。決定文書が変更していない機能要求・
ユースケース・品質条件は基本文書から維持する。

## Canonical documents (派生正本)

| File | 内容 |
| --- | --- |
| `product-requirements.md` | 製品境界・確定要求・非目標・不変条件・機能台帳 |
| `use-cases.md` | ユースケース UC-01〜14 と操作モデル |
| `architecture.md` | 目標アーキテクチャ・責務・データ所有権・依存方向 |
| `quality-acceptance.md` | 品質・受入条件 AC-01〜12・性能目標候補・検証方針 |

## Rules

- 原文(source documents)は編集しない。変更は派生正本と ADR で行う。
- 派生正本を変更する場合は、根拠となる節(基本文書 §n / 決定文書 §n)を
  各項目に対応付ける。
- 「初期リリースへの採用時期」と「要求の採否」を混同しない。
  未実装の機能要求は削除せず、導入段階で管理する。
- 未確定の技術判断は「仮説」として明示し、P0 技術スパイクの Issue に
  紐付ける。証拠なしに確定仕様として扱わない。

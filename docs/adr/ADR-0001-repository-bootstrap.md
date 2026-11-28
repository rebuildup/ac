# ADR-0001: リポジトリ bootstrap と開発基盤の初期構成

- Status: Accepted
- Date: 2026-11-28

## Context

AtCoder 専用・CLI ファーストの統合競技環境を新規開発するにあたり、
会話履歴に依存せず別エージェントが Git リモートと正本文書だけから
開発を開始・再開できる開発基盤を確立する必要がある。
開発運用は `rebuildup/aude-skills` の `PROMPT.ja.md` と
release-driven-solo profile に従う。

## Decision

### Repository

- 単一リポジトリ。product/CLI 名は未確定のため、リポジトリ名 `ac` と
  crate 名 `ac` は仮称として扱い、公開・ブランド確定は別判断とする。
- `main` を released state、`release-<major>-<minor>-<patch>` を
  integration line とする github-delivery の標準 topology を採用する。

### Toolchain

- 言語: Rust (edition 2024)。`rust-toolchain.toml` を version の正本とし、
  `1.100.0` に pin する。
- `mise.toml` は Rust 以外の project tool (bun, gh) と task entry point
  を管理する。Rust version は rust-toolchain.toml と同一値に揃え、
  競合する二重 pin を作らない。
- 検証入口は `mise run check` (worker gate) と
  `mise run validate:integration`。CI (`.github/workflows/ci.yml`) は
  同じ semantics を `pull_request` / `main`・`release-*` push で実行する。
- worktree lifecycle は `scripts/worktree/{setup,teardown}.sh` を
  frontend 中立の入口とし、`mise run worktree:*` と `.config/wt.toml`
  から Worktrunk / Orca / plain git のいずれからも同じ処理を呼ぶ。

### Agent skills

- `rebuildup/aude-skills` の現行 `main` (`2ac7951c01cdce3a59dade7eb6434e9b13382cb8`、
  release-0-14-1 merge 時点) から必要な Skill を `--copy` で
  project-local (`.agents/skills/`, `.claude/skills/`) に導入し、
  `skills-lock.json` で source / revision を固定する。
- 採用 Skill の能力対応は `AGENTS.md` §8 を正本とする。
- router 的な外部 pack は導入せず、能力ごとの担当を個別 Skill に限定する
  (skill-selection の方針)。

### Code baseline

- `crates/ac` に最小限の実行可能な CLI (clap: `--version` と
  `doctor` サブコマンド) のみを置く。将来機能を表す空 crate や
  プレースホルダーは作らない。
- 品質 profile は `quality/profile.yaml` に compile 済み。

## Consequences

- fresh clone から `mise install` → `mise run check` で検証を再現できる。
- 製品要求 (docs/requirements/) が確定するまで、crate 構成・依存方向・
  命名は最小限に留め、要求正本化の結果に応じて再構成する。
- `ac` の名称・公開先は未確定であり、本 ADR はそれらを確定しない。

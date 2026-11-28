# ac

AtCoder 専用・CLI ファーストの統合競技プログラミング環境。
CLI 名は `ac` に確定。製品名・リポジトリ公開名は未確定。

Algorithm / Heuristic 両方の競技を同格の独立した基盤として扱う。
製品要求の正本は `docs/requirements/` を参照。

> このリポジトリは現在 **開発基盤の構築段階** にある。製品要求の正本は
> `docs/requirements/`、開発運用の正本は `AGENTS.md` と `docs/` を参照。

## Documentation

- `AGENTS.md` — エージェント向け root contract(必読の入口)
- `docs/development.md` — bootstrap / 実行 / 検証
- `docs/architecture.md` — システム構成
- `docs/requirements/` — 製品要求・ユースケース・機能台帳の正本
- `docs/adr/` — 設計判断の記録
- `CONTRIBUTING.md` — 開発フロー

## Quick start

```sh
mise install        # toolchain bootstrap (rust / bun / gh)
mise run check      # fmt + clippy + test
cargo run -p ac -- doctor   # external tool detection
```

## Repository layout

```text
crates/ac/          # CLI binary (minimal bootstrap implementation)
docs/               # canonical product & engineering documents
quality/            # machine-readable quality gate profile
.agents/skills/     # vendored project-local agent skills
skills-lock.json    # skill source / revision lock
```

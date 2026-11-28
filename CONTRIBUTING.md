# Contributing

開発フローの正本は `AGENTS.md` と `.agents/skills/github-delivery/SKILL.md`
にある。ここでは人間向けの要点だけを示す。

## Basics

- Issue / PR の title・body・review discussion は**日本語**。
- commit message は**英語**、形式は `<work-prefix>: <short title>`。
- ticket branch は Issue 番号のみ(`123`)。`main` から直接切らず、
  対象の `release-*` branch から切る。
- PR の base は原則 `release-*`。`main` への PR は release PR のみ。
- merge は merge commit のみ(squash / rebase merge は使わない)。

## Before opening a PR

```sh
mise run check
```

## Release flow

1. release train ごとに `release-<major>-<minor>-<patch>` を `main` から切る。
2. ticket PR を依存順に release branch へ自律 landing する。
3. release candidate を freeze し、release gate を current SHA で実行する。
4. `release-* -> main` の merge は**明示的な承認がある場合のみ**行う。

# AGENTS.md — ac root agent contract

This file is the **always-on** root contract for AI agents working on this
repository. It is a dispatcher: it names the canonical sources and the
skills to read for each kind of work. Details live in the referenced files,
not here.

Read this once per session. Read individual skills only when the task
requires them (progressive disclosure).

## 1. Project identity

- Working title: an AtCoder-dedicated, CLI-first integrated competitive
  programming environment. The **CLI name `ac` is confirmed**
  (2026-11-28); the product name and repository/public name remain
  **undecided** — do not publish or brand anything under an unconfirmed
  name.
- Algorithm and Heuristic competitions are **peer, independent**
  competition foundations — do not model one as a subset of the other.
- Canonical requirements live in `docs/` (see §2). When documents conflict,
  the later-dated decision record wins; record the reconciliation in an ADR.
- Source code, identifiers, comments, developer logs, commit messages:
  **English**. Internal docs, Issues, PRs, review discussion: **日本語**.
- Commit message format: `<work-prefix>: <very short title>`.

## 2. Canonical sources

- Released source state: `main` (protected; release PRs only).
- Active release integration: `release-<major>-<minor>-<patch>` branches.
- Durable work items / acceptance criteria / dependencies: GitHub Issues.
- Review / integration / validation evidence: GitHub Pull Requests.
- Requirements / use cases / feature inventory / architecture / quality &
  acceptance: canonical docs under `docs/requirements/` (index:
  `docs/requirements/README.md`). ADRs under `docs/adr/`.
- The two design-input documents are preserved verbatim under
  `docs/requirements/`; on conflict the review-decisions document wins
  (see `docs/requirements/README.md` for precedence rules).
- Secrets: Infisical is the SoT (see `secrets-management` skill). Never
  commit secret values.

## 3. Bootstrap and validation

- Toolchain bootstrap: `mise install` (see `mise.toml`; Rust itself is
  pinned by `rust-toolchain.toml` — do not add a competing pin).
- Fast worker gate: `mise run check` (fmt + clippy + tests).
- Integration gate: `mise run validate:integration`.
- CI runs the same commands (`.github/workflows/ci.yml`).
- Worktree lifecycle: `mise run worktree:setup` /
  `mise run worktree:teardown` — every worktree frontend (Worktrunk,
  Orca, plain git) calls these; do not bypass them.

## 4. Work start

- Work is tracked as GitHub Issues. Branch names are the Issue number only
  (`123`), created from the target `release-*` branch — never from `main`
  directly.
- First meaningful commit → push → verify remote head → open PR
  immediately. Details: `github-delivery` skill.
- Ticket PRs land autonomously on the release branch once readiness gates
  pass. `release-* -> main` merges require explicit user authorization.
- Merge method: merge commits only.

## 5. Decision boundaries

- Routine technical decisions: decide autonomously per
  `engineering-decisions` (precedence, evidence, escalation rules).
- Non-trivial features / architecture: run `design-refinement` before
  planning; persist significant decisions as ADRs in `docs/adr/`.
- New code: follow `code-naming` and `system-quality` — design
  responsibility, hierarchy, and names up front, and reconcile affected
  existing code in the same change.
- Quality gates: `quality-gate` skill + `quality/profile.yaml`.
- Writing anything durable (docs, ADRs, Issues, PRs): `writing-discipline`
  (+ `natural-japanese` for Japanese prose).

## 6. Delegation and recovery

- Decompose and delegate parallel work per `parallel-orchestration`.
  Durable work identity is the GitHub Issue; worker results pin immutable
  SHAs. The concrete agent runtime is provided by the active harness —
  do not hardcode a provider here. When Herdr is the selected runtime,
  apply `herdr-runtime`.
- Recovery: resume from Issue / PR / branch / checkpoint state, not from
  conversation history — `agent-recovery` skill.
- Debugging: `diagnosing-bugs` skill for reproducible failures.

## 7. House rules

- Text search: `rg` / `rg --files`.
- Do not add new `.py` scripts; use the project language (Rust) or shell.
- Container definitions, when needed: `Containerfile`.
- Do not keep project-critical rules only in global config, home
  directory, or agent-private memory — they belong in this repository.
- Temporary artifacts go under `.tmp/` (git-ignored); external reference
  checkouts under `.reference/` (git-ignored, never a build dependency).
- Env files: only `.env*.example` schemas are committed.

## 8. Adopted skills (capability → owner)

Project-local copies live in `.agents/skills/` (mirrored for Claude Code
in `.claude/skills/`); `skills-lock.json` pins sources and revisions.

| Capability | Skill | Trigger |
| --- | --- | --- |
| delivery | `github-delivery` | Issues / branches / PRs / releases |
| recovery | `agent-recovery` | resuming interrupted work |
| orchestration | `parallel-orchestration` | delegating to multiple agents |
| supervisor runtime | `herdr-runtime` | when Herdr is the runtime |
| execution isolation | `sandbox-runtime` | concurrent implementation workers |
| quality gate | `quality-gate` | verification levels, gates, CI |
| design refinement | `design-refinement` | non-trivial design before build |
| engineering decisions | `engineering-decisions` | all implementation decisions |
| correctness | `correctness-assurance` | critical invariants |
| code naming | `code-naming` | all code implementation/changes |
| system quality | `system-quality` | init / new features / restructuring |
| security advisory | `security-maintenance` | dependency vulnerability intake |
| security audit | `security-audit` | proactive defect hunting (opt-in scope) |
| secrets | `secrets-management` | secret storage / injection |
| estimation | `agent-delivery-estimation` | mid/long-term release planning |
| release planning | `linear-release-control` | Linear release control plane |
| workspace lifecycle | `worktree-workflow` | worktree create/remove, Cargo caches |
| resource efficiency | `resource-efficiency` | disk/CPU/network/time waste reduction decisions |
| onboarding | `onboarding` | docs that let newcomers start cold |
| skill selection | `skill-selection` | **manual invocation only** — `.agents/skills/skill-selection/SKILL.md` |
| policy evaluation | `policy-evaluation` | changing skills / policies |
| interaction style | `interaction-discipline` | user-facing interaction |
| prose (artifact) | `writing-discipline` | all durable prose |
| prose (Japanese) | `natural-japanese` | Japanese reader-facing text |
| debugging | `diagnosing-bugs` | reproducible failures |
| code review | `code-review` | reviewing a diff/PR |
| web platform | `modern-web-guidance` | HTML/CSS/DOM/browser JS work |
| TDD | `tdd` | **manual invocation only** — `.agents/skills/tdd/SKILL.md` |

Manual-invocation skills are never auto-triggered; read the SKILL.md at
the listed path when the situation calls for it.

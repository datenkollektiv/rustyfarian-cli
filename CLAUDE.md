# CLAUDE.md

## Shared AI Guide

This project uses [AGENTS.md](AGENTS.md) as the cross-tool operating guide for all AI coding agents.
Read it first — it contains the project overview, architecture, development workflow, and key conventions.

Everything below is Claude Code-specific configuration that layers on top of AGENTS.md.

@memory/MEMORY.md

## Specialized Agents

The following specialized agents are available and work can be delegated to them.
Prefer delegation when a task touches a domain covered by an agent and involves multistep work, benefits from the agent's built-in checklist, or can run in parallel with other work.
For small, focused edits where context is already loaded, direct work is fine.
All project agents (in `.claude/agents/`) are also available via the Agent tool with `subagent_type` matching the agent name.

- **rust-engineer** (project): Delegate any CLI design or implementation — subcommands, config loading, board selection, the `serve` client, espflash calls, tests.
- **rust-reviewer** (project): Delegate review of new or changed Rust code for error-handling gaps and runtime correctness bugs.
- **code-reviewer** (project): Delegate a language-agnostic pass over code, config and docs for contradicting comments, magic numbers and hardcoded values.
- **justfile-reviewer** (project): Delegate review of the `justfile` and the family recipes that call this binary.
- **devops-engineer** (project): Delegate GitHub Actions work — the family host workflows calling rustyfarian-ci, their `ci-<check>` recipes, Dependabot and `just act` runs.

## Mandatory Agent Workflow — every non-trivial task

This is a hard requirement. For every task that touches CLI code, code, or design:

**Step 0 — Clarify, challenge, and align with the roadmap** (before doing anything else):
- Read `docs/ROADMAP.md` and identify which roadmap item this task maps to.
  State it explicitly: "This maps to roadmap item: <item>."
- If no roadmap item matches: ask the user whether to add it to the roadmap or whether this is intentionally ad-hoc.
  Either way, note the decision.
- If the request is ambiguous in scope, approach, or expected outcome — ask.
  One targeted question beats one wrong implementation.
- If a clearly better alternative exists (simpler approach, safer trade-off, reuse of a proven crate) — name it and ask whether it should be considered before proceeding.
Do not skip this step to appear responsive.
A brief clarification exchange saves far more time than a full rework.

**Step 1 — Analyse** (before writing any code):
Spawn one or more specialist agents using the `Agent` tool (`subagent_type` from "Specialized Agents" above).
At minimum:
- `rust-engineer` for CLI code tasks
- `rust-reviewer` for any change that affects correctness or the bench contracts (flags, `bench.toml`, `results.jsonl`, `serve` API)

**Step 2 — Plan** (before making changes):
Use `EnterPlanMode` to write out the full plan and get approval.
Include which files change, which modules/functions are touched, and the before/after behaviour.

**Step 3 — Implement with agents**:
Delegate implementation subtasks to specialist agents where the domain matches.
Do not do everything in the main context when an agent can handle it better.

**Step 4 — Validate** (before declaring done):
Run `just verify`, show the output to the user, and have the `rust-reviewer` agent confirm no error-handling gaps and no break in the flags, `bench.toml`, `results.jsonl` or `serve` contracts.

**Prefer `just` recipes over ad-hoc commands**
Before running any command inline, check whether a `just` recipe already covers it.
If a sequence of commands will be needed more than once, add a recipe rather than scripting inline.
Keep `just` as the single entry point for all project operations; recipe names follow `rustyfarian-ci/conventions/just.md`.

For small single-file edits with no CLI code impact, direct work is acceptable — but CLI code tasks always require at minimum a `rust-engineer` + `rust-reviewer` pair.

## Working Directives

IMPORTANT: These rules apply to every task in this project without exception.

**Validate before declaring done**
After any code or configuration change, run `just verify` before marking the task complete.
Never declare done based on code changes alone — always verify the outcome.
If validation fails, diagnose the failure — do not retry the same command.
For multi-step tasks, state a brief plan with a verify check per step.

**Ask before starting if unclear**
Before starting any task, state your assumptions explicitly — even when the intent seems clear.
If scope, approach or parameters are unclear, ask before writing any code.
- "Bench" can mean the bench host (Pi), the `rustyfarian-bench` repo, or a bench check; "host" can mean the maintainer machine or the bench host — ask which.

**Temporary files go in `tmp/`**
All intermediate outputs and scratch files go in `tmp/` (project root): fixtures under test, debug dumps, captured serial logs, verification artifacts.
Never use the system `/tmp` or scatter files in the workspace root.
Name temp files to indicate their purpose — `tmp/detect-c3-ports.json`, not `tmp/test.json`.

**Use `just` recipes for all build and test calls**
Never invoke `cargo fmt`, `cargo clippy` or `cargo test` directly.
- `just verify` — format check, clippy and tests (read-only gate)
- `just pre-commit` — format, then verify
- `just build` — build the CLI binary
If a needed recipe doesn't exist, add it first — that's part of the task.

**Surgical changes only**
Follow the surgical-change principles in AGENTS.md.
- Port only the slice of the Python client the task names; do not pull in neighbouring commands or flags.

## Project Lore

Non-obvious technical discoveries — facts that caused surprising failures or took significant time to debug — are recorded in `docs/project-lore.md`.

Before closing any debugging or resolution task, ask:
1. Did I spend more than 15 minutes diagnosing a failure?
2. Did the fix require knowledge not obvious from the error message?
3. Would I want to know this at the *start* of the task next time?

If yes: use `/project-lore` to log the finding in `docs/project-lore.md`.
High-value failure patterns that surface repeatedly also belong in a `## Common Resolution Failures` table (add one if it does not exist yet).

## Project Memory

Project context lives in `memory/` and is imported via `@memory/MEMORY.md` above.
It is **gitignored on purpose** — machine-local, not shared with clones.

- Project facts worth sharing with others belong in `docs/` (ADRs, feature docs, project lore), not in `memory/`.
- Working notes, in-progress state and personal context go in `memory/`, one fact per file with an index line in `memory/MEMORY.md`.

## Documentation Conventions

**Architecture Decision Records** — `docs/adr/NNN-title.md`
Record significant technical decisions (crate choices, distribution, config precedence) as ADRs.
Use `docs/adr/000-template.md` as the starting point and number sequentially.
The open questions in `VISION.md` (distribution, secrets, host-side pinning) are ADR candidates.

**Feature Documents** — `docs/features/feature-name-vN.md`
Track design decisions, constraints, open questions and progress per feature.
Use `docs/features/000-template.md` as the starting point.
A roadmap item moves to `Ready` only once its feature doc exists.

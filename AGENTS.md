# AGENTS.md

> Use this file as the fast-path operating guide for AI coding agents.
> Prefer repository truth over assumptions — check the files referenced below.

## Project Overview

rustyfarian-cli is a host-side Rust CLI (clap, edition and MSRV in `Cargo.toml`) for the rustyfarian family's bench and host tooling.
It replaces the Python bench client (`list`, `detect`, `run`, `submit`) and the glue scripts copied across the family repos; `run` is still a stub (see `docs/ROADMAP.md`).
Beside the bench commands it has `board` (espflash), `host` (toolchain, RAM disk), `fleet` (a hawkBit Management API client) and `wave` (the version gate, ADR-012).
`VISION.md` defines scope; its non-goals (the Pi-side `serve`, kiosk, provisioning, convention checking other than `wave`) are binding.

## Architecture

- `src/cli.rs` holds every command, flag and help text; `src/main.rs` dispatches and maps errors to exit codes.
- `src/lib.rs` is the library half: `bench_config` (port of the Python `config.py` `load()`), `bench_remote`, `paths` (port of `Path.resolve()`) and `wave` (pure: text in, findings out).
- The Python reference client lives in `../rustyfarian-bench/src/rustyfarian_bench/`, with contract tests in `../rustyfarian-bench/tests/test_cli_contract.py`.
- Contracts to keep: consumer-facing flags, the `bench.toml` schema with `bench.local.toml`, the `results.jsonl` format, the `serve` HTTP API with bearer-token auth, and for `wave` the wave file format, the W-IDs and the finding lines.
- `list` output is pinned to the Python client by `tests/fixtures/power/list.expected`; refresh it with `just sync-list-golden`.
- `espflash` stays a subprocess; the tool is a client of `serve`, never the server.
- `fleet` shares one client in `src/fleet.rs` (TLS against one private root, paging, error classes); each command is a sibling file such as `src/devices.rs`, `src/bundles.rs`, `src/actions.rs`.
- Fleet reads use standard hawkBit routes unless ADR-008 names an exception; `tests/fleet_assign.rs`, `tests/fleet_rollouts.rs` and `tests/fleet_cancel.rs` guard the route lists.
- Fleet host tests run against the TLS fake in `tests/support/tls_fake.rs`, never a real server.

## Development Workflow

- `just verify` — format check, clippy with `-D warnings`, tests; the read-only, offline gate.
- `just pre-commit` — `fmt` then `verify`; the only gate that modifies files.
- `just build` — build the binary; `just install` puts it in `~/.cargo/bin`.
- `just ci` — `verify` plus `deny`; the `ci-<job>` recipes mirror the GitHub workflows and `just act` runs them locally.
- Recipe names follow the family contract in `../rustyfarian-ci/conventions/just.md`.

## Key Conventions

- Never flash the wrong board: resolve it by MAC, chip and USB VID:PID before opening a port, and refuse on zero or multiple matches.
- Exit codes are part of the contract: `2` is a usage error; fleet commands add `3` unreachable and `4` credentials rejected (ADR-008).
- Text from a server or a device is escaped before it is printed or cut.
- Prefer proven crates over own code; the project is also a vehicle for learning CLI craft.
- Scratch files go in `tmp/`, never the system `/tmp`.

## Coding Principles

- **State assumptions** before starting. If a task has multiple valid interpretations, present them rather than picking silently.
- **Simplicity first.** Minimum code that solves the problem. No features beyond what was asked. No abstractions for single-use code. No error handling for impossible scenarios.
- **Surgical changes.** Touch only what the task requires. Do not improve adjacent code, comments, or formatting. Every changed line should trace directly to the user's request.
- When your changes create orphans (unused imports, variables, functions), remove them. Do not remove pre-existing dead code unless asked.
- **Recorded knowledge is load-bearing — verify before acting on it.** README notes, comments, and any project lore/knowledge file capture point-in-time facts that quietly drift. Treat a recorded claim — especially one that steers automated behaviour (build, CI, permissions, scripts) — as a hypothesis to confirm against the current code, not as ground truth.

## Important Files

- `VISION.md` — goals, non-goals, open questions.
- `docs/ROADMAP.md` — what comes next, in fuzzy bands.
- `docs/project-lore.md` — point-in-time debugging discoveries; verify each entry against current code before acting on it.
- `docs/adr/`, `docs/features/` and `docs/runbooks/` — decisions, per-feature design docs and executable procedures.

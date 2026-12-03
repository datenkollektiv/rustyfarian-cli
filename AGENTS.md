# AGENTS.md

> Use this file as the fast-path operating guide for AI coding agents.
> Prefer repository truth over assumptions — check the files referenced below.

## Project Overview

rustyfarian-cli is a host-side Rust CLI that replaces the Python bench client (`list`, `detect`, `run`, `submit`) and the glue scripts copied across rustyfarian repos.
`list`, `detect` and `submit` are ported from the Python client; `run` is still a stub (see `docs/ROADMAP.md`).
`VISION.md` defines scope; its non-goals (the Pi-side `serve`, kiosk, provisioning, convention checking) are binding.
The one exception to the last is the wave version gate, `wave check` and `wave canary` (ADR-012).

## Architecture

- The Python reference client lives in `../rustyfarian-bench/src/rustyfarian_bench/` (`cli.py`, `config.py`, `device.py`, `client.py`), with contract tests in `../rustyfarian-bench/tests/test_cli_contract.py`.
- Contracts to keep: consumer-facing flags, the `bench.toml` schema with `bench.local.toml`, the `results.jsonl` format, the `serve` HTTP API with bearer-token auth, and for `wave` the wave file format, the W-IDs and the finding lines.
- `src/lib.rs` holds `bench_config`, the port of `config.py`'s `load()`, and `paths`, a port of `Path.resolve()`; `list` is their first binary consumer.
- `list` output is pinned to the Python client by `tests/fixtures/power/list.expected`; refresh it with `just sync-list-golden`.
- `espflash` stays a subprocess; the tool is a client of `serve`, never the server.
- `wave` is a port of `../rustyfarian-ci/scripts/wave-check.py`; the wave files live in `../rustyfarian-ci/conventions/waves/`.
- `src/wave/` in the lib is pure (text in, findings out); `src/wave_cmd.rs` holds the git and cargo calls.

## Development Workflow

- `just verify` — format check, clippy with `-D warnings`, tests; the read-only gate.
- `just pre-commit` — `fmt` then `verify`.
- `just build` — build the binary.
- Recipe names follow the family contract in `../rustyfarian-ci/conventions/just.md`.

## Key Conventions

- Never flash the wrong board: resolve it by MAC, chip and USB VID:PID before opening a port, and refuse on zero or multiple matches.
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
- `docs/adr/` and `docs/features/` — decisions and per-feature design docs.

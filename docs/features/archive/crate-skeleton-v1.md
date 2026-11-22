---
gate: none
desk-work: available
---

# Feature: Crate skeleton with clap subcommands v1

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| clap derive API for the subcommand surface | Proven crate, least own code; see [ADR-001](../adr/001-cli-crate-choices.md) | clap builder API, argh, hand-rolled parsing |
| `anyhow::Result` in `main` and subcommands | Context chains with no own error types; see ADR-001 | thiserror enum from day one, miette |
| Exit codes: 0 success, 1 runtime failure, 2 usage error | 2 is clap's and argparse's usage code; recipes test only zero vs non-zero | sysexits.h (64, 78, ...) |
| Stubs print `error: ... not implemented yet` to stderr and exit 1 | No just recipe may mistake a stub for a passing bench check | Placeholder message with exit 0 |
| Tests: `Cli::command().debug_assert()` plus `assert_cmd` | Pins help, version, stub exit 1 and usage exit 2 as contracts | Only the clap self-check |
| Binary keeps cargo's default name `rustyfarian-cli` | Zero config, matches the repo name | A shorter `rustyfarian` via `[[bin]]` |

## Constraints
- Subcommands are exactly `list`, `detect`, `run` and `submit`, all stubs.
- No flags beyond `--help` and `--version` until a subcommand is ported, because the Python client is not reachable here to mirror.
- No Python client behaviour is ported in this feature.
- All build and test calls go through `just verify`.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-22 — Feature doc created via /feature dialog
- 2026-11-22 — Implemented: clap stubs, anyhow + ExitCode, assert_cmd tests, deny.toml, ADR-001

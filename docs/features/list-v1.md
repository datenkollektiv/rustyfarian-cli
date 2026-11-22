---
gate: none
desk-work: available
---

# Feature: list v1

Ports `_cmd_list` from `../rustyfarian-bench/src/rustyfarian_bench/cli.py`, the first binary consumer of `bench_config::load`.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Top-level `list`, `--repo` on the parent parser only | Drop-in for all five justfiles: `{{ bench }} --repo . list` | clap `global = true`; a `bench list` group |
| `--repo` defaults to the cwd, resolved like `Path.resolve()` | Error messages show the same absolute paths as Python | `canonicalize` (fails on missing paths); path as given |
| Non-strict resolve: absolute, symlinks followed for the existing prefix | `resolve()` accepts paths that do not exist | Strict resolve with its own error |
| `ConfigError` prints `! <msg>` on stdout, exits 2 | Python's `ui.warn` contract, needed for byte-identity | House style `error:` on stderr, exit 1 |
| Yellow `! ` only when stdout is a TTY | Same rule as `ui._c`; piped output stays plain | Always plain; always coloured |
| Proof consumer: rustyfarian-power | 4 boards, 19 scenarios, has `bench.local.toml`; fixture exists | ws2812; both |
| Golden `tests/fixtures/power/list.expected` captured from Python | Output has no paths, so a checked-in file is portable | Run Python inside `just verify` |
| A `just` recipe refreshes the golden from the Python client | Keeps golden and fixture in step after `sync-bench-fixtures` | Manual capture |
| Error-path expectations built from `CARGO_MANIFEST_DIR` at test time | Absolute paths differ per clone | Golden files with a fixed path |
| Broken pipe (`list \| head`) exits 0 quietly, like `fleet devices` | Python's traceback is an accident, not a contract | Report it as an error |
| `paths::resolve` in the lib, a port of CPython `realpath(strict=False)` | Reusable by `detect`/`run`; std only | `normpath`/`path-absolutize` crates (no symlinks) |

## Constraints
- Line format is `{board.key}/{name:16} {examples joined by ", "}`, padding by code points like Python.
- `list` takes no flags and no positionals (`test_cli_contract.py`).
- Only `list`'s `ConfigError` gets the `! ` treatment; other errors keep `error:` on stderr, exit 1.
- The loader is reused unchanged; `main.rs` starts using the lib crate.
- No `detect`, `run`, `find` or `render_prompt`.
- `just verify` stays offline; the Python client is needed only to refresh the golden.
- Accepted gaps: non-UTF-8 paths print lossily; a deleted cwd gives `error:` instead of a traceback; no `--re` prefix matching.

## Open Questions
- [x] Broken pipe (`list | head`): exits 0 quietly; see Decisions.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Feature doc created via /feature dialog
- 2026-11-29 — Implemented; power listing and three error paths byte-identical to Python

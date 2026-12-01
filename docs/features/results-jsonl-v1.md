---
gate: none
desk-work: available
---

# Feature: results.jsonl writer v1

The one row `run` appends per example to `bench/<board>/results.jsonl`, byte-compatible with rustyfarian-bench v0.9.0.
Contract: `runner.py` (`ExampleResult`, `_record`), `steps.py` (`StepResult`), `commands.py` (`CommandRecord`).
Tests: `test_runner.py:1363` ("field names and shapes are the contract"), `test_lifecycle.py:835-890`, `test_prompts.py:347`.
The only reader is `remote.py` `_rows`, which takes the last row's `verdict` and `detail` and skips junk lines; no consumer repo tracks the file.

## Format
- One line per example: `json.dumps(asdict(r), ensure_ascii=False) + "\n"`.
- Separators are `", "` and `": "`, keys are in field order, non-ASCII is raw UTF-8, and there is no BOM.
- Row: `example`, `scenario`, `board`, `started`, `port`, `chip`, `mac`, `log`, `verdict`, `detail`, `steps`, `mode`, `setup`, `teardown`.
- Step: `say`, `ok`, `detail`, `optional`, `unverified`, `note`, `captured`, `evidence`, `run`, `lacked`.
- CommandRecord (`setup[]`, `teardown[]`, `steps[].run`): `argv`, `exit_code`, `duration`, `timed_out`, `error`, `stdout_tail`, `stderr_tail`, `log`.
- Every key is always present.
  - Unknown values are `null`: `port`, `chip`, `mac`, `log`, `mode`, `exit_code`, `run`.
  - Empty collections are `{}` or `[]`.
- `started` is naive local time to the second, e.g. `2026-11-30T14:03:09`.
- `log` paths are relative to the repo.
- `mode` is `"unattended"`, `"attended"` or `null`.
- `verdict` is one of `pass`, `fail`, `unverified`, `skipped`, `error`, `aborted`; `incomplete` is never written.
- `duration` is `round(x, 3)` as a Python float: `0.0`, `1.25`, never `0` or `1`.
- Tails keep the last 5 lines, each cut to 200 code points; invalid UTF-8 is replaced by U+FFFD.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Hand-written field-by-field writer; strings escaped by `serde_json::to_string(&str)` | Python's separators and key order without crate-wide `preserve_order` (project lore, `bench_remote::job_body`) | `serde_json` `preserve_order`; a custom `Formatter` |
| `captured` held as an ordered `Vec<(String, String)>` | Insertion order of the matches | `HashMap`/`BTreeMap` |
| Duration printed as `{:.3}`, trailing zeros trimmed, at least one decimal | Exact decimal rounding, as Python's `round(x, 3)` then `repr` | `(x * 1000).round() / 1000` (half-way cases differ) |
| Local time via `chrono` (`clock`, no default features) | Naive local `isoformat(timespec="seconds")`; `time`'s local offset is unreliable when multithreaded | `jiff` (licence to check); a UTC suffix |
| One `write_all` of the whole line, append mode, `create_dir_all` first, no fsync | Same as Python; a single write cannot interleave with a second session on POSIX | Buffered writer; fsync |
| A missing final newline in an existing file is not repaired | Python does not | Repairing |
| Writer only, no reader | No Rust consumer reads the file; `submit` gets verdicts from `serve` | Porting `remote._rows` |
| Fixtures from the v0.9.0 tag, generated with the bench's own `tests/fakes.py` in a `tmp/` worktree | Real Python output, reproducible, no hardware | Hand-written golden lines |
| `just sync-results-golden` writes `tests/fixtures/results/*.jsonl` plus a `SOURCE` note; `verify` stays Python-free | The `sync-list-golden` pattern | Running Python in `verify` |

## Fixture scenarios
- **Verdicts:**
  - pass, and fail (timeout).
  - unverified (a confirm under `--yes`), and pass with an optional unverified step.
  - optional failed.
  - skipped plus pass (the session reports incomplete).
  - aborted (Ctrl-C).
  - error from setup, from detection, and from an exception (`RuntimeError: boom`).
  - build failed and flash failed (port `null`).
- **Modes:** `null`, unattended over a scenario with attended steps, and attended.
- **Commands:**
  - setup ok and failing.
  - teardown failing (verdict kept), and `not run: {port} unknown`.
  - `run` steps: ok, exit 1, timed out, and unstartable.
- **Content:**
  - captures with evidence, and `lacked`.
  - non-ASCII (é, an emoji, CJK) in `say`, `detail`, `evidence` and tails, including a 200-character cut inside a multi-byte character.
  - quote, backslash, tab, a control character and DEL.
- **File behaviour:** a two-row file (append), and an existing junk line left in place.

## Constraints
- Contract tests:
  1. Parse each golden line into the Rust types, write it back, and compare bytes.
  2. Rows produced by the Rust runner match the golden once `started` and `duration` are masked.
  3. Key order is checked at all three levels.
- A scenario with no step for the mode writes no file (`test_runner.py:1155`).
- Every example `run_example` reaches writes exactly one row, after teardown, Ctrl-C included.
- Config errors write nothing.
- No `usb_id`/`usb_serial` keys: v0.9.0 has none.
  Adding them is a contract change that needs the Python side first (rustyfarian-bench ADR-002).

## Not ported
- **The reader `remote._rows` and its exit-code cross-check:** both belong to the server side.
- **`job.json`, `result.json` and status files:** other contracts, server side.
- **Non-serialised step properties:** `counts_as_pass` and `failed` stay out of the row.
- **NaN, Infinity, lone surrogates and unbounded ints:** unreachable in these fields.

## Open Questions
- [ ] **Fixture generator location.** Should it live in this repo (it imports the bench worktree's `tests/fakes.py` by path), or in rustyfarian-bench as a test helper?
  Recommendation: this repo, under `tests/fixtures/results/generate.py`, run with `uv run --project tmp/bench-v0.9.0 python -I`.
- [ ] **`chrono` vs `jiff`:** which local-time crate?
  `chrono`'s `clock` feature pulls `iana-time-zone` (MIT OR Apache-2.0); `cargo deny` decides.

## State
- [ ] Design approved
- [ ] Core implementation
- [ ] Tests passing
- [ ] Documentation updated

## Session Log
- 2026-12-01 — Feature doc created from rustyfarian-bench v0.9.0 `runner.py`, `steps.py`, `commands.py` and their tests

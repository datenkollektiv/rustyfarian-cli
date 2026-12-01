---
gate: hardware
desk-work: available
---

# Feature: run v1

The local guided check, as the Python client runs it.
The flow is setup, build, detect, flash, open the port, reset, steps, teardown, then one `results.jsonl` row per example.
Contract: `../rustyfarian-bench` v0.9.0 `cli.py` (`_cmd_run`, `run` parser), `runner.py` (`Session`), `steps.py`, `serial_lines.py`, `probe_lines.py`, `commands.py`, `ui.py`.
The tests are `test_runner.py`, `test_lifecycle.py`, `test_steps.py`, `test_serial_lines.py`, `test_step_reset.py`, `test_prompts.py`, `test_probe_lines.py`, `test_commands.py`, `test_command_teardown.py`, `test_probe_teardown.py` and `test_cli_contract.py`.
Needs `detect-v1.md` (board selection) and `results-jsonl-v1.md` (the row writer).

## Flow
```mermaid
flowchart LR
    cfg[load + find] --> plan[plan, mode filter]
    plan --> setup[setup hooks] --> build[build argv] --> detect[select board]
    detect --> flash[flash argv] --> open[open port, RTS before DTR]
    open --> reset[startup reset] --> steps[steps] --> close[close port]
    close --> teardown[teardown hooks] --> row[append results.jsonl]
```
- Build and flash are the consumer's `[commands]` argv (or the board's own `build`/`flash`), rendered with `{example}` and `{port}`.
  `run` never calls espflash itself except for detection.
- Setup gets `{example}` and `{board}` only.
  Teardown also gets `{port}`, `{chip}` and `{mac}` from this example's result, and a command needing an unknown value is recorded as `not run: {x} unknown`.
- Teardown always runs, after the port is closed, even after an error or a Ctrl-C; it never changes the verdict.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Flags pinned: `TARGET [CHECK] --port --detect-timeout --unique-board --no-build -y/--yes --no-twins` and `--unattended`/`--attended` | `test_cli_contract.py`; consumer recipes call them | Renaming or regrouping |
| `--unattended` and `--attended` are mutually exclusive (exit 2); `--unattended` implies `--yes` | `cli.py:57` | Independent flags |
| Exit codes as Python: 0 pass; 3 unverified or incomplete; 1 fail, error, or aborted inside an example; 2 config or usage; 130 Ctrl-C between examples | `remote.EXIT`, `_cmd_run`; the task asks for identical codes | 130 for every Ctrl-C (see open question) |
| `_overall`: none → fail; error > fail/aborted > skipped (incomplete) > unverified > pass | `runner.py:93` | Worst-step only |
| Serial open: DTR held high until RTS is low, then DTR low; `reset = "dtr"` boards skip the hold | Opening never holds an ESP in reset (`serial_lines.py:237-257`) | Library defaults |
| Pulses: rts = RTS high 0.2 s, low 0.2 s; dtr = DTR high 0.1 s, low 0.2 s; none = no pulse | `_hard_reset`, `_dtr_reset` | `espflash reset` (deliberately not used upstream) |
| After the startup pulse, wait for quiet (1 s silent, at most 5 s), without draining | `BOOT_QUIET`, `BOOT_SETTLE`; an `arm = false` first step sees the banner | Drain on open |
| Lines split on `\n` only, trailing CR/LF stripped, invalid UTF-8 → U+FFFD, no ANSI stripping, partial line dropped on reset or reconnect | `serial_lines.py:209, 284-287` | Line codec crate |
| Reconnect on a vanished path or read error; outages recorded; a 5 s grace after a pulse hides the reset's own re-enumeration | `link_lost_since`, `RESET_GRACE` | Fail on first read error |
| Every line goes to `bench/<board>/logs/<example>-<YYYYmmdd-HHMMSS>.log` and is echoed as `  │ line`; echo is muted while a prompt is open | `runner.py:309`, `ui.device_line` | Log only |
| Hook, run and probe commands: no shell, cwd = repo, stdin null, own process group, SIGTERM then SIGKILL after 2 s on timeout or Ctrl-C | `commands.py`, `probe_lines.py` | Killing only the child |
| Hook logs `.setup<N>`, `.teardown<N>`, `.run<n>`, `.probe<n>` beside the serial log | `test_lifecycle.py:530` | One shared log |
| Own SIGINT handler (counter on the existing `signal-hook` flag), polled by every wait | The first Ctrl-C aborts the example; a second during teardown skips the remaining hooks and still writes the row | `submit.rs`'s second-Ctrl-C-exits handler |
| Seams: `LineSource`, `Clock`, `Prompter`, `CommandRunner`, `Detect`, interrupt flag | No hardware in tests; Python's `FakeLines` and `FakeCommands` port 1:1 | Integration tests with ptys only |
| Output stays on stdout through `ui.rs` (`• `, `! `, `=== board/scenario: example ===`) | Python parity; recipes may capture it | stderr (see open question) |

## Step semantics (summary of `steps.py` and `runner.py`)
- **Kinds:** a step is exactly one of `expect`, `duration` or `confirm`.
  `say` and `confirm` are rendered with the reserved names and the earlier captures; an unknown name becomes `{name}?`, is listed in `lacked` and is warned once.
- **expect:** the patterns match in order, at most one per line, and unrelated lines are skipped.
  Named groups become captures; a failed step keeps no captures.
  `reject` is tested only on lines that do not match the current pattern.
  `timeout` (default 30) starts after any `run` command.
  `settle` watches `reject` after the last match.
- **duration:** passes when `reject` never matches and the link stays up for the window.
  Lines queued before a loss are judged first.
  An attended watch can be ended with Enter.
- **confirm:** asks yes/no.
  Under `--yes` it becomes `unverified` with `not asked (--yes)`; it is never auto-passed.
- **optional:** a failure counts as a pass and triggers no retry, note or continue prompt.
- **arm** (default true, not for `confirm`): Enter first unless `--yes`, then the backlog is drained (not for probe steps).
- **attended / mode:** `needs_person = confirm or attended`.
  Steps outside the mode are not recorded, and their captures are dropped.
  Scenarios with no step for the mode are not built, flashed or recorded.
- **reset:** pulses after Enter.
  If the reader does not take the request within 5 s it is withdrawn, and the step fails `the board did not reset`.
- **probe:** a host command whose stdout replaces the serial lines.
  `serial_reject` guards the serial lines meanwhile.
  On a failed step the detail gets `; probe exited N: …`.
- **run:** a host command run to completion before judging.
  A failure fails the step `run failed: <summary>`, with the record attached.
- **Captures:** `(?P=name)` resolves to the escaped earlier value.
  A missing value fails the step without running it: `nothing captured for (?P=name): …`, or `no value for {mac}: …`.
- **Retry loop:** unless `--yes`, a failed step offers "Retry this step?" (default yes), then a note, then "Continue with the next step?" (default no).
  Under `--yes` the run stops at the first failed step.
- **Verdict:** `fail` if any step failed or fewer steps ran than selected; else `unverified` if a required step is unverified; else `pass`.
  The detail is `N/M steps passed[, K unverified]`.

## Slices
Each slice ends green under `just verify` with fakes only.
1. **expect-only, unattended.**
   - `RunArgs`, `find`, the plan with twins and `--no-twins`, and the mode filter.
   - Build, select, flash, serial open with startup reset, and expect steps with `reject`, `timeout`, `settle` and captures.
   - The verdict, `_overall`, the exit mapping, the row, the log, and Ctrl-C to `aborted`.
2. **duration:** watch windows, link loss, and `reject` during the window.
3. **confirm and people:**
   - The `Prompter`, and `--attended`.
   - The ready, retry, note and continue prompts; "Next check?" and "Start twin?" with `skipped` rows.
   - The duration override prompt and Enter-to-stop.
4. **probe, run and hooks:**
   - Setup and teardown records, process-group kill and tails.
   - `run` and `probe` steps, `serial_reject`, per-step `reset`, and the device cache (`_still_fits`).

## Constraints
- `bench.toml` and the consumer recipes stay unchanged; config errors exit 2 before any command runs.
- The startup reset runs once per open, even across reconnects; a withdrawn reset never fires later.
- The pulse timings and the 5 s, 1 s and 10 s waits are named constants with a comment citing `serial_lines.py`.
- Text kept verbatim where tests or operators read it: details, `rejected line: '…'` (Python `repr`), prompts `? q [Y/n]`, and `⏎ Press Enter, then: …`.
- POSIX only.
- No test opens a real port or runs espflash, cargo or just.

## Not ported
- **The remote side:** `server.py`, `remote.py`, `client.py` (`boards`, remote `flash`), `status.py`, `kiosk*.py`, `flash_image.py` and `probe_port.py` are non-goals.
  The `image` command is never run by `run`.
- **The server-only `Options.twins = False` path:** the local `--no-twins` flag stays.
- **The TTY pinned status line, countdown and progress bar** (`ui.py:96-127`): cosmetic; the text lines stay.
- **Windows fallbacks** for Enter-to-stop.
- **Retry forever at EOF:** at EOF, "Retry this step?" answers no.
  In Python its default yes loops forever when stdin is closed and `--yes` is not given.
  This is the one deliberate behaviour change.
- **Python's thread and queue internals:** they are reimplemented only as far as the tests need (one reader thread with a channel).

## Open Questions
- [ ] **Ctrl-C inside an example exits 1, not 130.**
  The row is `aborted` and the outcome `fail`; 130 only comes from a Ctrl-C at a between-example prompt.
  Port exactly (recommended, pinned by a test), or move all aborts to 130 via an ADR?
- [ ] **Serial crate and locks.**
  - Which crate: `serialport` (MPL-2.0, to verify; see `detect-v1.md`) or `serial2`?
  - Which lock does espflash honour, `flock` (pyserial `exclusive=True`) or `TIOCEXCL`? This needs a hardware check.
  - `rustix` (Apache-2.0 OR MIT, fs and process features) would supply `flock` and `killpg`.
- [ ] **RTS-before-DTR at open.** Can the chosen crate set DTR and RTS before the first open, as pyserial does?
  This cannot be checked in CI and needs a hardware pass on S3 USB-JTAG and a CP210x board.
- [ ] **Stream.** Device echo and `•`/`!` lines are on stdout in Python. Keep that?
- [ ] **`--yes` stops at the first failed step** (continue defaults to no). Is that intended, or should unattended runs carry on?

## State
- [ ] Design approved
- [ ] Slice 1: expect-only unattended
- [ ] Slice 2: duration
- [ ] Slice 3: confirm, attended, prompts
- [ ] Slice 4: probe, run, hooks, reset
- [ ] Documentation updated
- [ ] Hardware pass: one consumer check, unattended then attended, compared with the Python client's row

## Session Log
- 2026-12-01 — Feature doc created from rustyfarian-bench v0.9.0 `runner.py`, `steps.py`, `serial_lines.py` and their tests

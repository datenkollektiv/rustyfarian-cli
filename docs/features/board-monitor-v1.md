---
gate: none
desk-work: available
---

# Feature: board monitor subcommand v1

`rustyfarian-cli board monitor [--port PORT] [--seconds N] [--output FILE]` shows the attached board's serial log, optionally for a fixed time and with a copy in a file.
It replaces the consumers' `espflash monitor` step and their capture scripts; `board flash` still never opens a monitor.
Asked for by a consumer on 2026-11-29.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| A separate subcommand | Flashing and monitoring stay separate steps (family rule J17) | `board flash --monitor` |
| espflash stays a subprocess: `espflash monitor [--port P] --non-interactive` | As every other `board` command; no prompt can block a headless run | Reading the serial port ourselves |
| Port: `--port`, else the `board info` selection | Same rule as `board flash` | A separate port rule |
| Without `--seconds` it runs until Ctrl-C | Ctrl-C reaches espflash through the terminal; no signal handling of our own | A default time limit |
| With `--seconds N` espflash is stopped after N seconds and the exit code is 0 | A timed capture that ran its time has succeeded | Passing on the killed child's status |
| The stop is `Child::kill` (SIGKILL on Unix) | The standard library has nothing gentler; a new dependency was not wanted | A signal crate for SIGTERM |
| With `--output` the log goes to stdout **and** the file | A recipe sees the log while it is captured; `> /dev/null` gives the file only | File only |
| The file is created or truncated before espflash starts | A bad path must not reset the board first | Creating it on the first byte |
| A failed write to the file or to stdout stops espflash and exits 1 | A capture that silently lost data is worse than a failed one | Carrying on |
| No `--no-reset` option | Not asked for; see the boot log question below | Passing espflash options through |

## Constraints
- stdout carries only the log; the CLI prints nothing of its own there. espflash's own messages and the port notes go to stderr.
- With `--output`, espflash's stdout is a pipe and a thread copies raw chunks (not lines) to the file, then to stdout, flushing each.
- `--seconds` is a whole number of at least 1; a value the clock cannot hold is refused before espflash starts.
- The directory of `--output` must exist. A missing espflash leaves the file empty.
- After espflash has ended, the copy gets 2 s to drain the pipe, so a process still holding it cannot hang the command.
- Without a terminal's Ctrl-C (for example `kill` on this tool alone) espflash is not stopped and keeps the port.
- An espflash that fails in the very instant the time is up is reported as exit 0.

Exit codes: `0` the time is up, or espflash ended with 0; `N` espflash's own code when it ends by itself; `1` espflash missing or killed by someone else's signal, the output file cannot be created, a write of the log failed, `--seconds` too large; `2` usage error (clap).

## Hardware results (2026-11-29, ESP32-S3 board on its USB serial port, espflash 4.6.0)
- `board monitor --port P --seconds 30 --output FILE`: exit 0 after 30 s, the file equal to stdout, no espflash process left, and the port answered `board info` afterwards.
- The first seconds of the boot log are lost: the capture held one fragment from 0.38 s and then continued at 3.69 s.
  espflash connects through the boot loader ("Using flash stub") and resets the board before it listens.
- `espflash monitor --non-interactive --no-reset` does not help: in 12 s it printed nothing, because the board stays in the boot loader it was connected through.

Not verified:
- Whether the terminal is left in a usable state after the timed stop when the command runs in an interactive terminal (the runs above had no terminal).
- Whether `--before no-reset-no-sync` together with `--no-reset` attaches to a running board without touching it.
- Ctrl-C without `--seconds` on a real terminal.

## Open Questions
- [ ] The lost first seconds of the boot log: is there an espflash option set that resets the board and listens at once, or does this need a different way to open the port?
- [ ] An attach-only mode that does not reset the board.
- [ ] A gentler stop than SIGKILL, if the terminal check above shows a problem.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Implemented with a fake-espflash test set; a review pass found a panic on a huge `--seconds` and an unbounded wait, both fixed; timed capture run on hardware

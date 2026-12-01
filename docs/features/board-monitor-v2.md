---
gate: hardware
gate-note: Ctrl-R and Ctrl-C in `board monitor --interactive` on a real terminal with a board attached
desk-work: none
---

# Feature: board monitor v2

`rustyfarian-cli board monitor [--port PORT] [--seconds N] [--output FILE] [--interactive]` shows the attached board's serial log.
It replaces the consumers' `espflash monitor` step and their capture scripts.
Standalone since 2026-12-01: v1 (timed capture, 2026-11-29) is folded in and archived in `archive/`.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| A separate subcommand; no `board flash --monitor` | Flash and monitor stay separate steps (family rule J17) | A combined flag |
| espflash stays a subprocess: `espflash monitor [--port P] --non-interactive` | No prompt can block a headless run | Reading the port ourselves |
| `--interactive` drops `--non-interactive`, keeping espflash's Ctrl-R and Ctrl-C | The human workflow (power, v2) | A new subcommand |
| `--interactive` is explicit; the default is unchanged | A headless capture must never turn into a prompt | Interactive on a terminal |
| `--interactive` excludes `--seconds` and `--output` (clap, exit 2) | The timer and the pipe need a non-interactive espflash | Ignoring them |
| Port: `--port`, else the `board info` selection | Same rule as every `board` command | A separate rule |
| Without `--seconds` it runs until Ctrl-C, which reaches espflash through the terminal | No signal handling of our own | A default limit |
| With `--seconds N` espflash is stopped with `Child::kill` (SIGKILL) and the exit code is 0 | A timed capture that ran its time succeeded | Passing on the killed status |
| With `--output` the log goes to stdout and the file | A recipe sees the log while it is captured | File only |
| The file is created or truncated before espflash starts | A bad path must not reset the board first | Creating it on the first byte |
| A failed write to the file or stdout stops espflash and exits 1 | A capture that silently lost data is worse than a failed one | Carrying on |
| No `--no-reset` option | See the boot log question | Passing espflash options through |

## Constraints
- stdout carries only the log; espflash's messages and the port notes go to stderr.
- Without `--interactive` the espflash arguments are byte-identical to v1.
- With `--output`, a thread copies raw chunks to the file, then to stdout, flushing each.
- `--seconds` is a whole number of at least 1; a value the clock cannot hold is refused before espflash starts.
- The directory of `--output` must exist; a missing espflash leaves the file empty.
- After espflash ends, the copy gets 2 s to drain the pipe.
- `kill` on this tool alone does not stop espflash, which keeps the port.
- An espflash that fails in the instant the time is up is reported as exit 0.
- No warning when `--interactive` has no terminal; espflash decides.
- Chaining `board flash` and `board monitor` resets the board twice, so the first boot lines can be lost.

Exit codes: `0` the time is up, or espflash ended with 0; `N` espflash's own code; `1` espflash missing or killed by another signal, the output file cannot be created, a write failed, `--seconds` too large; `2` usage error.

## Hardware results (2026-11-29, ESP32-S3 on its USB serial port, espflash 4.6.0)
- `--seconds 30 --output FILE`: exit 0 after 30 s, the file equal to stdout, no espflash left, the port free afterwards.
- The first seconds of the boot log are lost: espflash connects through the boot loader and resets the board before it listens.
- `--non-interactive --no-reset` printed nothing in 12 s: the board stays in the boot loader it was connected through.
- Not verified: the terminal state after a timed stop, `--before no-reset-no-sync` with `--no-reset`, Ctrl-C on a real terminal, the `--interactive` keys.

## Open Questions
- [ ] The lost first seconds of the boot log: an espflash option set that resets and listens at once, or our own port opening (as `run-v1.md` will do)?
- [ ] An attach-only mode that does not reset the board.
- [ ] A gentler stop than SIGKILL, if the terminal check shows a problem.
- [ ] The exit code espflash returns after Ctrl-C in its terminal session (expected 0, unverified).

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated
- [ ] Hardware pass: `--interactive` keys on a real terminal

## Session Log
- 2026-11-29 — v1 implemented with fake-espflash tests; review fixes for a huge `--seconds` and an unbounded wait; timed capture run on hardware
- 2026-11-29 — v2 `--interactive` designed and implemented; keys not yet tried on hardware
- 2026-12-01 — v1 folded in and archived

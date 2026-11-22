---
gate: none
desk-work: available
---

# Feature: board info subcommand v1

Replaces the `just board-info` recipes (and their `detect-port.sh` / `espflash.sh` helpers) in the consumer repos with `rustyfarian-cli board info`.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| New `board` group, `board info` | Like `host target`; leaves room for `board monitor` later | Top-level `board-info` |
| Minimal slice: port pick plus `espflash board-info` | Smallest thing every consumer needs | Chip probing, port cache, `--require-port`, MAC/chip parsing |
| espflash stays a subprocess with inherited stdio | Per AGENTS.md; output stays espflash's own | Linking espflash |
| Child exit code is propagated as the CLI exit code | A failing child is data, not a CLI error | Always exit 1 |

## Constraints
Port selection, in order:
1. `ESPFLASH_PORT` set and non-empty: used verbatim, no scan.
2. Otherwise scan USB serial ports: macOS `cu.usbmodem*`, `cu.usbserial*`, `cu.SLAB_USBtoUART*`, `cu.wchusbserial*` (`tty.*` equivalents only when no `cu.*` exists); Linux `ttyUSB*`, `ttyACM*`; other OS no scan. Exactly one: use it.
3. Zero or several: pass no `--port`, espflash chooses; a note on stderr: zero says none were detected, several lists them; both hint `ESPFLASH_PORT`.
4. When a port was picked, print `Port: <port>` on stdout first, then run `espflash board-info [--port <port>]`.

- Device directory defaults to `/dev`; `RUSTYFARIAN_DEV_DIR` overrides it (test seam, replaces `DETECT_PORT_DEV_DIR`).
- Dangling symlinks are not candidates; a missing device directory means zero ports.
- Non-UTF-8 device names are skipped in the scan.

Exit codes: `0` espflash succeeded; `N` espflash's own code (a code outside 0..=255, possible only on Windows, becomes `1`); `1` espflash missing, spawn failure or killed by a signal; `2` usage error (clap).

## Differences from the scripts
- `Port:` is printed by the CLI, and only when a port was picked.
- `ESPFLASH_SKIP_UPDATE_CHECK=true` is set for espflash (as the bench `device.py` does).
- Unknown OS with no override gets the zero-port note (scripts were silent).
- A signal-killed espflash gives exit 1 with a message, not `128+N`.
- No `--require-port`; the test seam `DETECT_PORT_DEV_DIR` is now `RUSTYFARIAN_DEV_DIR`.

## Open Questions
- [x] Distribution gate: lifted for the test phase by ADR-003 (`just install` from a local checkout); the release channel is decided after internal testing.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [ ] Documentation updated (consumer recipes unchanged)

## Session Log
- 2026-11-28 — Implemented minimal slice from rgb-clock `detect-port.sh` and network `board-info` recipe

---
gate: none
desk-work: available
---

# Feature: board device-id subcommand v1

Replaces the `just device-id` recipe (and `device-id.sh`) in the rgb-clock consumer with `rustyfarian-cli board device-id [MAC] [--prefix <PREFIX>]`.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `board device-id [MAC]`, MAC optional | Same two modes as the script | Separate subcommand for the offline computation |
| With a MAC: no espflash, no board touched | Computing needs no hardware | Always probing the board |
| Without: same port selection as `board info`, then `espflash board-info` with stdout captured | Reuse; stdout carries only the id so it composes in `$(...)` | Printing `Port:` as `board info` does |
| stderr and stdin of espflash stay inherited; no `--non-interactive` | Matches the script; progress and prompts stay visible | Capturing everything |
| `--prefix` is optional and never hardcoded | `rgb-clock-` is project-specific | Hardcoding the rgb-clock prefix |
| Empty `--prefix` is a usage error (exit 2) | Simplest: clap's non-empty string parser, no special case | Treating it as no prefix |
| Id = byte 4 as-is + (byte 5 + 1) mod 256, lowercase hex | SoftAP MAC is the base MAC + 1 in the last byte | Carrying into byte 4 |

## Constraints
- MAC: six colon-separated two-hex-digit bytes, case-insensitive, printed lowercase.
- The base MAC is the value of the first line starting `MAC address:` in espflash's stdout.
- Reading from the board resets it; the help text says so.
- Port selection and the `RUSTYFARIAN_DEV_DIR` seam are those of `board info`.

Exit codes: `0` id printed; `N` espflash's own non-zero code (no id printed); `1` invalid MAC (`not a MAC address: <value>`), no MAC line in the output (`no MAC address in the espflash board-info output`), espflash missing, spawn failure or killed by a signal; `2` usage error (clap, incl. empty `--prefix`).

## Differences from the script
- The `rgb-clock-` prefix is `--prefix rgb-clock`; without it only the four-digit id is printed.
- Errors are prefixed `error:` rather than `device-id:`.
- Port selection and the zero/several-port notes come from the CLI, not `espflash.sh`.
- A MAC line with an invalid value reports `not a MAC address: <value>`; a missing line gets its own message.

## Open Questions
- [x] Distribution gate: lifted for the test phase by ADR-003 (`just install` from a local checkout); the release channel is decided after internal testing.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [ ] Documentation updated (consumer recipe unchanged)

## Session Log
- 2026-11-28 — Implemented from rgb-clock `device-id.sh`, sharing port selection with `board info`

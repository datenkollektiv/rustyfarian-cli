---
gate: hardware
gate-note: Ctrl-R and Ctrl-C in `board monitor --interactive` on a real terminal with a board attached
desk-work: none
---

# Feature: board monitor v2

Adds `--interactive` for the human workflow; `board-monitor-v1.md` still holds for everything not named here.
Asked for by rustyfarian-power on 2026-11-29.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `--interactive` runs `espflash monitor` without `--non-interactive` | Keeps espflash's keys (Ctrl-R reset, Ctrl-C quit) | A new subcommand |
| An explicit flag, default unchanged | A headless capture must never turn into a prompt | Interactive when stdin is a terminal |
| Not combinable with `--seconds` or `--output` (clap, exit 2) | The timer and the pipe need a non-interactive espflash | Ignoring the other flags |
| Same port selection and exit-code passthrough as v1 | One rule for every `board` command | A separate rule |
| No `board flash --monitor` | Flash and monitor stay separate steps (J17); chain the two commands | A combined flag |

## Constraints
- Without `--interactive` the espflash arguments are byte-identical to v1.
- No warning when there is no terminal; espflash decides what to do.
- Chaining `board flash` and `board monitor` resets the board twice, so the first boot lines can be lost (see v1).

## Open Questions
- [ ] The exit code espflash returns after Ctrl-C in its terminal session (expected 0, unverified).

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Designed by a read-only workflow from power's request
- 2026-11-29 — Implemented with fake-espflash tests; keys not yet tried on hardware

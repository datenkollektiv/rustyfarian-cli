---
gate: external
gate-note: the fleet backend's lab recipes run green against these commands before it deletes its own CLI
desk-work: available
---

# Feature: fleet operator commands v1

Ports the fleet backend's operator CLI into `fleet` subcommands, on the transport of `fleet-transport-v1.md`; ADR-008 records the scope.
Asked for by the fleet backend on 2026-11-29.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `fleet devices --json`: the server's view unchanged, made terminal-safe | The backend's run record reads it | Re-rendered JSON |
| `fleet bundles [--json] [--deleted]`, `push`, `delete` (user decision on the name) | The operator CLI's grammar; each help names `fleet bundle` | `fleet releases` |
| `fleet targets create`, `fleet targets rotate`; rotate is `PUT` with a client-made token | Matches the backend's route | `POST` as the request table said |
| `fleet assign` runs the operator CLI's seven steps, all reads before the first write | A wrong assignment flashes a board | `--confirm` alone |
| Unknown health strict in `--json` and new commands, not echoed (user decision) | Closed set; the value could carry control bytes | Strict in the table and `--watch` too |
| 409/412 exit 1 like every refusal (user decision) | The server's text says why | A new code 5 |
| Own types (`Value` plus a closed `Health`), limits as constants | The backend's types crate is private | A git dependency |
| Rotated token: 16 bytes from `getrandom`, 32 hex | A proven crate over own code | Reading `/dev/urandom` |
| Neutral texts: `error:` prefix, `rustyfarian-cli/<ver>` agent, `rf-boundary-` | Public repo | The operator CLI's names |

## Constraints
- `--confirm` is compared byte for byte; a mismatch refuses before any write.
- The token prints once, only when stdout is a terminal, checked before any prompt or connection.
- `bundles push` reads the `.sha256`, `.version` and `.chip` files `fleet bundle` writes, and refuses a `.sig` next to the image.
- Push caps: 8 MiB image, 128-byte sidecars, 64-byte name.
- The server's 400 text reaches stderr as `error: HTTP 400: <text>`, escaped and capped.
- Old commands keep standard hawkBit routes; a route allow-list test per command guards it.
- `assign` reads the backend's bundle listing once; otherwise it uses standard routes (ADR-008).

## Open Questions
- [ ] The backend's lab recipes switch flags (`--mgmt-url https://…`) and the bundle-refusal match (`error:` prefix).

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Designed by a read-only workflow; user decisions on naming, health, exit codes
- 2026-11-29 — Implemented with the operator CLI's tests ported; reply sent to the fleet backend

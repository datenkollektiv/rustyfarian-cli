---
gate: external
gate-note: the fleet backend's lab run prints one action's entries with this command
desk-work: available
---

# Feature: fleet actions v1

`fleet actions <device> [--action <id>] [--json]`: a device's actions, or one action's status history, read-only.
Asked for by the fleet backend on 2026-12-05; a sibling of `fleet devices` and `fleet bundles` under ADR-008.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Two standard routes: `targets/{id}/actions` and `…/actions/{aid}/status` | ADR-008: standard routes; works on a plain hawkBit | The backend's own routes |
| New `src/actions.rs` | Sibling of `devices.rs` and `bundles.rs` | Growing `devices.rs` |
| Paging through a generalised `paged_dated` (`paged_with`) | One copy of the four paging guards | A second paging loop |
| 20 pages of 100 rows, then an error, never a cut | A cut list reads as complete | The shared cap of 100 pages |
| Ids checked by clap, so a bad id exits 2 before any connection | Usage errors are 2 | Checking in the handler (exit 1) |
| Unknown device or action exits 1 with a message naming it | ADR-008: every refusal is 1 | A new exit code |
| Tolerant parsing: only `content` is required | Serves the backend and a plain hawkBit | Strict typed rows |
| Closing code by the `devices --details` rule, extracted | One rule for the closing code | A second copy |
| Status `CODE` blank when absent; other absent cells `-` | The request asks for blank | `-` everywhere |
| Each message cut at 200 characters, then joined by `; ` | The request cuts a message, not the row | Cutting the joined text |
| No row de-duplication across pages | It would hide a repeating server and bend `--json` | De-dupe by id |
| HTTP 204 on the action list is an empty list | `devices --details` reads it so | An error |
| Action table sorted by id in the client, highest first (user decision) | Newest first whatever the server does | Trusting the server; `sort=id:DESC` |
| `--json` over pages: one document, `content` joined, `size` recounted (user decision) | One shape for the record's reader | A list of pages; refusing page 2 |
| A 404 on the status route names device and action in one message (user decision) | Stays at two routes | A probe request |

## Constraints
- Read-only: `GET` only, and exactly the two routes; a route test guards it.
- TLS, credentials, URL and exit codes are those of `fleet devices`.
- Server text is escaped before it is cut; `--json` is never cut.
- `--json` output is terminal-safe and re-serialised, as `devices --json`; nothing prints before the last page is read.
- A bad device id exits 2 here and 1 in `next-version`; the older command stays as it is.
- Status entries print in server order; no order is promised.
- `--json` keeps the server's row order in both forms; only the action table is sorted.
- `--json` keys print sorted, as in `devices --json`.
- A 204 is an empty list on the first page only; later it is an error.
- A cut never splits an escape, so a cut message can be 199 characters.
- `createdAt` and `lastModifiedAt` show `-` when the server does not send them.

## Open Questions
- [ ] The fleet backend confirms its timestamp keys on the action view and its default order of status entries.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-12-05 — Designed by a read-only workflow with an adversarial review; user decisions on order, `--json` paging and the 404 text
- 2026-12-05 — Implemented and reviewed by a workflow; `just verify` green; the lab run is open

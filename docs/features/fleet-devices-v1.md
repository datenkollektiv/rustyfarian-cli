---
gate: none
desk-work: available
---

# Feature: fleet devices subcommand v1

`rustyfarian-cli fleet devices [--watch SECS] [--details] [--mgmt-url URL]` lists the fleet's devices as a table, once or refreshed every SECS seconds.
It replaces the fleet backend repo's `just lab-devices` and `just lab-devices-watch` for the runbook step "the board reboots into the clock and polls the fleet", and is the next step after `fleet bundle`.
It reads only standard hawkBit Management routes; what those cannot supply is a feature request to the fleet backend repo; the gaps are listed under "Differences from `lab-devices-watch`".
`--details` prints the layout of the fleet backend's device listing, as requested by the fleet backend repo on 2026-11-29 (accepted with changes, see the decisions below).
Paths below that start with `crates/fleetd-ddi/src/` are in the fleet backend repo, a read-only reference.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Standard hawkBit routes only: `GET /rest/v1/targets` (paged), and per device `/targets/{id}/attributes`, `/installedDS`, `/actions?offset=0&limit=1`; never `/rest/v1/fleet/...` | One client for a real hawkBit and the lab backend (as `fleet next-version`) | The lab's `/rest/v1/fleet/devices`, which the fleet backend's device listing reads |
| Lean table by default: `ID  UPDATE  LAST POLL  AGO`, from the targets list alone | One request per 100 devices; `--details` costs three requests per device | Always fetching the details |
| `--details` prints the layout of the fleet backend's device listing: a summary line, then `ID CHIP INSTALLED REPORTED MISMATCH HEALTH REASON LAST POLL LAST FEEDBACK LAST ACTION`; `UPDATE` and `AGO` are not shown with it | Requested by the fleet backend repo on 2026-11-29, so one table serves the lab runbook and the CLI | Keeping `--details` as an add-on to the lean columns |
| Summary line `server now: <UTC>   poll interval: N s   devices: N`; `server now` is the `Date` header of the first targets-list answer, else `local now` with this machine's clock; an unparseable `Date` (anything but IMF-fixdate) also falls back | Matches the reference; no clock-skew surprise | A time crate for the obsolete date formats |
| `poll interval` is `pollStatus.nextExpectedRequestAt - lastRequestAt` of the first target with both and a positive difference, whole seconds; the part is omitted when none has | The standard `pollStatus` carries it; no new field | A `fleetPollIntervalMs` field |
| Four optional target-view fields: `fleetHealth`, `fleetHealthReason`, `fleetLastFeedbackAt` (epoch ms), `fleetLastKnownInstalledVersion`; their names are constants at the top of `src/devices.rs` | A real hawkBit sends none and shows `-`; a rename is a one-line change | `fleetDistributionSet` on the action |
| Any `fleetHealth` value is shown, escaped and capped; an unknown one is not an error | A watch ends on its first failure; a server with a new state must not stop older CLIs | Exiting non-zero outside a closed set |
| INSTALLED is the `installedDS` version, else the last known version followed by ` (last known)`, else `unknown`; MISMATCH is `yes` when REPORTED is set and differs from the installed (else last known) version, otherwise `no` | The reference's rule, computed by the CLI | |
| `Client::get_dated` and `Client::paged_dated` return the `Date` header; `get` and `paged` wrap them with unchanged signatures | `fleet next-version` and `fleet bundle` stay byte for byte | Changing `get` |
| `--watch SECS`: `u16`, clap range 10 to 9999, value required | The recipe's own limit; no hidden default, so a typo is a usage error (exit 2) | A default interval; `--watch` as a bare flag |
| The first failure ends the watch, no retry | A 401 must not burn the server's failure budget (fleetd-ddi answers 429 over it, `crates/fleetd-ddi/src/http/mgmt.rs:232-253`) | Retrying with back-off |
| Credentials resolved once, before the first fetch (`Access::connect`); `Client::reconnect` before each refresh | A pooled connection can die during the sleep; the prompt must not come back every frame | Rebuilding `Access` per refresh |
| Frames: on a terminal clear screen (`ESC[H ESC[2J`), then `HH:MM:SSZ, every Ns, Ctrl-C stops`, a blank line, the table; not on a terminal no escape codes and a blank line between frames, flushed per frame | The output stays usable in a pipe or a log | Always clearing |
| No signal handler, no cursor hiding; Ctrl-C is the default SIGINT | Nothing is written to disk; no new crate | `ctrlc` crate |
| Every write goes through a locked stdout (`writeln!` or `write_all`) with its error checked, never `println!`; a closed pipe (`BrokenPipe`) is exit 0 and silent, any other write error is exit 1 | `... | head` must not panic | `println!` |
| Server text goes through `cell(s, max)`: control, bidi and zero-width characters (and U+2028, U+2029) become `\u{..}`, cut by character count with `…`, no quotes | Ids and attribute values are not validated server-side; they must not drive the terminal | Printing `{:?}` (adds quotes, widens columns) |
| Times: UTC `YYYY-MM-DDTHH:MM:SSZ` by a ported `civil_from_days` (no `chrono`); `AGO` as `Ns/Nm/Nh/Nd` by the local clock; absent, null or `<= 0` is `-`; a future time is `0s` | The standard target view has no server time | A time crate; a clock-skew correction |
| Per-device lookup under `--details`: 404 gives dashes for that device and the refresh goes on; any other failure ends the run with its code; 401 or 403 anywhere is exit 4; an id from the server that is empty, `.` or `..` is never looked up and shows dashes | A device can be deleted between the list and the lookups | Failing the whole run on a 404 |
| Paging loop extracted as `Client::paged` in `src/fleet.rs`, used by `softwaremodules` and `targets`; the four guards and the module error texts are unchanged | One tested loop; `next-version` and `bundle` stay byte for byte | A second copy of the loop |
| Targets de-duplicated by `controllerId`, server order kept | A paging race can repeat an entry | Sorting |
| The per-device fetchers never print and do not reuse `installed_version` / `reported_version` | Those `eprintln!` a note per call; a watch would repeat it every refresh | Reusing them |
| No `--json`, no other commands of the fleet backend's operator CLI (reversed by ADR-008: see `fleet-operator-commands-v1.md`) | Surgical slice | Porting all of the fleet backend's operator CLI |

## Constraints
- Contracts touched: none of the bench contracts (flags of the Python client, `bench.toml`, `results.jsonl`, `serve` API). New surface: `fleet devices` and its flags.
- URL and credentials as `fleet next-version` (ADR-004): `--mgmt-url`, else `FLEET_MGMT_URL`, else `https://127.0.0.1:8081`; https only with one root from `FLEET_ROOT_CERT` (ADR-007); `FLEET_MGMT_USER` and `FLEET_MGMT_PASSWORD` (both or neither), else a no-echo prompt on the terminal.
- Exit codes as `fleet next-version`: `0` table printed (or stdout closed); `3` backend not reachable (with the port-forward hint); `4` credentials rejected (401, 403, also on a lookup) or no terminal to ask on; `1` any other failure; `2` usage error (also `--watch` outside 10 to 9999 or without a value).
- stdout carries only the table (and, under `--watch`, the frame headers); errors and hints go to stderr. In a watch the error is printed below the last frame.
- Shapes relied on, each read in fleetd-ddi (not run):
  - Paging envelope `{"size","total","content"}`: `http/views.rs:11-13`; `offset` and `limit` (default 50, clamped to 1..=500): `http/mgmt.rs:278-292`.
  - Target view: `controllerId` (`http/views.rs:17`), `updateStatus` (`:24`), `lastControllerRequestAt` in epoch ms, null until the first poll (`:25`), `installedAt` (`:26`), `pollStatus` (`:29`). `installedAt` and `pollStatus` are not used.
  - Targets list: `GET /rest/v1/targets`, ascending by controller id (`http/mgmt.rs:63`, `:495-520`, `cut(all, &p, false)` at `:520`).
  - `installedDS`: 204 when nothing is installed, the distribution set with `version` otherwise, 404 for an unknown target (`http/mgmt.rs:587-612`, route `:70`; `version` at `http/views.rs:79`).
  - `attributes`: a plain JSON object of strings, `{}` for a device without any; 404 for an unknown target (`http/mgmt.rs:639-645`, route `:71`; `Target.attributes` is a `BTreeMap<String, String>`, `engine/model.rs:53`). Keys read: `chip` and `version` (`engine/devices.rs:147` for `version`).
  - `actions`: newest first by default (`http/mgmt.rs:706-725`, `cut(all, &p, true)` at `:723`; `engine/mod.rs:1289-1297`); the action view has `id`, `status`, `lastStatusCode` (`http/views.rs:89-96`).
- Column caps with `--details` (a longer cell ends in `…`): ID 40, CHIP 16, INSTALLED 32, REPORTED 20, MISMATCH 8, HEALTH 21, REASON 72, LAST POLL 20, LAST FEEDBACK 20, LAST ACTION 28.
- Two spaces between columns, no trailing blanks.
- The lean table caps ID at 48 and UPDATE at 16; the `--details` ID cap of 40 is that of the fleet backend's operator CLI.
- LAST ACTION is `<id> <status>`, then a code; no action is `-`.
  The code is `fleetClosingCode` when that key is present on the action: an integer is shown, `null` or any other type shows none, because the server has spoken and a possibly stale `lastStatusCode` would mislead.
  When the key is absent the code is `lastStatusCode` when it is an integer (a real hawkBit, or a non-error action).
  `fleetClosingCode` is asked for by the fleet backend repo on 2026-11-29; its name is the fifth `F_*` constant at the top of `src/devices.rs`.
- A device deleted between the list and a lookup (404), or an id that cannot be addressed, keeps its row: CHIP, REPORTED and LAST ACTION show `-`, INSTALLED falls back as above, MISMATCH is `no`.
- Request plan per refresh is unchanged: the paged targets list, plus attributes, installedDS and `actions?offset=0&limit=1` per device.
- Under `--watch` the frame header and the clear-screen rule are unchanged.
- Numbers are read with `as_i64` and `as_str`, never unwrapped; time arithmetic is saturating on `i64`, with no unchecked casts.
- Column alignment is right for ASCII only (no width crate).
- Exact spelling of the table and the frame header is pinned by unit tests in `src/devices.rs` and integration tests in `tests/fleet.rs`.

## Differences from `lab-devices-watch`
- Data: standard hawkBit routes, not `/rest/v1/fleet/devices`. Health, its reason, the last feedback and the last known version come from four optional fields on the standard target view; a server without them shows `-` (a real hawkBit) and the plain table is unaffected. Health is computed only for the lab view (`crates/fleetd-ddi/src/engine/devices.rs:68-137`, used by `device_row` at `:139`).
- `AGO` is new and exists only in the lean table, from this machine's clock; with `--details` the summary line shows the server's time from the `Date` header instead.
- Escaping: the CLI's `cell` escapes a superset of what the fleet backend's operator CLI escapes and writes `\u{1b}` where the fleet backend's operator CLI writes `\u{001B}`; the two agree on the golden sample and differ only on hostile text.
- `server now` is the `Date` of the first targets page, so under `--details` it can be older than the per-device rows by the time their lookups take; the fleet backend's operator CLI takes one `now` the same way.
- The poll interval is the first device's that has a `pollStatus` (a mixed fleet shows one value), truncated to whole seconds.
- The poll interval comes from `pollStatus`, so with a configured sleep below the server's 30 s floor it shows the configured value, not the effective one.
- An unknown `fleetHealth` value exits 0 here; the fleet backend's operator CLI exits non-zero and stays the gate's run record.
- `INSTALLED` is the distribution set's `version` (`installedDS`); the lab view takes the first module's version (`ds_ref`, `engine/devices.rs:54-66`). They are equal for bundles assigned by the fleet backend's operator CLI (not verified against a live fleet).
- `LAST ACTION` shows the closing code of an error action through `fleetClosingCode` (asked for by the fleet backend repo on 2026-11-29), as the fleet backend's operator CLI does; against a server that does not send it, `lastStatusCode` is shown and the two can differ on an error action.
- Credentials are resolved once by the CLI itself (env pair or no-echo prompt), not by `_lab-ctl`'s sops handling; a recipe that wants the secrets file exports `FLEET_MGMT_USER` and `FLEET_MGMT_PASSWORD` first.
- The failure rule is the recipe's: first failure ends the watch, Ctrl-C stops it. Interval 10 to 9999 as in the recipe.
- No `--json`.

## Open Questions
- [ ] **No live run.** Everything was tested against a fake Management server written from the fleetd-ddi source; nothing ran against a real fleetd-ddi, a real hawkBit or a terminal for the clear-screen path (that framing is unit-tested with an in-memory sink).
- [ ] **The five `fleet*` fields are not served yet.** The CLI is tested against its fake server only, written from the fleet backend repo's answer of 2026-11-29 (not kept in this repo); nothing was run against a lab backend that sends them, nor against a real hawkBit (unverified).
- [ ] **Effective poll interval:** the server's `pollStatus` may show the configured sleep, not the 30 s floor; that is the fleet backend repo's decision.
- [x] **TLS:** ADR-007 and `fleet-transport-v1.md`; the handshake is tested against an in-process rustls server.
- [ ] **A slow server under `--details`** can make one refresh longer than the interval: each request has the 30 s limit, and there is no overall refresh deadline in this slice.
- [ ] **Requests per refresh:** `--details` makes three requests per device, serially. Fine for a lab; a fleet of hundreds would want a lighter route or concurrency.
- [ ] **Real hawkBit** behaviour of the same routes is unverified (from memory: `installedDS` 204 and the `attributes` object match the documentation).
- [ ] Switching the fleet backend repo's runbooks and `lab-devices*` recipes to this command is that repo's change.
- [ ] A 404 on a lookup cannot tell a deleted device from a server without that route: against such a server every `--details` row shows dashes without a note.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] `--details` in the layout of the fleet backend's device listing (fake server only)
- [ ] Documentation updated (the fleet backend repo's recipes unchanged)

## Session Log
- 2026-11-29 — Feature doc created and implemented: `Access::connect`, `Client::paged` and `Client::reconnect` in `src/fleet.rs`; `src/devices.rs` (rows, fetchers, `cell`, time formatting, table, watch loop with injected sleeper and sink); `fleet devices` in `src/cli.rs` and `src/main.rs`. Tests: unit tests in `src/devices.rs` (rows, time, ago, escaping, table, watch framing, closed pipe), a clap parse test, and `tests/fleet.rs` against the fake Management server (`lab_answer` factored out of `lab()` and extended with action routes). Feature request for the fleet backend repo drafted (not kept in this repo).
- 2026-11-29 — `--details` now prints the layout of the fleet backend's device listing as requested by the fleet backend repo on 2026-11-29: summary line from the `Date` header (`Client::get_dated`, `Client::paged_dated`), ten columns, the four `fleet*` constants, MISMATCH and INSTALLED rules, `pollStatus` interval. Tests: the golden sample byte for byte (unit, from rows, and end to end from the fake server), the same without the new fields, unknown and hostile health, the rule cases, `parse_http_date`. Old `--details` tests rewritten; lean-table, `next-version` and `bundle` tests untouched. Not run against a real hawkBit or the lab.
- 2026-11-29 — LAST ACTION now shows `fleetClosingCode` as asked for by the fleet backend repo on 2026-11-29: an integer is shown, `null` or another type shows none, an absent key falls back to `lastStatusCode`. Tests: every rule row, no id, negative and very large integers (unit), and an error action with an earlier `lastStatusCode` through the binary. Not run against a lab backend that sends it.

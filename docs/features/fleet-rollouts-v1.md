---
gate: external
gate-note: the fleet backend's lab recipes run a staged rollout, a halt, a cancel and a rollback against these commands
desk-work: available
---

# Feature: fleet rollouts and cancel v1

`fleet rollouts list|show|create|start|pause|resume` and `fleet cancel`: staged rollouts and an operator cancel of one action.
Asked for by the fleet backend on 2026-12-20; siblings of `fleet assign` and `fleet actions` under ADR-008 (amended).

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Standard hawkBit routes only: `rollouts`, `rollouts/{id}`, `…/deploygroups`, `…/start`, `…/pause`, `…/resume`, `targets/{id}/actions/{aid}` (`GET`, `DELETE`) | The fleet proves a backend swap: the same commands must run on a stock hawkBit | The backend's own routes |
| New `src/rollouts.rs` (list, show, view parsing) with `rollouts/control.rs` (start, pause, resume) and `rollouts/create.rs`; new `src/cancel.rs` | Siblings of `bundles.rs` and `bundles/assign.rs` | Growing `actions.rs` or `targets.rs` |
| `create` resolves `<name>@<version>` as `assign` does: the live bundle row from `GET /rest/v1/fleet/bundles`, then find-or-create of its distribution set (user decision) | A fresh image has no set (`bundles push` never creates one); one resolution, one set per bundle | A second lookup; requiring a set id; a set per rollout |
| That code is moved out of `assign.rs` into `bundles/resolve.rs` and shared, not copied | Two copies drift; a wrong set flashes boards | Copy-paste |
| ADR-008 gets one more backend-route read: the bundle listing in `rollouts create` | Chip, bound target and the set's module come only from the bundle row | Skipping the chip check |
| Before any write, `create` checks that every listed device exists and reported the bundle's chip; a bound bundle is refused unless the only device of the whole rollout is the bound one | Same refusals as `assign`, for many devices | Checking the first device only |
| The set create is the only write before the rollout `POST`, and comes after every refusal | A refused rollout leaves nothing behind but a reusable set | Creating the set first |
| Rollout `targetFilterQuery` is the OR of every listed device; each group has its own filter and `targetPercentage` 100 | The server requires the rollout-level query; the OR keeps it exactly the listed boards | An empty or wildcard query |
| Filters are `controllerId==a,controllerId==b` only; device ids pass `valid_controller_id` (`[a-z0-9-]`) before any connection | The server's RSQL subset has `==` and `,` only; no glob or operator can occur | Escaping RSQL |
| Fixed in the payload: `type` `forced`, `errorAction` `PAUSE`; no `amountGroups`, no `dynamic` | The only values the backend accepts; out of scope | Flags for them |
| Thresholds, success action, name and bundle are mandatory flags without defaults | A default threshold decides what halts unattended | Defaults of 50 |
| Threshold and success action are sent per group and at rollout level | A stock hawkBit reads the rollout level as the fallback; the backend accepts both | Group level only |
| Optional `--canary-success-action pause\|nextgroup` sets the first group's action; absent, it is `--success-action` (user decision) | The canary pauses for a look, the waves go on; command lines with `nextgroup` keep their meaning, while `--success-action pause` is now refused on the last group (next row); `create` is unreleased, so no migration note | A mandatory flag; actions per wave |
| The rollout-level `successAction` is `--success-action`, the waves' value (user decision) | A canary PAUSE must not leak into the fallback a stock hawkBit reads | Mirroring the canary |
| A PAUSE on the last group (one-group rollouts too) is a usage error (exit 2) before any connection, naming that group (user decision) | `resume` refuses to lift a pause with no group left, so the rollout never reads `finished` | Exit 1; allowing it |
| Before the write, `create` prints per group in words when it halts and when it goes on | The operator reads the real rule: error is a strict "more than", success is "at least" | Printing the numbers only |
| `create` never starts; the answer must be one rollout of that name, else a lost write (hint: `fleet rollouts list`) | Starting is a separate, confirmed step | `--start` |
| Rollout states, all stock hawkBit values (user decision): `creating`, `ready`, `paused`, `starting`, `stopped`, `running`, `finished`, `deleting`, `deleted`, `waiting_for_approval`, `approval_denied`, `scheduled`; any other is an error that does not echo the value | Plain hawkBit reports more than the backend; unknown still means a changed contract | The four states of the backend; tolerance |
| Group states: `ready`, `scheduled`, `running`, `finished`, `error`; strict like the rollout state | Same reason | Tolerance |
| `start` acts only on `ready`; `resume` only on `paused`; `pause` on `running`, and exits 0 on `paused` with one line | A halted rollout is already paused; a pause in an incident must not fail on that | Failing on `paused` |
| `start` and `resume` need `--confirm`; `pause` does not | Pause is the brake | `--confirm` on all three |
| `resume --confirm` names the group the server will act on, by hawkBit's `shouldStartNextGroupOnResume`, read from the groups in id order: the last group that is not `ready`/`scheduled` decides; if it is in `error`, or its success action is PAUSE and `finished * 100 >= threshold * targets` holds, the server starts the first `ready`/`scheduled` group and that group is named; otherwise nothing new starts, resume only continues the running group(s), and the decision group is named (the output says so and lists the running groups). Several running groups are normal and never refused. Refused (exit 1, no write): no group has started; a group should start but none is scheduled; the success action, threshold or counts the rule needs are absent. The `POST` carries no group, so `--confirm` only vouches for the groups as read just before it | After an error halt or a pause-on-success the server starts the next group, so the operator must name it; guessing the running group named the wrong one | A rollout-name-only confirm; refusing several running groups |
| `start`, `pause`, `resume` accept 200, 202 or 204; `Request::success` becomes a set | The backend answers 204, a stock hawkBit 200; the conformance binding accepts all three | A second request type |
| Before any write, `create` reads `GET /rest/v1/rollouts` and refuses a name already taken | A 409 after the set create would leave a set behind; the clash is predictable | Finding out from the 409 |
| `--bundle <name>@<version>` is a flag, like `--name` and `--group` (split at the last `@`) | `assign` takes a positional id; a flag cannot be mistaken for it | A positional |
| At most 500 groups (the backend's limit) and 500 devices in all, refused as a usage error before any connection | Two reads per device happen before the first write and the rollout filter lists every device | No cap |
| `create` refuses a group filter or a rollout filter over 1024 bytes as a usage error (exit 2) before any connection, saying how many bytes over and that the rollout needs fewer devices | The fleet backend's RSQL length limit answers a 400; the rollout filter lists every device, so about 40 to 57 devices is the real cap, below the 500-device cap | Finding out from the 400 |
| A 400 from the `pause` `POST` is answered by one more read of the rollout, never a second `POST`: `paused` exits 0 with the already-paused line, any other state is a refusal (exit 1) naming the state and the 400 | A pause that loses a race with a halt gets 400 ("only a running rollout can be paused") but the rollout is paused as asked | Exit 1 on the 400; a second `POST` |
| `create` refuses a device with an open action (`updateStatus` pending), exit 1, before the first write, by the check `assign` makes on the same `GET /targets/{id}` (shared helper, no extra request) | The server cancels a device's open action as superseded when its group starts, hours later | Finding out when the group starts |
| Every write is sent once, never retried; a lost answer points to `fleet rollouts show <id>` | ADR-008 | Retrying |
| `fleet cancel` reads the action first (`GET targets/{id}/actions/{aid}`), then `DELETE` without `force` | The two 405 causes need telling apart | `DELETE` first |
| Cancel exits: requested 0; already cancelling 0 (one line); already finished or inactive 1 (a distinct line) (user decision) | A repeated cancel in a recipe succeeds; a cancel that cannot happen fails | Both 0; both 1; a new code |
| A 405 from the `DELETE` is read again and mapped to the same two outcomes; when the read cannot tell, a refusal (exit 1) | The server answers 405 for both | Guessing |
| No `--force`, no rollout-level cancel, no ledger reads, no `amountGroups`, no raw filters | Out of scope; the override needs its own confirmation design | Adding them now |
| `list` pages with `Client::paged` over the actions' paging rules; table newest first, `--json` in server order, one document | Same shape as `fleet actions` | A new paging loop |
| Every new leaf takes `--mgmt-url` | The fleet's `lab_ctl.py` appends it after all arguments | Env only |
| Usage errors (exit 2) before any connection: a bad id, group, threshold or bundle, an empty or repeated group, a device in two groups; a mismatched `--confirm` is a refusal (exit 1), also before any connection where it only compares arguments | ADR-008 exit codes; assign's rule | Checking in the handler after connecting |

## Constraints
- Routes: the standard ones above, plus, for `create` only, `GET /rest/v1/fleet/bundles`; a route test per command guards both (ADR-008).
- TLS, credentials, URL and exit codes are those of `fleet devices`: `0`, `1` runtime error or refusal, `2` usage, `3` unreachable, `4` credentials rejected.
- Rollout and group names, states and messages from the server are escaped and cut like the other commands; `--json` is never cut and is terminal-safe.
- The credentials never reach argv, stdout or stderr.
- A refusal of `create` comes before the set create and the rollout `POST`; the set create and the rollout `POST` are each sent once.
- A lost set create ends the command; a set created before a refused rollout is reused by the next try. A 400 or 409 from the rollout `POST` after the set create (other than a taken name, which is read first) can still leave that harmless, reusable set.
- Device ids in a group are never glob, comma or RSQL text: `valid_controller_id` is the only gate.
- The server's rollout state is read before `start`, `pause` and `resume`; a second state check after the write is not made.
- `show` prints a group's errors next to its error limit and one line in words for each group that is over it.
- `fleet cancel` never sends `force`; no query string is sent on the `DELETE`.
- The canary action needs no server change: fleetd-ddi takes a group's own `successAction`, else the rollout's.
- The per-group stderr plan names each group's own action (`then pause` / `then nextgroup`); the `--confirm` text is unchanged.

## Open Questions
- [ ] The fleet backend confirms `--bundle <name>@<version>` as a flag (the request does not say flag or positional); built as a flag.
- [ ] `scheduled` as a rollout state stays in the accepted set (user's word). The fleet backend's rollouts are only `ready`, `running`, `paused` and `finished`, and its groups are never `ready`; the rest of the set is for a stock hawkBit.
- [x] A `pause` that loses a race with a halt answers 400: re-read once, `paused` exits 0 (decided above; built).
- [ ] Whether `show` needs `--json` (not asked for).
- [x] An action view's `status` and `active` as the cancel read uses them: confirmed by the fleet backend's review of its source.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated
- [x] Canary success action and last-group PAUSE refusal (built and tested)

## Session Log
- 2026-12-20 — Requested by the fleet backend; user decisions on the set resolution, the full state set, the cancel exit codes and the roadmap item; designed by a workflow
- 2026-12-20 — `rollouts create` built on `bundles/resolve.rs` (moved out of `assign.rs`); lab run against the fleet backend still to do
- 2026-12-20 — Fleet backend review fixes: `resume` follows the server's next-group rule, filters over 1024 bytes are a usage error, a pause that races a halt exits 0 after a re-read, `create` refuses a device with an open action
- 2026-12-22 — Updated: the fleet backend asked for a canary-only PAUSE; `--canary-success-action` and the last-group PAUSE refusal decided

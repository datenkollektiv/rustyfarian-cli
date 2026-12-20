# ADR-008: Fleet operator commands and the fleet backend's routes

## Status
Accepted; amends ADR-004's "standard hawkBit routes" scope and `docs/features/fleet-devices-v1.md` ("no other commands of the operator CLI")

## Context
The fleet backend retires its own operator CLI and runs every lab recipe through rustyfarian-cli.
Its device view (`/rest/v1/fleet/devices`) and its bundle routes (`/rest/v1/fleet/bundles`) are not standard hawkBit.
Until now every fleet command used standard hawkBit routes only, so one client served a plain hawkBit and the lab backend.
The backend's wire types live in a private, local-only crate, which a public crate cannot depend on.

## Decision
- **New commands:**
  - `fleet devices --json`;
  - `fleet bundles [--json] [--deleted]`, `fleet bundles push`, `fleet bundles delete`;
  - `fleet targets create`, `fleet targets rotate`;
  - `fleet assign`.
  They keep the operator CLI's behaviour, with the decisions in `docs/features/fleet-operator-commands-v1.md`.
  - `fleet actions` (added 2026-12-05) is new, not ported; its decisions are in `docs/features/fleet-actions-v1.md`.
  - `fleet rollouts list|show|create|start|pause|resume` and `fleet cancel` (added 2026-12-20) are new, not ported; their decisions are in `docs/features/fleet-rollouts-v1.md`.
- **Routes:**
  - `devices --json`, `bundles`, `push` and `delete` may use the backend's own `/rest/v1/fleet/*` routes.
  - `targets` and `assign` use the standard target and distribution-set routes.
  - `actions` uses the standard target action routes only: `targets/{id}/actions` and `targets/{id}/actions/{aid}/status`.
  - `rollouts` and `cancel` use the standard routes only: `rollouts`, `rollouts/{id}`, `rollouts/{id}/deploygroups`, `rollouts/{id}/start|pause|resume`, and `targets/{id}/actions/{aid}` (`GET`, `DELETE` without `force`).
  - `rollouts create` makes the same one extra read as `assign` (`GET /rest/v1/fleet/bundles`) and, as `assign` does, finds or creates the bundle's distribution set (`distributionsets`) and reads each listed device (`targets/{id}`, `…/attributes`). Its set create is its only write before the rollout `POST`.
  - `assign` makes one extra read, `GET /rest/v1/fleet/bundles` (with `deleted=true` when given a bundle id), because the chip, the bound target and `--confirm` need the bundle row, which standard routes do not carry.
  - The `fleet devices` table, `--details`, `next-version` and `bundle` keep standard routes only.
  - A per-command route allow-list test guards both rules, and each new command has one: `rollouts` and `cancel` stay on the standard routes, `rollouts create` adds only the bundle listing and the rollout list.
- **Own types:** `serde_json::Value` plus small typed parts. The backend's limits are ported as constants; its crate is not a dependency.
- **Health:** the closed set of eight health values is strict in `--json` and the new commands; there an unknown value is an error that does not echo the value.
  The rollout states (stock hawkBit's set) and group states are strict the same way.
  The table, `--details` and `--watch` stay tolerant, so a watch survives a new server state.
- **Exit codes** as the other fleet commands: `0` ok, `1` runtime error or any refusal (400, 404, 405 on a cancel, 409, 412, local checks, a mismatched `--confirm`; a cancel of an action that is already cancelling is `0`), `2` usage, `3` unreachable (including a failed TLS handshake), `4` credentials rejected.
- **Writes:**
  - A write is never retried.
  - `delete`, `rotate` and `assign` read the current state first, and refuse before their first write.
  - `--confirm` must repeat what the server holds, byte for byte.
  - `rollouts start|resume` and `cancel` read the rollout or action first and refuse before their write; `rollouts pause` has no `--confirm` (it is the brake).
  - `rollouts create` refuses before its first write (the set create), and never starts the rollout.
  - `rollouts start|pause|resume` accept 200, 202 or 204.
  - `rollouts create` also reads `GET /rest/v1/rollouts` before its first write and refuses a taken name, so a 409 cannot follow the set create.
  - `rollouts pause` accepts a 400 (the rollout may have left `running`), re-reads the rollout once and exits 0 if it is `paused`; the POST is still sent once.
  - `rollouts create` refuses a device with an open action (exit 1, before any write).
  - `rollouts create` refuses a rollout or group filter over the fleet backend's 1024-byte RSQL limit (exit 2, before any connection).
  - `rollouts resume` names the group the server will act on, by hawkBit's next-group-on-resume rule read from the groups in group-id order: the first unstarted group after an error or a satisfied PAUSE success action, else the last started group (the running groups continue); several running groups are normal. The `POST` names no group, so `--confirm` vouches only for the groups as read.

## Consequences
- The new commands need the fleet backend; against a plain hawkBit they fail with the server's 404.
- `rollouts` (except `create`) and `cancel` also run on a plain hawkBit; `rollouts create` needs the backend's bundle listing.
- The wire contract is pinned by fixtures copied from the backend's types; a backend change needs a matching change here.
- The backend's lab recipes change their flag (`--mgmt` becomes `--mgmt-url https://…`) and their stderr match (`error:` prefix).

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Ask the backend for standard routes first | One route rule | Blocks retiring its CLI on new server work | The device view and bundles have no hawkBit equivalent |
| Depend on the backend's types crate | Shared types | Private, local-only repo; breaks `cargo install --git` | Not resolvable from a public repo |
| A separate `fleet-ops` binary | Keeps `fleet` standard-only | Two tools, two installs | One CLI is the point |

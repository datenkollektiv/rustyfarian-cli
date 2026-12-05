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
- **Routes:**
  - `devices --json`, `bundles`, `push` and `delete` may use the backend's own `/rest/v1/fleet/*` routes.
  - `targets` and `assign` use the standard target and distribution-set routes.
  - `actions` uses the standard target action routes only: `targets/{id}/actions` and `targets/{id}/actions/{aid}/status`.
  - `assign` makes one extra read, `GET /rest/v1/fleet/bundles` (with `deleted=true` when given a bundle id), because the chip, the bound target and `--confirm` need the bundle row, which standard routes do not carry.
  - The `fleet devices` table, `--details`, `next-version` and `bundle` keep standard routes only.
  - A per-command route allow-list test guards both rules.
- **Own types:** `serde_json::Value` plus small typed parts. The backend's limits are ported as constants; its crate is not a dependency.
- **Health:** the closed set of eight health values is strict in `--json` and the new commands; there an unknown value is an error that does not echo the value.
  The table, `--details` and `--watch` stay tolerant, so a watch survives a new server state.
- **Exit codes** as the other fleet commands: `0` ok, `1` runtime error or any refusal (400, 404, 409, 412, local checks, a mismatched `--confirm`), `2` usage, `3` unreachable (including a failed TLS handshake), `4` credentials rejected.
- **Writes:**
  - A write is never retried.
  - `delete`, `rotate` and `assign` read the current state first, and refuse before their first write.
  - `--confirm` must repeat what the server holds, byte for byte.

## Consequences
- The new commands need the fleet backend; against a plain hawkBit they fail with the server's 404.
- The wire contract is pinned by fixtures copied from the backend's types; a backend change needs a matching change here.
- The backend's lab recipes change their flag (`--mgmt` becomes `--mgmt-url https://…`) and their stderr match (`error:` prefix).

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Ask the backend for standard routes first | One route rule | Blocks retiring its CLI on new server work | The device view and bundles have no hawkBit equivalent |
| Depend on the backend's types crate | Shared types | Private, local-only repo; breaks `cargo install --git` | Not resolvable from a public repo |
| A separate `fleet-ops` binary | Keeps `fleet` standard-only | Two tools, two installs | One CLI is the point |

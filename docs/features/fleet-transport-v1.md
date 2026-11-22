---
gate: external
gate-note: a run of the fleet commands against the fleet backend's TLS Management API (its cutover)
desk-work: available
---

# Feature: fleet transport v1 (TLS 1.3, one private root)

Moves every fleet command onto one TLS-only transport, as ADR-007 decides.
Asked for by the fleet backend on 2026-11-29, as the base of its operator CLI's retirement.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| ureq `~3.5` without TLS feature, own rustls connector (`Agent::with_parts`) | Only way to get TLS 1.3 only and resumption off | ureq `TlsConfig`; own HTTP layer |
| ring provider, `TLS13` only, one-root store, no resumption, no early data, ALPN http/1.1 | The fleet backend's ADR 004 | Defaults |
| `FLEET_ROOT_CERT` mandatory, exactly one certificate | One issuer; no public-root fallback | ADR-005's optional root |
| `https://` only; `https://localhost` refused; default `https://127.0.0.1:8081` | Leaf has IP SANs only | Loopback http |
| `fleet bundle` without a root fails unless `--offline` (user decision) | One rule for every fleet command | Soft skip of the version lookup |
| Loopback is never proxied | The Basic header must not reach a proxy | ureq's env proxy for all |
| Password floor 16 bytes, env and prompt alike, exit 1 | The server's floor; one answer per source | Exit 4 for the prompt |
| Exit codes: 0 ok, 1 runtime or refusal, 2 usage, 3 unreachable or TLS failure, 4 rejected | Existing classes, mapped once in `main.rs` | New codes |

## Constraints
- Every TLS rule is proven by a test against an in-process rustls server with an rcgen root, not only by config values.
- `Cargo.lock` holds no `webpki-roots`, `aws-lc-*` or `rustls-native-certs`; `deny.toml` bans them.
- Writes are never retried; a connect or handshake failure is "unreachable", never "answer lost".

## Open Questions
- [ ] The first run against the fleet backend's real TLS listener (its cutover is in parallel).

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Designed by a read-only workflow; user decisions on scope, `fleet bundle`, exit codes
- 2026-11-29 — Implemented in slices; TLS rules proven on the wire; `just verify` and `just act test` green

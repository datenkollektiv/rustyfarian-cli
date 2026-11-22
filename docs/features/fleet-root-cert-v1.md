---
gate: none
desk-work: available
---

# Feature: trust a private root from FLEET_ROOT_CERT v1

Superseded by ADR-007 and `fleet-transport-v1.md`: the root is now mandatory and must be exactly one certificate.

`FLEET_ROOT_CERT` names a PEM file with the CA certificate(s) the https Management API is verified against.
It applies to `fleet next-version`, `fleet bundle` and `fleet devices`.
Requested by the fleet backend repo on 2026-11-29: its Management API will move to TLS with a leaf signed by a private fleet root (IP SANs 127.0.0.1 and ::1).
Nothing here was run against a real hawkBit server or a real private-root handshake; what is stated below was read in code and in the `ureq` 3.5.2 source, or covered by tests against fakes.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Env var `FLEET_ROOT_CERT`, a path to a PEM file; no flag | One setting for three commands; none was requested | A `--root-cert` flag per command |
| When set, only that file is trusted; the public roots are not added (ADR-005) | Any public CA could otherwise vouch for the fleet host | Public roots plus the private one |
| Set but empty, unreadable or without a certificate is an error, exit 1, naming the variable and the path | A typo is found early, before any request or credential prompt | A warning and a fallback to the public roots |
| An empty value (`FLEET_ROOT_CERT=`) is "set but empty", unlike `FLEET_MGMT_URL` | The decided rule; an empty path is a mistake worth naming | Treating it as unset |
| Checked in `Access::resolve`, after the URL and before the credentials | `fleet bundle` then treats it like a refused URL (hard error) unless `--offline` | Checking at the first request |
| Validated even for a plain-http loopback URL, but unused there | A typo is found early; `ureq` consults the TLS config for https only | Skipping the check for http |
| Kept in the `Client` and passed again by `reconnect` | A watch rebuilds its agent before each refresh and must keep the root | Building it once into the first agent |
| Loaded with `ureq::tls::parse_pem`; every certificate kept, keys and other sections ignored, malformed PEM an error | A file may hold several certificates; `Certificate::from_pem` returns the first only | `Certificate::from_pem` |
| No new dependency | `ureq`'s `rustls` feature already provides `TlsConfig`, `RootCerts::Specific` and the PEM parser | `rustls-pemfile`, `rustls-native-certs` |
| The certificate is not removed from child-process environments | It is public material | Scrubbing it like the credentials |

## Constraints
- No new runtime dependency; `Cargo.toml`, `Cargo.lock` and `deny.toml` do not change.
- The plain-http loopback rule and the proxy rule of ADR-004 are unchanged.
- Error texts name the variable and the path, never any certificate bytes.

## Open Questions
- [ ] **Handshake against a private root is untested.** No crate in `Cargo.lock` can generate an X.509 certificate with IP SANs, and a committed key is not allowed. A later slice could add `rcgen` as a dev-dependency; that needs its own decision.
- [ ] **The DER is only shape-checked at load** (one SEQUENCE whose length covers the rest, `der_is_sequence` in `src/fleet.rs`). A well-shaped but invalid certificate is dropped silently by the rustls root store and fails only at the handshake.
- [ ] **Only the wiring is covered:** the unit tests check the loaded certificates. That `RootCerts::Specific` builds the root store from those certificates alone was read in `ureq` 3.5.2 `tls/rustls.rs` (`RootCertStore::empty()` plus `add_parsable_certificates`); no handshake was run, so the claim is not exercised.
- [ ] **No real hawkBit** was used.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Feature doc created; implemented in `src/fleet.rs` (`PrivateRoot`, `load_root_cert`, `build_agent`), help text in `src/cli.rs`.

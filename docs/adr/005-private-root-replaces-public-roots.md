# ADR-005: A private root from FLEET_ROOT_CERT replaces the public roots

## Status
Superseded by ADR-007

## Context
ADR-004 chose `ureq` with `rustls` and the bundled `webpki-roots`, so only public CAs are trusted.
The fleet backend repo will move its Management API to TLS with a leaf signed by a private fleet root (IP SANs 127.0.0.1 and ::1); it asked for this on 2026-11-29.
With the public roots only, `fleet next-version`, `fleet bundle` and `fleet devices` would all fail the handshake.

## Decision
The environment variable `FLEET_ROOT_CERT` names a PEM file with one or more CA certificates.
When it is set, https verification trusts only the certificates in that file; the public roots are not added.
When it is unset, behaviour is as before.
A set but empty, unreadable or certificate-less file is an error (exit 1) when the fleet access is resolved, before any request and before a credential prompt.

Why replace rather than add:
- A trust set that is the union of public and private roots lets any public CA vouch for the fleet host; the fleet has one issuer and should trust only it.
- It is the smaller change: `ureq` takes `RootCerts::Specific` with no new dependency and no platform crates.

## Consequences
- The three fleet commands share one setting; there is no flag in this slice.
- A user who sets the variable can no longer reach a hawkBit behind a public CA with the same environment; they unset it for that.
- The certificate is public material, so it is not removed from child-process environments.
- The DER inside a PEM section only gets a shape check at load time; a well-shaped but invalid certificate is dropped by rustls and fails at the handshake.
- A handshake against a private root is untested here (see `docs/features/fleet-root-cert-v1.md`).

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Add the private root to the public roots | One setting works for both kinds of host | Any public CA can vouch for the fleet host | Weaker trust for no stated need |
| `rustls-platform-verifier` (OS trust store, from ADR-004) | No file to point at | Platform crates, and the root must be installed system-wide | Larger change, broader trust |
| A `--root-cert` flag | Visible in `--help` per command | Three flags to keep in step; no request for it | Not asked for; the variable is enough |

# ADR-007: Fleet client over TLS 1.3 with one private root

## Status
Accepted; supersedes ADR-005, and the transport rule, trust anchors and proxy rule of ADR-004

## Context
The fleet backend moves its Management API to TLS only (its ADR 004), and its rules bind every client:
- TLS 1.3 only;
- exactly one private root;
- no public-root fallback;
- no plain http, loopback included;
- ring as the provider;
- the server name is the dialled IP literal;
- no session resumption and no early data.

ADR-004 allowed plain `http://` to loopback and trusted the bundled public roots.
ADR-005 replaced those roots when `FLEET_ROOT_CERT` was set and kept them when it was unset.
ureq 3.5's own `TlsConfig` cannot restrict protocol versions or turn resumption off.

## Decision
- **Every fleet command uses one transport.** That covers `devices`, `next-version`, `bundle` and the operator commands of ADR-008.
- **ureq stays the HTTP layer,** pinned `~3.5`, without its TLS feature. TLS comes from our own rustls connector, plugged in through `Agent::with_parts`:
  - `ClientConfig::builder_with_provider(ring)`, `with_protocol_versions(&[TLS13])`, a root store holding exactly the one certificate, `Resumption::disabled()`, no early data, ALPN `http/1.1`;
  - the server name is taken from the URL host, so an IP literal yields an IP server name.
- **`FLEET_ROOT_CERT` is mandatory** and must hold exactly one certificate. Unset, empty, unreadable, several certificates or bad DER is an error before any request and before any credential prompt.
  - `fleet bundle` then fails unless `--offline` is given.
- **`https://` only.**
  - `http://` is refused with a hint about `https://` and `FLEET_ROOT_CERT`.
  - `https://localhost` is refused, because the backend's leaf carries IP SANs only.
  - The default URL is `https://127.0.0.1:8081`.
- **Proxy:** a loopback host never goes through an environment proxy; other hosts may use one, since it only tunnels the TLS connection.
- **Passwords** shorter than 16 bytes are refused before any connection, from the environment or the prompt alike.
- **Supply chain:** `deny.toml` bans `webpki-roots`, `aws-lc-rs`, `aws-lc-sys`, `rustls-native-certs` and `rustls-pemfile`; PEM is parsed with `rustls-pki-types`.

## Consequences
- A hawkBit behind a public CA can no longer be reached by any fleet command; this is accepted, since the private fleet is the only target.
- The connector uses ureq's unversioned connector API, so a ureq minor update may need a change in that one file.
  The pin and the wire tests make such a break loud.
- Every networked test runs against an in-process rustls server with an rcgen root.
  The TLS rules are proven on the wire:
  - the negotiated version is 1.3, and a TLS 1.2-only server is refused;
  - two connections resume zero times;
  - wrong name, unknown root and expired leaf are each refused.
- `webpki-roots` and its licence (CDLA-Permissive-2.0) leave the build.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| ureq's `TlsConfig` with a TLS13-only provider | No unversioned API | Resumption stays on; `tls12` code compiled in | Violates the backend's TLS rules |
| rustls over `TcpStream` with an own HTTP/1.1 layer | No ureq coupling | Own framing, chunking and limits | More code of our own (VISION) |
| reqwest blocking | Mature | Pulls an async runtime and much more | Weight; ADR-001 chose blocking ureq |
| Keep a legacy path for the old commands | Old commands keep public roots | Two transports to test | User decision: one transport |

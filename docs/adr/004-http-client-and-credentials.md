# ADR-004: `ureq` with rustls for the fleet client, and the credential model

## Status
Accepted; transport rule, trust anchors and proxy rule superseded by ADR-007; route scope amended by ADR-008

## Context
`fleet next-version` and `fleet bundle` ask a Management API for the versions in use.
The API is standard Eclipse hawkBit (`GET /rest/v1/softwaremodules`, `GET /rest/v1/targets/<id>/installedDS`), so the same code must work against the lab fleet backend over a loopback port-forward and against a real hawkBit behind TLS.
The CLI is a blocking, host-side tool (ADR-001), and the API is HTTP Basic.
`VISION.md` left "Secrets and probe" open; this ADR answers the credential half for the fleet client only (no SOPS, no secret files).

## Decision
- **HTTP client: `ureq` 3.x** with `default-features = false, features = ["rustls"]`.
  Blocking, no async runtime, TLS by rustls with the bundled `webpki-roots` trust anchors, gzip off.
  The client never follows redirects (a redirect could carry the Basic credential to another host or to plain http), sets connect (5 s) and total (30 s) timeouts, and limits every answer body to 1 MiB.
  **Proxies:** `ureq` reads `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` by default, which would send the Basic header of a loopback `http://` target to a proxy in clear text.
  So a plain-http target gets no proxy at all (`proxy(None)`); an https target may use one from the environment, because the proxy only tunnels (CONNECT) and TLS protects the header end to end.
- **Transport rule:** `https://` to any host; plain `http://` only to a loopback address (127.0.0.0/8, `::1`, `localhost`), checked before any connection and before any credential prompt.
  A URL with a user name or password is refused.
  Default URL `http://127.0.0.1:8081` (the lab's port-forward); `--mgmt-url`, else `FLEET_MGMT_URL`.
- **Child processes:** `FLEET_MGMT_USER`, `FLEET_MGMT_PASSWORD` and `FLEET_MGMT_URL` are removed from every child's environment (cargo and so every `build.rs`, espflash, git, rustc); all `Command`s are made by `proc::command`, and a unit test fails if a source file builds one by hand.
- **Credentials:** `FLEET_MGMT_USER` and `FLEET_MGMT_PASSWORD`, both or neither (one without the other is an error); else a no-echo prompt on the controlling terminal (`/dev/tty`, via `rpassword` for the password), so it works while stdout is captured by `$(...)`.
  No sops, no secret files, no `.env` parsing, nothing in argv.
  `Credentials` has a hand-written `Debug` and no error message includes a credential.
- **Other crates:** `rpassword` (no-echo terminal read, which std lacks), `sha2` (the bundle image hash, instead of shelling out to `shasum`), `base64` (the Basic header) and `percent-encoding` (device id in a URL path).
  `base64` and `percent-encoding` are already in the tree through `ureq`.
- **`deny.toml`:** three licences added to the allow list for the rustls stack: ISC (`ring`, `rustls-webpki`, `untrusted`), BSD-3-Clause (`subtle`) and CDLA-Permissive-2.0 (`webpki-roots`).
  `cargo deny` also warns about two `windows-sys` versions (`ring` pulls 0.52, the rest 0.61); Windows only, left as a warning.

## Consequences
- One blocking client covers loopback http and https; no second code path for TLS.
- **A private CA is not trusted unless `FLEET_ROOT_CERT` is set (ADR-005).** `webpki-roots` carries public roots only, so a hawkBit behind a lab-internal CA fails the handshake.
  The `rustls-platform-verifier` feature of `ureq` (OS trust store) would fix that at the cost of platform crates; superseded for the private-root case by ADR-005 (`FLEET_ROOT_CERT`) and `docs/features/fleet-root-cert-v1.md`.
- **The HTTPS path is untested** here: the tests use a plain-HTTP fake server on 127.0.0.1, and no TLS server is available. Only the build and the transport rule are covered.
- `ring` builds C and assembly, so cross-compiling the release binaries (ADR-003, later) needs a C toolchain per target.
- The prompt is unix-only; on other platforms the credentials must come from the environment.
- Env-var credentials are visible to the user's other processes of the same session and in `/proc/<pid>/environ` for the CLI's lifetime; this is the same trade-off the fleet backend's operator CLI makes.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| `reqwest::blocking` | Familiar, rich API | Pulls tokio, hyper and more; large dependency tree for two GETs | `ureq` is smaller and already blocking |
| `ureq` with `native-tls` | OS trust store, no `ring` | OpenSSL on Linux, system library at build and run time | Harder to ship one static-ish binary |
| `ureq` with `platform-verifier` | OS trust store, private CAs work | More platform crates, more licences to review | Not needed until a private-CA hawkBit exists |
| Shell out to `curl` | No dependency | Credentials in argv or a config file, output parsing, `curl` required on the host | Violates the "never in argv" rule and ADR-001 |
| Credentials from a file or sops | No prompt | A secret at rest the tool must manage | Out of scope for this tool; env or prompt only |
| Allow plain http to any host | Simpler | Basic auth in clear text across a network | Refused: loopback only |

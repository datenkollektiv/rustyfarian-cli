# ADR-010: Bench client transport with one root from the environment

## Status
Accepted

## Context
`submit` talks to the bench host's `serve`, which the Python client reaches over https or plain http.
Python trusts the OS CA store, or only the PEM in `RUSTYFARIAN_BENCH_CA` when it is set.
ADR-007 bans `webpki-roots` and `rustls-native-certs`, builds rustls with ring and without `tls12`, and plugs its own connector into ureq.

## Decision
- **https trusts exactly the certificate in `RUSTYFARIAN_BENCH_CA`;** https without it is an error before any build.
- **No public roots, no OS store:** the ADR-007 bans in `deny.toml` stay.
- **TLS as ADR-007:** ring, TLS 1.3 only, the same connector shape; only the root source differs.
- **Plain `http://` is allowed,** as in Python, for an open bench or a tunnel.
- A bearer token is refused over `http://` off loopback.
- A loopback host never goes through an environment proxy.
- Text from the bench host (ids, verdicts, details and the job log) is shown with control characters as `?`.
- The job log keeps newlines and tabs and drops complete ANSI CSI sequences, so ESP-IDF colours vanish instead of showing as `?[0;32m`.

## Consequences
- A bench behind a public CA needs that CA's root in `RUSTYFARIAN_BENCH_CA`; this is accepted.
- One TLS code path serves fleet and bench, with two root sources.
- The serve host must offer TLS 1.3; uvicorn on a current Python does.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| rustls-platform-verifier | Matches Python | Lifts an ADR-007 ban | Supply-chain stance |
| webpki-roots for bench | No CA file for public certs | CDLA licence back; ban reversed | Supply-chain stance |
| https only, as fleet | One rule | Breaks tunnel and open-bench use | Python allows http |

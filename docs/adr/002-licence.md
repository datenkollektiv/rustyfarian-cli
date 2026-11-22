# ADR-002: Dual licence MIT OR Apache-2.0

## Status
Accepted

## Context
The skeleton shipped without a licence, so it was `publish = false` and `deny.toml` ignored private crates (ADR-001).
The rustyfarian siblings (e.g. rustyfarian-ws2812, rustyfarian-bench) are dual licensed MIT OR Apache-2.0, and a family tool should look like its siblings.
A licence is a prerequisite for any public release, crates.io or binaries.

## Decision
License the crate as `MIT OR Apache-2.0`, the Rust ecosystem default, with `LICENSE-MIT` and `LICENSE-APACHE` in the repo root and the standard README section.
`deny.toml` no longer ignores private crates; the crate's own licence is checked like any dependency's.

## Consequences
- Matches the family and most of the crates it depends on; no licence friction for consumers.
- Unblocks publishing; whether and when to publish is left to the distribution ADR, so `publish = false` stays for now.
- Contributions are dual licensed by default (Apache-2.0 section 5, stated in the README).

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| MIT only | One file, shortest | No explicit patent grant | Differs from the family |
| Apache-2.0 only | Patent grant | Incompatible with GPLv2 users | Differs from the family |
| No licence | Nothing to decide | Cannot be published or reused | Blocks distribution |

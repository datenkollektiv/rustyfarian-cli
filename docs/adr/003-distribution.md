# ADR-003: Local `just install` for the test phase

## Status
Superseded by ADR-006

## Context
`VISION.md` left open how the binary reaches every host: GitHub release binaries, `cargo-binstall` or `cargo install --git`.
Four feature docs carried a "distribution gate": consumers could not switch their recipes to the CLI until this was settled.
The first real commands (`host target`, `board info`, `board device-id`, `board flash`) now exist and need internal testing against real consumers before any release channel is worth building.

## Decision
During the internal test phase the CLI is installed from a local checkout with `just install` (`cargo install --path . --locked --force`), re-run to update.
Nothing else is decided now: release binaries, `cargo-binstall`, `cargo install --git`, publishing to crates.io and version pinning in consumers are revisited after internal testing, in a new ADR that supersedes this one.

## Consequences
- The distribution gate is lifted for testing: a consumer recipe may call `rustyfarian-cli` on a machine where `just install` was run.
- Every test host needs a checkout of this repo and a Rust toolchain; there is no pinned version, so a host runs whatever was last installed.
- A consumer recipe that calls the CLI breaks on a host without it; until a release channel exists, switched recipes are for test hosts, not for every clone.
- No release automation, no published crate: `publish = false` stays (ADR-001, ADR-002).

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| GitHub release binaries | No toolchain on the host | Release workflow and per-target builds to maintain | Too early; decided after internal testing |
| `cargo-binstall` | One command, prebuilt | Needs release binaries first | Depends on the above |
| `cargo install --git` | No checkout, pinnable by tag | Needs tags and a public or authenticated repo | Decided after internal testing |

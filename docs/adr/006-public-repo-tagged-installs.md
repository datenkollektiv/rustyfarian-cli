# ADR-006: Public GitHub repo with tagged installs

## Status
Accepted; supersedes ADR-003

## Context
ADR-003 kept the CLI on local `just install` until internal testing was done.
The rustyfarian-power pilot (2026-11-29) moved `list`, the RAM disk recipes and the board build, flash and monitor recipes to the CLI; the tool now needs to reach hosts without a checkout of this repo.
Three kinds of host must install it: maintainer Macs (aarch64-apple-darwin), consumer CI runners (x86_64 Linux) and the bench host (aarch64 Linux).
The family already pins tools by git tag: consumers run rustyfarian-bench as `uvx --from git+https://…@vX.Y.Z`, and rustyfarian-ci's `scripts/release.sh` cuts an immutable `vX.Y.Z` plus a moving major tag.

## Decision
- The repo is public at `github.com/datenkollektiv/rustyfarian-cli`; its public history starts from one squashed commit of the tree at publication.
- Releases are cut with `rustyfarian-ci/scripts/release.sh`: `vX.Y.Z` plus the moving `v0`, starting at `v0.1.0`.
- Every host installs a pinned release with `cargo install --git https://github.com/datenkollektiv/rustyfarian-cli --tag vX.Y.Z --locked`.
- `just install` stays for development from a local checkout.
- `publish = false` stays: no crates.io (ADR-001, ADR-002).
- Stage 2, decided later in its own ADR: prebuilt binaries for x86_64 Linux, aarch64 Linux and aarch64 macOS from a reusable rustyfarian-ci workflow, once `cargo install` times on the bench host and in CI are measured.

## Consequences
- A consumer pins a tag in its justfile and docs, the same way it pins rustyfarian-bench.
- Every host needs a Rust toolchain and compiles the CLI once per version until stage 2.
- A consumer's CI job that calls the CLI pays that compile time unless it caches the install.
- The public tree must hold nothing private: the vendored `.devcontainer/` is untracked, as in the sibling repos.
- The commits from before publication stay in a local bundle, not on GitHub.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| Release binaries now | No toolchain or compile on hosts | A release workflow for three targets before the need is measured | Stage 2, once compile times justify it |
| crates.io | `cargo install`/`binstall` without a URL | Permanent publishes; the public API becomes a semver promise | Overkill for a family tool |
| Homebrew tap | `brew install` on Macs | A tap repo and formula updates; Macs only | Covers one of three host kinds |
| Private repo | Nothing public | Every host and CI job needs credentials to install | Siblings are public; credentials everywhere cost more |

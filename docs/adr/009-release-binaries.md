# ADR-009: Release binaries from native runners

## Status
Proposed; decides ADR-006 stage 2 and drops its measure-first condition

## Context
ADR-006 installs every host with `cargo install --git … --tag vX.Y.Z --locked` and defers prebuilt binaries to a stage 2 once install times are measured.
The measurement is skipped: every host compiling the CLI from source is a known cost, and a consumer's CI job pays it on every uncached run.
Three host kinds need the binary: maintainer Macs (aarch64 macOS), consumer CI runners (x86_64 Linux) and the bench host (aarch64 Linux, 64-bit Raspberry Pi OS).
The crate links no system library: HTTP runs on `ureq` with rustls, and the only native code is `ring`, which needs a C compiler for the target.
GitHub offers free native runners for all three targets on public repos (`macos-14`, `ubuntu-latest`, `ubuntu-24.04-arm`).
Raspberry Pi OS bookworm ships glibc 2.36; a binary linked against `ubuntu-24.04`'s glibc 2.39 does not start there.
`rustyfarian-ci/scripts/release.sh` pushes an immutable `vX.Y.Z` tag and moves `vX`; it creates no GitHub Release.

## Decision
- **Targets:**
  - `aarch64-apple-darwin`;
  - `x86_64-unknown-linux-musl`;
  - `aarch64-unknown-linux-musl`.
  Linux builds are static musl binaries, so no host's glibc version matters.
- **Build:** one matrix job per target, each on its native runner; no cross-compilation, no `cross`, no `cargo-zigbuild`.
  The Linux jobs install `musl-tools` for `ring`.
- **Workflow:** a reusable `release-binaries.yml` in rustyfarian-ci, called by a thin `release.yml` here, as the host checks are.
  It triggers on a pushed `v<major>.<minor>.<patch>` tag only, never on the moving `vX` tag.
  It fails before building when the tag does not match the `Cargo.toml` version.
- **Assets:** per target, `rustyfarian-cli-vX.Y.Z-<target>.tar.gz` holding the binary, the licence files and the README, plus a `.sha256` file.
  The workflow creates the GitHub Release for the tag and attaches the assets.
  Each archive gets a build-provenance attestation (`actions/attest-build-provenance`), checkable with `gh attestation verify`.
- **Install:** a family install script in rustyfarian-ci, next to `release.sh`, called from consumer just recipes with a pinned tag.
  It maps `uname -s`/`uname -m` to the target, downloads the archive and its checksum, refuses on a mismatch and installs into `~/.local/bin`.
  The asset names also follow the `cargo-binstall` convention, so binstall works without extra metadata.
- **macOS:** no Developer ID signing and no notarization.
  The linker's ad-hoc signature suffices for arm64, and `curl`/`gh` downloads carry no quarantine flag.
- **Unchanged from ADR-006:** `cargo install --git … --tag vX.Y.Z --locked` stays a supported fallback, `just install` stays for development, `publish = false` stays.

## Consequences
- CI jobs and the bench host install a pinned version in seconds, without a Rust toolchain.
- A release takes one tag push and a workflow run of a few minutes; a failed build leaves a tag without (complete) assets, fixed by re-running the workflow, not by re-tagging.
- rustyfarian-ci gains a workflow and an install script, released and pinned like its other reusable parts.
- A browser download on a Mac is quarantined and blocked by Gatekeeper; the documented paths are the install script, `gh release download` and `cargo binstall`.
- Intel Macs and 32-bit Raspberry Pi OS (`armv7-unknown-linux-musleabihf`) are not served; adding one is a new matrix row.
- musl's allocator is slower than glibc's; immaterial for a CLI that spends its time on I/O and subprocesses.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| dist (formerly cargo-dist) | Generated workflow, installers, Homebrew formula | Owns and regenerates its own `release.yml` and the Release; not a thin rustyfarian-ci caller | Clashes with the family workflow and `release.sh` |
| `cross` or `cargo-zigbuild` from one Linux runner | One runner, any target | Docker or Zig toolchain to maintain; macOS still needs its own runner | Native runners now cover every target for free |
| glibc builds (`*-linux-gnu`) | Default target, faster allocator | Bound to the build runner's glibc; fails on Pi OS bookworm | musl removes the glibc question |
| zigbuild with pinned glibc (`…-gnu.2.31`) | glibc binary that runs on older distros | Adds Zig; the floor must track the oldest host | musl is simpler and fully static |
| Developer ID signing and notarization | No Gatekeeper prompt for browser downloads | Paid Apple account, secrets in CI | No supported install path needs it |
| Homebrew tap | `brew install` on Macs | Tap repo and formula updates; Macs only | Rejected in ADR-006; the install script covers Macs |
| Keep `cargo install --git` only (ADR-006) | Nothing new to maintain | Toolchain and compile on every host and uncached CI job | The cost this ADR removes |

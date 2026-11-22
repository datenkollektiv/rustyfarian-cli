# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-11-30

First public release: install with `cargo install --git https://github.com/datenkollektiv/rustyfarian-cli --tag v0.1.0 --locked` (ADR-006).

### Added
- Family CI: the four host workflows, Dependabot and the `ci-*` recipes
- `fleet devices --json` and `fleet bundles [--json] [--deleted]`
- `fleet bundles push` and `fleet bundles delete`
- `fleet targets create`, `fleet targets rotate` and `fleet assign`
- Crate skeleton with clap subcommands
- `host target` subcommand
- `host ramdisk attach`, `detach`, `prune` and `mounted` subcommands
- `board info` subcommand
- `board device-id` subcommand
- `board flash` subcommand
- `fleet bundle` and `fleet next-version` subcommands
- `fleet devices` subcommand with `--watch`
- Fleet trust for a private root from `FLEET_ROOT_CERT`
- `board flash` for ESP32-S3 and free binary names
- `board monitor` subcommand
- `bench.toml`, `bench.local.toml` and scenario loader as a library module (no subcommand yet)
- `list` subcommand with a top-level `--repo`, byte-identical to the Python client
- `board build` subcommand: the `board flash` build without flashing
- `board flash` and `board build`: `--release`, `--build-std` and automatic `required-features`
- `board monitor --interactive`
- `board save-image` writes the merged flash image of a build without opening a port
- `submit` builds here and uploads the image and scenario to the bench host's `serve`, with `--wait` for the verdict; https trusts exactly the CA in `RUSTYFARIAN_BENCH_CA` (ADR-010)
- `just msrv` builds and tests on the `rust-version` from `Cargo.toml`

### Changed
- Every fleet command speaks TLS 1.3 only, trusts exactly the one root in `FLEET_ROOT_CERT` (now mandatory) and refuses `http://` (ADR-007)
- Fleet passwords shorter than 16 bytes are refused before any connection
- Rust 1.88 is the minimum supported version
- `board flash` passes `--chip` to espflash, so a board of another chip is refused
- `board flash` and `board build` add the Xtensa gcc to cargo's PATH for esp32/s3 when it is missing

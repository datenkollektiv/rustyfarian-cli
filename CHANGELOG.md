# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.3.1] - 2026-12-27

### Added
- `fleet targets create|rotate --gopass <path>`: puts the device token into gopass only, through `gopass insert -f` on stdin with a cleared environment, and prints one `ok` line, so a pipe works; the path must end in the device id, a bad path, a missing `gopass` or (for create) an existing entry is refused with exit 2 before any server call, and a token the server issued but gopass could not store exits 5 with a recovery command (ADR-015 amendment)

## [0.3.0] - 2026-12-22

### Added
- `fleet rollouts list|show|start|pause|resume`: staged rollouts of the standard hawkBit Management API, with the full stock state set, a `halted:` line in `show`, a confirmed `start` and `resume` (which names the group the server will release, or the running groups it continues), and a `pause` that exits 0 when it loses a race with a halt (ADR-008)
- `fleet rollouts create`: one bundle over ordered device groups, after checking the bundle, every device and its chip, and that the name is free; prints each group's halt rule in words, refuses a device with an open action and a filter over the backend's 1024 bytes, reuses or creates the bundle's distribution set and leaves the rollout unstarted (ADR-008)
- `fleet rollouts create --canary-success-action`: the first group's own action (for example pause after the canary, nextgroup after the waves); a pause on the last group, a one-group rollout included, is a usage error (exit 2) since `resume` could not finish it
- `fleet cancel`: cancels one open action of a device after confirming `<device>:<action>`; an action already cancelling exits 0, one already finished exits 1, and a 405 is read again to tell which
- `board erase-parts`: erases one partition by label from the partition table with `espflash erase-region` on the offset and size read once from the table (so the file cannot change between check and erase; blank, `K`/`M`-suffixed, zero, unaligned and beyond-32-bit rows are refused), on a strictly chosen port, with an optional offset and size guard and `--dry-run`
- `portal open`: joins a device's setup access point by SSID suffix or `--ssid` with `networksetup` or `nmcli`, then waits for its portal
- `portal submit`: fills the setup portal's form from flags, `PORTAL_*` variables and the form's prefill, posts it and maps the answer to exit codes 0, 1 and 3
- Portal secrets from env or a no-echo prompt only, and plain http only to a private, link-local or loopback IPv4 literal (ADR-013)
- `portal psk`: generates a board's setup-portal password, keeps it in a sops-encrypted store keyed by the board's MAC and writes the `portal_psk` sector with espflash, with a read-back, a reconcile step for an interrupted run and `--dry-run`; it refuses a store directory that is not yours or is group- or world-writable, and a partition row that is unaligned or out of range (ADR-014)

### Fixed
- `wave check --release` now fails W11 when the declared wave is a draft, also when every wave is a draft

## [0.2.0] - 2026-12-10

### Added
- `detect`: probes every candidate port as the Python client does; `detect <TARGET>` picks a bench board by chip, pinned MAC or USB VID:PID and prints its port
- `serialport` dependency under an MPL-2.0 licence exception (ADR-011)
- `wave check`: checks a repo's requirements and pins against its declared wave (W01–W04, W06–W11), ported from `rustyfarian-ci/scripts/wave-check.py` (ADR-012)
- `wave canary`: resolves the published family crates together and reports copies off the wave (W13)
- `semver` dependency for requirement parsing (ADR-012)
- `fleet actions`: a device's actions as a table or JSON, and one action's status history with `--action`
- Bench scenarios: the hub step keys `power`, `power_off_s`, `data` and `current`, with the Python client's checks
- `just update-dep`: bumps one dependency in `Cargo.lock` only

### Fixed
- `wave check` exits 2 when `--repo` is not a directory, instead of passing with nothing checked
- `wave canary` fails W13 when cargo does not use a `--patch` checkout (a pre-release, or a crate outside the graph), instead of passing without it
- `wave canary` fails W13 when a `--patch` crate resolves from another checkout (for example through a `[patch]` in a `.cargo/config.toml`); it compares `cargo metadata`'s `manifest_path` with the requested path
- `wave canary` fails W13 when a family or one-copy crate resolves from a local path or a git source without `--patch`
- `wave canary --keep DIR` works inside a Cargo workspace: the scratch crate is its own workspace root
- `wave canary` refuses the same crate given twice with `--patch`
- `serde` 1.0.230 in `Cargo.lock`, off the yanked 1.0.229

### Security
- `serde_json` 1.0.157 in `Cargo.lock` (RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659)

## [0.1.0] - 2026-11-30

First public release: install with `cargo install --git https://github.com/datenkollektiv/rustyfarian-cli --tag v0.1.0 --locked` (ADR-006).

### Added
- `list`: bench scenarios from `bench.toml` and `bench.local.toml`, with output identical to the Python client
- `board`: `info`, `device-id`, `build`, `flash`, `save-image` and `monitor` (with `--interactive`)
- `board build` and `board flash`: ESP32-S3 support, `--release`, `--build-std` and automatic `required-features`
- `submit`: builds locally, uploads to the bench host's `serve` and returns the verdict with `--wait` (ADR-010)
- `host`: `target` and `ramdisk attach`, `detach`, `prune` and `mounted`
- `fleet`: `devices` (`--watch`, `--json`), `bundle`, `bundles` (`push`, `delete`), `next-version`, `targets create` and `rotate`, and `assign`
- Family CI with four host workflows, Dependabot and `just msrv`

### Changed
- Fleet commands use TLS 1.3 only, trust exactly the root in the now-required `FLEET_ROOT_CERT` and refuse `http://` (ADR-007)
- Fleet passwords shorter than 16 bytes are refused before connecting
- `board flash` passes `--chip` to espflash, so it refuses a board with a different chip
- `board build` and `board flash` add the Xtensa gcc to PATH for ESP32 and ESP32-S3 when it is missing
- The minimum supported Rust version is 1.88

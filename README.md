# Rustyfarian CLI

<p align="center">
  <img src="docs/steampunk-meets-future-in-tool-workshop.png"
       alt="Quartermaster — one command for the family's tools. A brass quill typewriter punches paper tape into a glowing tube, while a holographic glove points at floating panes to flash an ESP32."
       width="720">
</p>

[![CI](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/rust.yml/badge.svg)](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/rust.yml)
[![License](https://img.shields.io/badge/license-MIT%2FApache--2.0-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org)
[![cargo fmt](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/fmt.yml/badge.svg)](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/fmt.yml)
[![cargo clippy](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/clippy.yml/badge.svg)](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/clippy.yml)
[![cargo audit](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/audit.yml/badge.svg)](https://github.com/datenkollektiv/rustyfarian-cli/actions/workflows/audit.yml)

One versioned Rust command for the rustyfarian family's bench and host tooling: list bench scenarios, build, flash and monitor boards, and manage the build RAM disk and fleet releases, replacing the Python bench client and the glue scripts each repo used to copy.

> **Note:** Large parts of this project (and its documentation) were developed with the assistance of AI tools.
> All generated code has been reviewed and curated by the maintainer.

## Vision

> One versioned Rust command gives every rustyfarian repo the same safe bench and host tooling, so glue is fixed in one place and no consumer needs Python to run a bench check.

**We are building this for:** the rustyfarian maintainer and the five bench consumer repos.

**Long-term goals:**
- Replace the Python bench client (`list`, `detect`, `run`, `submit`) while keeping the `bench.toml`, `results.jsonl` and `serve` API contract.
- Never flash the wrong board: pick it by MAC, chip and USB VID:PID before any port is opened.
- Keep one copy of the family glue, called from a fixed set of family just recipes.

**Out of scope:** replacing just, the Pi-side `serve` and kiosk, bench host provisioning, convention checking (except the wave version gate, [ADR-012](docs/adr/012-wave-check.md)), and rewriting existing crates.

**Host RAM disk (macOS only):** `rustyfarian-cli host ramdisk attach|detach|prune [DAYS]|mounted` manages the `/Volumes/RustBuilds` build-cache RAM disk; on other systems the first three fail and `mounted` exits 1 silently.

*Full vision, success signals, and open questions: [VISION.md](./VISION.md)*

## Rustyfarian Philosophy

This project embodies the principle of **extracting testable pure logic from hardware-specific code** — a pattern common in application development but rare in embedded Rust.

- `bench_config`, the flash build plan and `paths::resolve` are pure logic, tested without a board.
- cargo and espflash stay subprocesses, replaced by fakes in the tests.

## Rustyfarian Family

`rustyfarian-cli` is one repo in the **rustyfarian** family — composable embedded-Rust libraries for battery-powered ESP32 field deployments (e.g. remote beehive monitoring over LoRaWAN).

```mermaid
graph TD
    app["rustyfarian-rgb-clock<br/>reference application"]
    net["rustyfarian-network<br/>Wi-Fi · MQTT · LoRa · ESP-NOW · OTA"]
    leds["rustyfarian-ws2812<br/>WS2812 / NeoPixel effects"]
    pwr["rustyfarian-power<br/>battery · deep sleep · rail gating"]
    periph["rustyfarian-peripherals<br/>pins · debounce · encoders · buttons · tones"]
    app --> leds
    app --> net
    app -.-> pwr
    app -.-> periph
    net --> leds
    net -.->|PowerRailGate| pwr
```

Solid edge: depends on it today.
Dotted edge: a natural fit, not adopted yet.

| Repo                                                                             | Role                                                    |
|:---------------------------------------------------------------------------------|:--------------------------------------------------------|
| [rustyfarian-ws2812](https://github.com/datenkollektiv/rustyfarian-ws2812)       | WS2812 / NeoPixel LED effects and drivers               |
| [rustyfarian-network](https://github.com/datenkollektiv/rustyfarian-network)     | Wi-Fi, MQTT, LoRa, ESP-NOW, OTA                         |
| [rustyfarian-peripherals](https://github.com/datenkollektiv/rustyfarian-peripherals) | Pins, debounce, encoders, buttons, tones            |
| [rustyfarian-power](https://github.com/datenkollektiv/rustyfarian-power)         | Battery monitoring, deep sleep, power rail gating       |
| [rustyfarian-rgb-clock](https://github.com/datenkollektiv/rustyfarian-rgb-clock) | Reference application tying the libraries together      |

`rustyfarian-cli` is the host-side tooling the family's justfiles call.

## Installation

Install a tagged release (needs a Rust toolchain; see [ADR-006](docs/adr/006-public-repo-tagged-installs.md)):

```bash
cargo install --git https://github.com/datenkollektiv/rustyfarian-cli --tag v0.1.0 --locked
```

From a local checkout, `just install` installs the working tree into `~/.cargo/bin`.

## Detect a board

`detect` probes every candidate serial port with `espflash board-info` and prints port, chip and MAC, as the Python client does; probing resets each attached ESP.
`detect <TARGET> [--port P] [--detect-timeout SECONDS] [--unique-board]` picks the board of a bench target by chip, by the `mac` pinned in `bench.local.toml`, or by `usb_id`/`usb_serial`, waits for it, and prints only its port, e.g. `port=$(rustyfarian-cli detect s3)`.
It refuses several matching boards, and an explicit `--port` whose USB identity differs from the board's `usb_id`.
Exit codes: 0 found, 1 no board, an ambiguous match or espflash missing, 2 bad config or usage.

## Remote bench

`board save-image` and `submit` put a board on a remote bench host.
`board save-image <NAME> [FEATURES] --output <FILE>` builds as `board flash` does and writes a merged image with `espflash save-image --merge`.
It never opens a serial port, and a failed run keeps the previous `<FILE>`.
`submit <BOARD> <EXAMPLE> [--bench URL] [--check CHECK] [--image PATH] [--no-build] [--wait]` uploads the image and the scenario to the bench host's `serve` API.
The build and the `image` command come from `bench.toml`; `--image` skips both.

| Variable | Meaning |
|:---------|:--------|
| `RUSTYFARIAN_BENCH_URL` | Base URL when `--bench` is not given; an empty value counts as unset |
| `RUSTYFARIAN_BENCH_TOKEN` | Bearer token, printable ASCII; sent over plain `http://` only to loopback; never printed |
| `RUSTYFARIAN_BENCH_CA` | PEM file with the one CA that signed the bench host's certificate; required for `https://` |

Exit codes of `submit`:

| Code | Meaning |
|-----:|:--------|
| 0 | Submitted; with `--wait`, the verdict is `pass` |
| 1 | A build or image command failed; with `--wait`, any other verdict |
| 2 | Bad config, a scenario the bench cannot run, or the bench refused or was unreachable |
| 3 | With `--wait`: the verdict is `unverified` or `incomplete` |
| 130 | Stopped with Ctrl-C; a job already submitted keeps running on the bench host |

Trust follows [ADR-010](docs/adr/010-bench-client-transport.md): `https://` trusts exactly the certificate in `RUSTYFARIAN_BENCH_CA`, never the OS store or public roots.
Text from the bench host is shown with control characters as `?`; the job log drops ANSI colour and cursor sequences and keeps newlines and tabs.

## Wave check

A wave is the set of stack, family and tool versions every rustyfarian repo agrees on; the rules are `conventions/wave.md` in rustyfarian-ci, and the versions are its `conventions/waves/<name>.toml`.
`wave check [--repo DIR] [--waves DIR] [--wave NAME] [--release]` compares a repo's requirements, lockfile and pins with the wave it declares.
It reads files only: no cargo, no network, and it writes nothing.
`wave canary [--waves DIR] [--wave NAME] [--patch CRATE=PATH]... [--keep DIR]` resolves the latest published family crates together in a scratch crate, with every feature on; when a crate resolves twice, it names who required each copy off the wave. It needs cargo and the network, and keeps its scratch crate; `--keep DIR` refuses a non-empty directory that is not an earlier scratch crate.
The wave files come from `--waves`, else from `$RUSTYFARIAN_CI/conventions/waves`.

Each finding is one line, `<ID> <fail|warn> <file>:<line>: <text>`; under `GITHUB_ACTIONS=true` it is also an `::error` or `::warning` annotation.
Exit codes: 0 no failing finding, 1 a failing finding or a runtime error, 2 usage, no wave files or an unreadable wave file.

## Development

```bash
just verify       # format check, clippy, tests: the read-only gate
just pre-commit   # format, then verify
just build        # build the binary
just install      # install the working tree for the current user
just act          # run the CI jobs locally (Docker + act)
```

[AGENTS.md](AGENTS.md) is the guide for contributors and AI tools.

## License

Licensed under either of

- [Apache License, Version 2.0](LICENSE-APACHE)
- [MIT License](LICENSE-MIT)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

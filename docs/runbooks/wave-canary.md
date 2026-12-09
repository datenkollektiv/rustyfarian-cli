# Runbook: run the wave canary

Resolve the latest published family crates together and see whether one wave holds them (W13).
Rules: `rustyfarian-ci/conventions/wave.md`, "The Canary"; decisions: [ADR-012](../adr/012-wave-check.md).

First real run: 2026-12-03, against the draft wave `2026-12`; its output is the example below.

## When

- A wave file under `rustyfarian-ci/conventions/waves/` changed.
- Before publishing a family crate, with that crate patched in.
- A scheduled canary in rustyfarian-ci went red and needs a local look.

## You need

- A checkout of rustyfarian-ci next to this repo (`../rustyfarian-ci`).
- `cargo` on `PATH` and network access to crates.io; the first run downloads every family crate.
- The CLI: `just build` here (binary `target/debug/rustyfarian-cli`), or an installed `rustyfarian-cli` (`just install`).

## Run

From this repo's root:

```bash
just build
target/debug/rustyfarian-cli wave canary \
  --waves ../rustyfarian-ci/conventions/waves \
  --wave 2026-12 \
  --keep tmp/wave-canary
```

- `--waves` may be dropped when `RUSTYFARIAN_CI` points at the rustyfarian-ci checkout.
- Without `--wave` the current wave is used: the newest that is not a draft.
- `--keep DIR` puts the scratch crate and its `Cargo.lock` in DIR; without it they go to a temporary directory, which the title names.
- DIR may be new, empty or an earlier scratch crate; any other non-empty directory is refused.
- This repo has no `.cargo/config.toml`, so `tmp/wave-canary` is a neutral place; a DIR inside another repo picks up that repo's cargo config.

## Read the result

The run of 2026-12-03:

```
wave canary: 2026-12, 18 family crates, lockfile in tmp/wave-canary
  W13 fail bunting: 2 copies: 0.7.0, 0.9.0; off the wave: 0.7.0 (required by rustyfarian-esp-hal-ws2812 0.7.0)
  W13 fail embassy-net: resolved 0.8.0, wave has "=0.9.1"
  W13 fail juggler: 2 copies: 0.7.0, 0.8.0; off the wave: 0.7.0 (required by thaumatrope 0.2.0)
  W13 fail pennant: 2 copies: 0.7.0, 0.9.0; off the wave: 0.7.0 (required by rustyfarian-esp-hal-network 0.8.0, rustyfarian-esp-hal-ws2812 0.7.0, rustyfarian-esp-idf-network 0.8.0)
  W13 fail rustyfarian-esp-hal-ws2812: 2 copies: 0.7.0, 0.9.0; off the wave: 0.7.0 (required by rustyfarian-esp-hal-network 0.8.0)
  W13 fail stoker: 2 copies: 0.3.0, 0.4.0; off the wave: 0.3.0 (required by thaumatrope 0.2.0)
  6 failed, 0 warnings
```

The title names the scratch directory as it was given to `--keep`.

| Line | Meaning | Next step |
|:-----|:--------|:----------|
| `<n> copies: …; off the wave: … (required by …)` | A one-copy crate resolved more than once | Release the crate named after "required by" with the wave's requirement |
| `resolved <version>, wave has "<req>"` | One copy, outside the wave | Find the requirer with `cargo tree -i <crate>` in the scratch directory; the canary names none here |
| `not in the resolved graph` | A `[family]` crate is not published, or misspelt in the wave file | Publish it, or fix the wave file |
| `the family does not resolve at all:` and cargo's message | No version set satisfies every crate | Read cargo's message; often an exact pin that two crates set differently |
| `cargo metadata failed:` | The first resolve worked, reading the features did not | Read cargo's message; re-run |

Exit codes: 0 no failing finding, 1 a failing finding or a runtime error (`error: …` on stderr), 2 usage or an unusable wave file.

A red canary between two ranks of a wave being rolled out is expected; on a closed wave it is a bug in the last release.
For `2026-12` a red result is expected until rustyfarian-network and rustyfarian-knob are released on the wave: the published `rustyfarian-esp-hal-network` and `rustyfarian-esp-idf-network` 0.8.0 require `pennant` 0.7, and `thaumatrope` 0.2.0 requires `juggler` 0.7 and `stoker` 0.3.

## Before publishing a crate

Resolve the family as it will be after the release:

```bash
target/debug/rustyfarian-cli wave canary \
  --waves ../rustyfarian-ci/conventions/waves \
  --patch pennant=../rustyfarian-ws2812/crates/pennant \
  --keep tmp/wave-canary
```

- `--patch CRATE=PATH` may be repeated; PATH is the crate's own directory, the one holding its `Cargo.toml`.
- A stale requirement in the patched crate fails here, before `cargo publish`.
- A patch cargo does not use fails W13 naming the crate and the path; the usual cause is a pre-release version in the checkout, which `"*"` does not select, so release-version it first.
- The same crate cannot be given twice.
- With `--patch`, cargo metadata then checks that the package cargo took is the checkout at PATH; a `[patch]` in a `.cargo/config.toml` above the scratch directory that wins over it fails W13 naming both directories.
- A patched checkout that pulls another family crate through its own path dependency fails W13 until that crate is patched too with `--patch CRATE=PATH`.

## Compare with the prototype

While `rustyfarian-ci/scripts/wave-check.py` still exists:

```bash
RUSTYFARIAN_CI=../rustyfarian-ci python3 ../rustyfarian-ci/scripts/wave-check.py canary \
  --wave 2026-12 --keep tmp/wave-canary-proto
```

Known differences are listed in [the feature doc](../features/wave-check-v1.md); the visible ones are the indented lines of cargo's message and a locked version with build metadata (`1.2.3+x`) no longer counting as off the wave.

## Inspect and clean up

- `tmp/wave-canary/Cargo.toml` is the scratch manifest of the second resolve: every family crate at `"*"` with every feature on.
- `tmp/wave-canary/Cargo.lock` is the resolved graph; `cargo tree --manifest-path tmp/wave-canary/Cargo.toml -i <crate>` shows who pulls a crate in.
- The scratch directory is never deleted by the tool; remove `tmp/wave-canary` when done.

## If it goes wrong

| Symptom | Cause | Fix |
|:--------|:------|:----|
| `error: no waves directory: …` or `no wave files in …` (exit 2) | Neither `--waves` nor `RUSTYFARIAN_CI` names a directory with wave files | Pass `--waves ../rustyfarian-ci/conventions/waves` |
| `error: … unsupported requirement …` (exit 2) | The wave in use holds a requirement that is not caret or full exact | Fix the wave file in rustyfarian-ci |
| `error: wave '…' has no file in …` | `--wave` names no file | Check the name against the waves directory |
| `error: --keep … is not empty and is not an earlier wave-canary scratch crate` | DIR holds something else | Choose another DIR |
| `error: failed to run cargo` | `cargo` is not on `PATH` | Install the toolchain (`just setup rust`) |
| `the family does not resolve at all:` with a network error | No access to crates.io | Re-run with network access |

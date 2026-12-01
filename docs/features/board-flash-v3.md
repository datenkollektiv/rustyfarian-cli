---
gate: hardware
gate-note: an S3 idf flash and the `--chip` refusal against a board of another chip
desk-work: none
---

# Feature: board flash and board build v3

`rustyfarian-cli board flash|build <NAME> [FEATURES] [flags]`, run from the consumer's workspace root or a standalone package.
Replaces the consumers' `flash.sh`, `flash-idf.sh`, `flash-hal.sh` and `lib.sh`.
Standalone since 2026-12-01: v1 (midway, 2026-11-28) and v2 (S3, standalone packages, 2026-11-29) are folded in and archived in `archive/`.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| No config file: derive, or take a flag (user decision) | The scripts' per-project tables are the drift problem | A `flash.toml` |
| Both stacks: `idf_*` (release) and `hal_*` (debug unless `--release`) | One recipe line for every demo | IDF first |
| Stack from the name prefix, chip from the second `_` token | The name carries both | A name-to-chip table |
| `--stack idf\|hal` replaces the prefix; the chip is then `--chip`, else the second token, else an error | Binary names are the consumer's choice (v2) | Renaming the consumer's binary |
| One chip table: c3, c6, esp32, s3 (MCU, IDF target, HAL target); S3 image chip id 9 | Only these chips are in use; id checked in `esp_app_format.h` | Per-project tables |
| Package and bin/example kind from `cargo metadata --no-deps`; none or several matches is an error | Ambiguity must never pick silently | First match wins |
| `serde_json` only, parsing in a pure function | Four fields; no derive needed | `serde` derive; `jq` |
| IDF: `cargo +esp build --release`, env `MCU` and `ESP_IDF_SYS_ROOT_CRATE` | As `flash-idf.sh`; debug builds do not fit the OTA slot | Debug |
| HAL: always `--no-default-features`, features `<chip>,rt,unstable[,FEATURES]` | FEATURES carries per-binary extras | Per-binary table |
| An example's `required-features` are added from `cargo metadata` | Cargo refuses such examples otherwise | Passing them in every recipe |
| Feature order: implied hal set, the user's, then missing required | Complete sets stay byte-identical to v2 | Required first |
| `--no-default-features` (IDF) only when given | The `ota-ddi-lab` rule belongs to the recipe | Hardcoding the flavour |
| `--target-dir` (single flag); the recipe picks by prefix | Keeps the recipe a one-liner | Two target-dir flags |
| `--build-std <CRATES>` passes `-Zbuild-std=<CRATES>` | Overrides a `[unstable] build-std` that cannot build `*-none-elf` | Detecting the override |
| IDF bootloader: the single `esp-idf-sys-*` one; none warns; several is an error naming `--bootloader` | Never guess between builds | Taking the newest |
| `--bootloader <FILE>` must exist and is used as is, for either stack (user decision) | The flashed file is never a guess | Filtering by ESP-IDF version |
| HAL never passes a bootloader unless given; no `--ignore-app-descriptor` on either stack | espflash's bundled bootloader matches esp-hal; see Evidence | Passing it as the scripts did |
| Partition table: flag, else `./partitions.csv` (IDF) or the package's (HAL), else none | Same files the scripts used | Requiring one |
| Port: `--port`, else `ESPFLASH_PORT`, else the single USB serial port | Same rule as every `board` command | The scripts' `PORT` env var |
| `espflash flash` always gets `--chip <mcu>` | A wrong board fails instead of being flashed | Opt-in `--chip` |
| Xtensa gcc found under `~/.rustup/…` or `~/.espressif/…` for esp32/s3, added to cargo's PATH only | Same search as the family scripts | Requiring `. ~/export-esp.sh` |
| `board build`: same NAME, FEATURES and build flags, then stops; one shared builder | Bench build step and CI link without a board; no drift | `--no-flash` |
| Never opens a monitor | Family rule J17; use `board monitor` | `--monitor` |
| cargo and espflash stay subprocesses; exit codes propagated | A failing child is data | Linking espflash |
| No exact-features mode, no `esp32s3` alias, no `NAME--VARIANT` | No example needs them | Adding them now |

## Constraints
- `cargo metadata`, `target/{idf,hal}` and `partitions.csv` are relative to the cwd.
- FEATURES is one positional, comma- or space-separated, normalised to commas; empty means none.
- ELF: `<DIR>/<T>/<release|debug>/[examples/]<NAME>`; missing after a successful build is an error.
- Name, chip, `--partition-table` and `--bootloader` are checked before the build; the found bootloader after it; nothing is flashed on error.
- Progress lines go to stdout; the missing-bootloader warning and port notes go to stderr.
- The Xtensa search runs only when `xtensa-esp32-elf-gcc` is not on PATH, and prints the directory it adds or a hint.
- `+esp` is used for idf only; a failing Xtensa hal build prints a hint about the esp toolchain.
- Board safety is the chip check only; MAC and USB VID:PID resolution waits for `detect-v1.md`.
- A package outside a root workspace works from inside the package with `--target-dir target`.
  - The CLI sets `MCU` and `ESP_IDF_SYS_ROOT_CRATE` in the environment; cargo's `[env]` does not override a set variable unless `force = true`.
  - `--target`, `--target-dir` and `+esp` win over `[build]` and a toolchain file (verified 2026-11-29 with cargo 1.100).

Exit codes: `0` built or flashed; `N` cargo's or espflash's own code; `1` CLI errors (unknown stack, undeterminable chip, unknown or ambiguous target, missing file, missing ELF, several bootloaders, cargo or espflash missing or killed); `2` usage error.

## Differences from the scripts
- Any binary in the workspace works without editing a table.
- The IDF `partitions.csv` is optional with a warning; `hal_*` accepts FEATURES.
- `ota-ddi-lab` no longer implies `--no-default-features`; the recipe adds it.
- The `PORT` and `IDF_FEATURES` env vars are gone; errors are prefixed `error:`.
- `ESPFLASH_SKIP_UPDATE_CHECK=true` is set; the chip token is case-insensitive; a bin and an example of the same name are refused as ambiguous.
- A non-UTF-8 `--target-dir` is refused; an unreadable build directory is an error.

## Consumer recipe (midway justfile, example)
```just
flash example features="":
    rustyfarian-cli board flash {{ example }} "{{ features }}" \
        --target-dir {{ if example =~ '^idf_' { idf_dir } else { hal_dir } }} \
        {{ if features =~ '(^|[ ,])ota-ddi-lab([ ,]|$)' { '--no-default-features' } else { '' } }}
```

## Evidence (espflash 4.6.0)
- `espflash save-image` built power's idf C3, S3 and ESP32 images without `--ignore-app-descriptor`; both stacks' ELFs contain `esp_app_desc`.
- esp-idf-sys tracks only `ESP_IDF_SYS_ROOT_CRATE`, so CLI and scripts share one bootloader per target.
- S3, standalone package: two `esp-idf-sys-*` bootloaders of the same ESP-IDF version stopped the flash; `--bootloader` flashed and booted (2026-11-29).
- C3 (DevKitM-1, CP210x): idf and hal (`--release --build-std core,alloc`) flashed and booted; retention `load=ok` across deep-sleep wakes (2026-11-29).
- Real `board build` in power: idf C3/S3, hal C3/S3 with `--release --build-std core,alloc`, and builds without Xtensa gcc on PATH all passed.
- Not run on hardware: `--stack hal` on an S3, `fleet bundle` with an S3 name, S3/ESP32/C6 flashes, the `--chip` refusal.

## Open Questions
- [ ] Derive the bootloader from the build that just ran; lead: `cargo build --message-format=json` reports the `esp-idf-sys` build script's `out_dir`.
- [ ] `board info` with two USB serial ports and no terminal ends in an espflash error (it tries to ask which port); found by a consumer.
- [ ] Does `--ignore-app-descriptor` disable espflash's chip check on `flash`? It no longer matters here.
- [ ] MAC and USB VID:PID board safety for `board flash` once `detect-v1.md` lands.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated
- [ ] Hardware pass: S3 idf flash and the `--chip` refusal

## Session Log
- 2026-11-28 — v1 implemented from midway's `flash*.sh`/`lib.sh`, sharing port selection with `board info`
- 2026-11-29 — v2: S3, `--stack`, `--bootloader`; flashed on hardware from a standalone package
- 2026-11-29 — v3 designed and implemented: `board build`, required-features, `--release`, `--build-std`, `--chip`, Xtensa PATH
- 2026-11-30 — C3 hardware results from power recorded
- 2026-12-01 — v1 and v2 folded in; both archived

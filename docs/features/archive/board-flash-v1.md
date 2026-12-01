---
gate: none
desk-work: available
---

# Feature: board flash subcommand v1

Replaces the `just flash` recipe (`flash.sh`, `flash-idf.sh`, `flash-hal.sh`, `lib.sh`) in the midway consumer with `rustyfarian-cli board flash <NAME> [FEATURES] [flags]`, run from the consumer's workspace root.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| No config file: derive, or take a flag (user decision) | The scripts' per-project tables are the drift problem; a config file would move it | A `flash.toml` mapping names to packages |
| Cover both stacks, `idf_*` and `hal_*` (user decision) | One recipe line for every demo | IDF first, HAL later |
| Stack from the name prefix, chip from the second `_` token, `--chip c3\|c6\|esp32` overrides | The name already carries both; the override covers names like `idf_b3f_button` | A name-to-chip table |
| One chip table (c3, c6, esp32) to MCU, IDF target and HAL target | Only these chips are in use | Per-project tables |
| Package and bin/example kind from `cargo metadata --no-deps`; none or several matches is an error | Replaces the hardcoded package table in `lib.sh`; ambiguity must never pick silently | First match wins |
| `serde_json` only, parsing in a pure function | `cargo metadata` is JSON; no derive needed for four fields | `serde` derive structs, shelling out to `jq` |
| IDF: `cargo +esp build --release`, env `MCU` and `ESP_IDF_SYS_ROOT_CRATE` | As `flash-idf.sh`; debug builds do not fit the OTA slot | Debug |
| HAL: debug build, always `--no-default-features`, features `<chip>,rt,unstable[,FEATURES]` | As `flash-hal.sh`; FEATURES now carries the per-binary extras (`jtag-serial`, `embassy`) | Per-binary table |
| `--no-default-features` only when the flag is given (IDF); silently accepted for HAL | The `ota-ddi-lab` rule belongs to the consumer's recipe | Hardcoding the flavour name |
| `--target-dir` (single flag), the recipe picks by prefix | See the recipe below: a `just` conditional on the prefix keeps it a one-liner | `--idf-target-dir` / `--hal-target-dir` |
| IDF bootloader: the single `esp-idf-sys-*` one; none warns; several is an error before flashing | As `find_idf_bootloader`; never guess between builds | Taking the newest |
| HAL never passes a bootloader or `--ignore-app-descriptor` | espflash's bundled bootloader matches esp-hal ELFs; see `flash-hal.sh` | IDF-built bootloader |
| Partition table: flag, else `./partitions.csv` (IDF) or the package's `partitions.csv` (HAL), else none | Same files the scripts used | Requiring one |
| Port: `--port`, else the `board info` selection (`ESPFLASH_PORT`, single USB serial port, else espflash chooses) | Reuse; a flag is explicit | Reading the scripts' `PORT` env var |
| Never opens a monitor | Family rule J17; `espflash monitor` is a separate step | `--monitor` |
| espflash and cargo stay subprocesses; exit codes propagated | A failing child is data | Linking espflash |

## Constraints
- Run from the workspace root: `cargo metadata`, `target/{idf,hal}` and `partitions.csv` are relative to the cwd.
- FEATURES is one positional, comma- or space-separated, normalised to commas; empty or absent means none (`""` is accepted).
- ELF: `<DIR>/<T>/<release|debug>/[examples/]<NAME>`; missing after a successful build is an error.
- Order: name, chip and partition-table flag are checked before the build; the bootloader after it (nothing is flashed on error).
- Progress lines go to stdout as in the scripts; the missing-bootloader warning and port notes go to stderr.
- This command does not yet resolve the board by MAC, chip and USB VID:PID (the VISION.md board-safety rule); it flashes the port from `--port`, `ESPFLASH_PORT` or the single detected port, like the other `board` commands. That belongs to `detect`.
- Only c3, c6 and esp32; no xtensa toolchain PATH setup, no ramdisk detection, no erase or save-image.

Exit codes: `0` flashed; `N` cargo's or espflash's own non-zero code; `1` unknown stack prefix, undeterminable chip, unknown or ambiguous target, missing `--partition-table` file, missing ELF, several bootloaders, cargo or espflash missing or killed by a signal; `2` usage error (clap, incl. a bad `--chip` value).

## Differences from the scripts
- Package, kind and chip come from the name and `cargo metadata`, not `lib.sh`; any binary in the workspace works without editing a table.
- The IDF `partitions.csv` is optional, with a warning on stderr when it is missing (the script errored).
- `hal_*` accepts FEATURES (the script rejected them and used a per-binary table).
- `ota-ddi-lab` no longer implies `--no-default-features` inside the tool; the recipe adds it.
- The `PORT` env var is not read; use `--port` or `ESPFLASH_PORT`.
- The HAL partition table is `<manifest dir>/partitions.csv` from cargo's metadata rather than `crates/<pkg>/partitions.csv`, and is printed as an absolute path.
- Errors are prefixed `error:`; the `just` recipe's `IDF_FEATURES` env var is gone.
- `ESPFLASH_SKIP_UPDATE_CHECK=true` is set for `espflash flash`; the chip token is case-insensitive; a bin and an example of the same name in one package are refused as ambiguous.
- Progress lines differ slightly: features are echoed comma-normalised with the profile, and `hal_*` prints the same bootloader and partition-table block as `idf_*`.
- A non-UTF-8 `--target-dir` is refused, and an unreadable build directory is an error rather than "no bootloader".

## Consumer recipe (midway justfile, example)
```just
flash example features="":
    rustyfarian-cli board flash {{ example }} "{{ features }}" \
        --target-dir {{ if example =~ '^idf_' { idf_dir } else { hal_dir } }} \
        {{ if features =~ '(^|[ ,])ota-ddi-lab([ ,]|$)' { '--no-default-features' } else { '' } }}
```
`just run` keeps its `espflash monitor` second step.

## Open Questions
- [x] Distribution gate: lifted for the test phase by ADR-003 (`just install` from a local checkout); the release channel is decided after internal testing.
- [ ] Board-safety resolution (MAC, chip, VID:PID) once `detect` exists.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [ ] Documentation updated (consumer recipe unchanged)

## Session Log
- 2026-11-28 — Implemented from midway's `flash*.sh`/`lib.sh`, sharing port selection and the espflash helpers with `board info`; `--target-dir` kept as one flag

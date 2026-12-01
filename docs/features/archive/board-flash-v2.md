---
gate: none
desk-work: available
---

# Feature: board flash subcommand v2

Extends `board flash` (see `board-flash-v1.md`, which still holds for everything not named here) to an ESP32-S3 firmware whose binary name carries no stack prefix and which lives in a package outside a root workspace.
Asked for by a consumer on 2026-11-29.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `s3` joins the chip table: MCU `esp32s3`, targets `xtensa-esp32s3-espidf` and `xtensa-esp32s3-none-elf` | The consumer's board is an ESP32-S3 | A per-consumer table |
| `fleet bundle` shares the chip table; the S3 image chip id is 9 | Checked against `ESP_CHIP_ID_ESP32S3 = 0x0009` in ESP-IDF's `esp_app_format.h` | Taking the number from the request |
| `--stack idf\|hal` replaces the name prefix; with it the name is not parsed for a prefix | Binary names are the consumer's choice | Renaming the consumer's binary |
| With `--stack` the chip is `--chip`, else the second `_` token, else an error naming `--chip` | Same rule as for prefix names | Guessing a default chip |
| Without `--stack`, `idf_<chip>_<demo>` and `hal_<chip>_<demo>` behave as in v1 | No recipe has to change | Requiring `--stack` everywhere |
| `--bootloader <FILE>`: must exist, is used as is, for either stack (user decision) | The file that gets flashed is never a guess | Filter by ESP-IDF version with the modification time as a tie-break |
| Without `--bootloader` the v1 rule stays: one candidate is used, several are an error that names the flag | Never guess between builds | Taking the newest |
| No change for a package outside a root workspace | It already works, see below | A `--manifest-path` flag |

## Constraints
- `--bootloader` is checked before the build, like `--partition-table`; when given, the `esp-idf-sys-*` build directories are not searched.
- The only v1 texts that changed: the chip list in the "cannot derive the chip" error now names `s3`, and the several-bootloaders error names `--bootloader`.
- `fleet bundle` has no `--stack`; its binary still starts with `idf_`.

### A package outside a root workspace
Run the command inside the package directory with `--target-dir` set to where that package builds (for example `--target-dir target`).

- `cargo metadata --no-deps` returns just that package, so the name lookup works.
- The CLI sets `MCU` and `ESP_IDF_SYS_ROOT_CRATE` in the process environment.
  Cargo's `[env]` table in `.cargo/config.toml` does not override a variable that is already set, so the CLI's values win and other entries, such as `ESP_IDF_VERSION`, still apply.
  Only an entry with `force = true` would win over the CLI.
- `--target`, `--target-dir` and `+esp` on the command line win over `[build]` and a toolchain file.
- `partitions.csv` is looked up in the current directory, which is then the package directory.

Verified on 2026-11-29 with a real cargo (1.100) in a scratch package with its own `[env]` table, and with a fake-cargo test of the CLI's argument list and environment.

## Hardware results (2026-11-29, ESP32-S3 board, espflash 4.6.0)
- Run inside a consumer's standalone ESP-IDF package (its own `.cargo/config.toml` with `build-std` and an `[env]` table): `board flash <NAME> --stack idf --chip s3 --target-dir target --port P` built the firmware.
- Two `esp-idf-sys-*` directories held a bootloader, so the command stopped before flashing and named `--bootloader`.
  Both had been built with the same ESP-IDF version, so a filter by version would not have told them apart.
- With `--bootloader <FILE>` the board was flashed and booted the firmware.
- Not run on hardware: `--stack hal` on an S3, and `fleet bundle` with an S3 name.

## Open Questions
- [ ] Derive the bootloader from the build that just ran, so that several `esp-idf-sys-*` directories need neither a flag nor a clean-up.
  A lead: `cargo build --message-format=json` reports the `out_dir` of the `esp-idf-sys` build script the build used; on the hardware run above it named one of the two directories.
- [ ] `board info` with two USB serial ports and no terminal ends in an espflash error (it tries to ask which port); found by a consumer, not changed here.
- [ ] Board-safety resolution (MAC, chip, VID:PID) once `detect` exists.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — S3 chip id and the cargo `[env]` precedence checked first; implemented with new tests only; flashed on hardware from a standalone package

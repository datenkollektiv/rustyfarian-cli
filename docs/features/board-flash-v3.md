---
gate: hardware
gate-note: an S3 idf flash and the `--chip` refusal against a board of another chip
desk-work: none
---

# Feature: board flash v3 and board build

Closes the gaps that kept rustyfarian-power's flash and build recipes on scripts; `board-flash-v1.md` and `-v2.md` still hold for everything not named here.
Asked for by rustyfarian-power on 2026-11-29.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `board build`: same NAME, FEATURES and build flags as `board flash`, then stops | Bench build step, release gate and CI link without a board | A `--no-flash` flag on `board flash` |
| One shared builder; `BuildSpec::default()` reproduces the v2 plan | Flash and build cannot drift; `fleet bundle` unchanged | Two cargo invocations |
| An example's `required-features` are enabled from `cargo metadata` | Cargo refuses such examples otherwise; a recipe cannot know them | Passing them in every recipe |
| Feature order: implied hal `<chip>,rt,unstable`, then the user's, then missing required | Complete sets stay byte-identical to v2 | Required features first |
| `--release` builds hal in release; a documented no-op for idf | idf is always release (v1); power's hal recipes are release | Always release for hal |
| `--build-std <CRATES>` passes `-Zbuild-std=<CRATES>` | Overrides a `[unstable] build-std` that cannot build `*-none-elf` | Detecting the override |
| `espflash flash` always gets `--chip <mcu>` | A wrong board must fail, not be flashed (AGENTS.md safety rule) | Opt-in `--chip` |
| Xtensa gcc found under `~/.rustup/…` or `~/.espressif/…` for esp32/s3 | Same search as the family scripts; added to cargo's PATH only | Requiring `. ~/export-esp.sh` |
| No `--ignore-app-descriptor` | Not needed: see Evidence | Passing it as the scripts did |
| No exact-features mode, no `esp32s3` alias, no `NAME--VARIANT` | `examples` implies `rt`; no example needs the alias; variants are a bench rule | Adding them now |

## Evidence (2026-11-29, espflash 4.6.0)
- `espflash save-image` built images from power's `idf_c3_rtc_retention`, `idf_s3_battery` and `idf_esp32_battery` without `--ignore-app-descriptor`.
- Both stacks' ELFs contain `esp_app_desc`; the scripts' flag dates from a 2026-03 copy with no stated reason.
- esp-idf-sys only tracks `ESP_IDF_SYS_ROOT_CRATE` (build script rerun); cargo's directory hash ignores env vars, so CLI and scripts share one bootloader per target.
- Hardware in power (2026-11-29, ESP32-C3-DevKitM-1, CP210x): `board flash` idf and hal (`--release --build-std core,alloc`) booted, required-features retention `load=ok` across deep-sleep wakes.
- Same run: `board build` of `hal_s3_battery`/`idf_esp32_battery` without Xtensa gcc on PATH passed; idf build parity holds once power exports `ESP_IDF_SYS_ROOT_CRATE`.
- Real `board build` in power: `idf_c3_rtc_retention` (48 s, esp-idf-sys rerun), `idf_s3_battery`, and `hal_c3_rtc_retention`/`hal_s3_battery` with `--release --build-std core,alloc` (cargo found them fresh, so the resolved features equal power's recipe).

## Constraints
- Defaults for existing consumers are unchanged except `--chip`, which now stops a flash onto a board of another chip.
- The Xtensa search runs only when `xtensa-esp32-elf-gcc` is not on PATH; it prints the directory it adds, or a non-fatal hint.
- `+esp` is still used for idf only; an Xtensa hal build that fails prints a hint about the esp toolchain.
- `board build` exits with cargo's code; CLI errors exit 1, usage errors 2.
- Consumer CI still cannot call the CLI: release binaries wait for ADR-003's successor.

## Open Questions
- [ ] Does `--ignore-app-descriptor` disable espflash's chip check on `flash` (a family script comment claims it)? It no longer matters here.
- [ ] Derive the bootloader from the build that just ran (carried over from v2).

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated

## Session Log
- 2026-11-29 — Designed by a read-only workflow from power's requests; review blockers settled by experiment
- 2026-11-29 — Implemented; real `board build` of power's idf/hal C3 and S3 examples green, one bootloader per target kept
- 2026-11-30 — C3 hardware results from power recorded; S3/ESP32/C6 flashes and the `--chip` refusal still unrun

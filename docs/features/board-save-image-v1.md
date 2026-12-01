---
gate: none
desk-work: available
---

# Feature: board save-image v1

Writes the merged flash image that `submit` uploads, from the same build as `board flash`.
Asked for by rustyfarian-power on 2026-11-29 (remote bench request); prerequisite of `archive/submit-v1.md`.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `board save-image <NAME> [FEATURES] --output <FILE>` plus all build flags | Same surface as `board flash`; power's `bench-image` recipe maps 1:1 | A `--save-image` flag on `board flash` |
| Reuses the shared builder of `board build`/`board flash` | Image and flash cannot drift (board-flash-v3) | A second cargo invocation |
| `espflash save-image --merge --chip <mcu>` with flash's bootloader and table args | A merged image with espflash's bundled bootloader may not boot | Merging from a bare ELF |
| Bootloader: IDF-built for `idf_*` (or `--bootloader`), espflash default for `hal_*` | Same choice `board flash` makes | Always passing a bootloader |
| `--partition-table`, else `./partitions.csv`, as in flash | Server writes by the table at `0x8000`; NVS survives | Flat images only |

## Constraints
- Never opens or names a serial port.
- `board flash` and `board build` behaviour stays byte-identical.
- `--output` is required; its parent directory must exist; an existing file is overwritten, but kept if the run fails.
- Exit codes: espflash's or cargo's on their failure, CLI errors 1, usage 2.

## Open Questions
- [x] espflash 4.6.0 `save-image --merge` wrote 4 MiB images (`0xE9` at 0x0, table at 0x8000) for hal C3, idf C3 and hal S3; both booted on the bench host.
- [ ] `--partition-table` and an explicit `--bootloader` are still untested on real espflash; power has no `partitions.csv`.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated
- [x] Real espflash run and remote boot (power, 2026-11-30)

## Session Log
- 2026-11-30 — Feature doc created via /feature dialog from power's remote bench request
- 2026-11-30 — Implemented as `board save-image`; a failed run now keeps the previous OUTPUT; the espflash flag question is still open
- 2026-11-30 — Accepted by power on real espflash 4.6.0; IDF bootloader (idf) and espflash default (hal) both boot remotely

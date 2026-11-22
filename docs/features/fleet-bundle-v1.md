---
gate: none
desk-work: available
---

# Feature: fleet bundle and next-version subcommands v1

`rustyfarian-cli fleet bundle <BINARY> [VERSION] [--device <ID>]` ports midway's `scripts/ddi-bundle.sh` (step 3 of the fleet backend repo's `update-device.md`, "Midway Watchtower") and adds a version proposal taken from the fleet backend.
`rustyfarian-cli fleet next-version <BINARY> [--device <ID>]` prints only the proposal.
Run from the consumer's workspace root, with `DDI_BASE_URL` exported (the consumer's `just` loads its dotenv file; this tool does not read it).

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Commands `fleet bundle <BINARY> [VERSION] [--device ID]` and `fleet next-version <BINARY> [--device ID]` (user decision 1) | The runbook asks for a version above every used one; the CLI can fetch them | Folding the proposal into `board` |
| Independent of the fleet backend's operator CLI; only standard hawkBit Management endpoints, never `/rest/v1/fleet/...` (user decision 2) | One client for a real hawkBit and the lab backend; gaps are closed in the fleet backend repo | Calling the fleet backend's operator CLI, using the lab's `/fleet/bundles` |
| HTTPS from day one: `ureq` + rustls (user decision 3, ADR-004) | A real hawkBit is behind TLS | Plain HTTP only |
| Credentials from `FLEET_MGMT_USER` + `FLEET_MGMT_PASSWORD` (both or neither), else a no-echo terminal prompt; plain http only to loopback (user decision 4, ADR-004) | No secret at rest, never in argv, works while stdout is captured | sops, secret files, `.env` parsing |
| Native port of `ddi-bundle.sh`, not a wrapper around midway's recipe (user decision 5) | One tested implementation for every consumer | `just ddi-bundle` as a subprocess |
| An unreachable backend prints a hint (user decision 6) | The usual cause is a missing port-forward; the hint is the `_lab-mgmt-up` text | A bare "connection refused" |
| Used versions from the paged `softwaremodules` list, filtered client-side (name is BINARY or starts `BINARY-v`; `version` parsed MAJOR.MINOR.PATCH, junk ignored) | The lab names bundles `<binary>-v<version>`; `q=` filtering is not relied on | Server-side RSQL |
| Proposal: highest of all known versions, patch + 1, carry at 65535, none found is `0.1.0` | The runbook rule: above every used version and the device's | Minor bump |
| `--device`: `GET /targets/<id>/installedDS` (204 is "none", 404 is an error naming the id) and `GET /targets/<id>/attributes` (its `version`, when MAJOR.MINOR.PATCH); the device's version is the higher of the two; ids validated (`[A-Za-z0-9][A-Za-z0-9._:@-]{0,127}`) and percent-encoded | The runbook wants a version above the device's REPORTED one, and a device flashed over USB has no installed set; both are standard hawkBit endpoints | The lab's `/fleet/devices` (non-standard) |
| `bundle`: given VERSION used on the fleet is refused; a version not above every known one only warns; an unreachable or unusable backend warns and the build goes on; `--offline` skips the fleet | The server refuses a reused version at push anyway; a down port-forward must not block a build | Hard failure on any fleet error |
| One reusable chip table: `--chip` as in `board flash`; image chip ids esp32c3 5, esp32c6 13, esp32 0, esp32s3 9 | Same name-to-chip rule everywhere | midway's `lib.sh` table |
| Package feature `ota-ddi-lab` read from `cargo metadata`, not by grepping the manifest | The manifest text is not the contract | `grep` |
| sha256 with the `sha2` crate | No `shasum` on every host | Shelling out |

## Constraints
- Contracts touched: none of the bench contracts (flags of the Python client, `bench.toml`, `results.jsonl`, `serve` API). This is the first fleet-side command group; its flags and the bundle file format (`.bin`, `.sha256`, `.version`, `.chip`, never `.sig`) are the new surface.
- Bundle build, the real order of checks: fleet URL and credential variables (unless `--offline`) and `--device` id; `idf_` prefix; chip from the name; `cargo metadata`; workspace root equals the cwd; package and kind; `ota-ddi-lab` feature; a given VERSION (`MAJOR.MINOR.PATCH`, decimal, no sign, no leading zeros, each at most 65535, no newline) together with the bundle name `<BINARY>-v<VERSION>` (matches `^[A-Za-z0-9_][A-Za-z0-9._-]*$`, at most 64 characters); `DDI_BASE_URL` from the environment (`http(s)://` plus something, no whitespace, no `@`); no `source = "git+file://` line in `Cargo.lock` unless `DDI_ALLOW_LOCAL_PIN=1`; `tmp` and `tmp/ddi-bundle` are not symlinks; `tmp/ddi-bundle` is git-ignored; `partitions.csv` readable with an `ota_0` slot; then the fleet is asked, a typed VERSION is checked the same way, and the used-version refusal applies. Only then does the build start.
- git-ignore check: `git rev-parse --is-inside-work-tree` decides inside or outside (a "not a git repository" answer, matched under `LC_ALL=C`, passes; any other fatal git error is an error); inside, `git check-ignore -q` must exit 0 (1 refuses, anything else is an error).
- Build: `cargo +esp build --release --target <T> --target-dir <DIR> --bin|--example <BINARY> -p <PKG> --no-default-features --features ota-ddi-lab` with `FIRMWARE_VERSION`, `DDI_BASE_URL`, `MCU`, `ESP_IDF_SYS_ROOT_CRATE`. `--target-dir` defaults to `target/idf`. A cargo failure exits with cargo's code.
- Previous `<name>.bin` and its four sidecars (`.sha256`, `.version`, `.chip`, `.sig`) are removed right before the cargo build (after every pre-build check has passed), so a failed build leaves none; they are removed again, with the new image, on any failure after the build. Then `espflash save-image` (`--chip <MCU> --flash-size <SIZE>`, default `4mb`, `--partition-table partitions.csv`, `ESPFLASH_SKIP_UPDATE_CHECK=true`). `--flash-size` is one of espflash's sizes (256kb to 128mb, any case; passed lowercase), else a usage error. The final lines are printed after the bundle is complete; a stdout failure then is an error but removes nothing.
- Image checks: size at most the `ota_0` slot of `partitions.csv` (a port of `ota-slot-size.sh`: first `ota_0` row, field 5, hex, octal or decimal), at least 16 bytes, byte 0 is `0xE9`, little-endian u16 at offset 12 is the chip id.
- Sidecars: `.bin.sha256` (64 lowercase hex and LF), `.bin.version` (version and LF), `.bin.chip` (MCU and LF). Final lines as the script: `Image:`, `Sha256:`, `Version:`, `Chip:`, and the lab-image note.
- Fleet answers are read at most 1 MiB each; paging stops on an empty page or when the entries seen equal `total`; a `total` below the entries seen, or a server that repeats the first module of the previous page (ignores `offset`), is an error naming the request.
- Only a failed connection (refused, timeout while connecting, DNS, host or network unreachable) is "not reachable" and earns the port-forward hint; any other transport error, such as a truncated body, is a failed request naming the path.
- `FLEET_MGMT_USER`, `FLEET_MGMT_PASSWORD` and `FLEET_MGMT_URL` are removed from the environment of every child process; no proxy is used for the loopback http target.
- With `--device` a failure to read the device (other than an unknown id) keeps the module list: `bundle` warns and still applies the used-version refusal and the not-above warning; `next-version` fails.
- Flags: `--mgmt-url` (else `FLEET_MGMT_URL`, else `https://127.0.0.1:8081`; https only and `FLEET_ROOT_CERT` required since ADR-007, no userinfo), `--device`, `--offline` (conflicts with `--mgmt-url` and `--device`), `--chip`, `--target-dir`, `--flash-size`.
- `fleet bundle` without VERSION: with a proposal, `version [<proposal>]: ` on stderr and one line from stdin (empty accepts); without one (fleet not asked), `version: `. End of input is an error, so a non-interactive run never accepts a proposal silently.
- stdout carries only the result (`next-version`: the version; `bundle`: the progress and final lines); prompts, warnings and hints go to stderr.

Exit codes. `fleet next-version`: `0` printed; `3` backend not reachable; `4` credentials rejected (401, 403) or no terminal to ask on; `1` any other failure (bad URL, bad device id, unknown device, unexpected status, malformed answer, only one of `FLEET_MGMT_USER` and `FLEET_MGMT_PASSWORD` set); `2` usage error. `fleet bundle`: `0` bundle written; cargo's own code when the build fails; `1` every other failure; `2` usage error. A fleet failure in `bundle` is a warning, not an exit code, except a refused URL, partial credential variables, an invalid or unknown `--device`, and a used version.

## Differences from ddi-bundle.sh
- The script's positional `idf_dir` is the `--target-dir` flag; `--flash-size` and `--chip` are new flags.
- BINARY is not looked up in a hardcoded table: stack, chip and target come from the name (as `board flash`), package and kind from `cargo metadata`. `esp32s3` (chip id 9) is accepted since `board flash` v2 added the chip; an S3 bundle was not built on hardware.
- The workspace-root check, the proposal and prompt, and the fleet checks are new; `--offline` restores the script's behaviour.
- `partitions.csv` is read before the build, not after, so a missing table fails fast; a missing `Cargo.lock` passes the pin check as in the script.
- Any exit of `git check-ignore` other than 0, 1 and 128 (or a missing `git`) is an error; the script ignored it.
- A failed cargo build removes the previous bundle of the same name (the script left it in place, looking uploadable).
- The bundle-name check is made together with the version check (the script checks it later, after the `Cargo.lock` pin check).
- `ESPFLASH_SKIP_UPDATE_CHECK=true` is set for `save-image`.
- An unreadable `Cargo.lock` (other than missing) is an error.
- Unicode whitespace in `DDI_BASE_URL` is refused, not only ASCII whitespace.
- `tmp` and `tmp/ddi-bundle` being symlinks is refused.
- The `== Building` banner and the final lines are unchanged; errors are prefixed `error:`. The cargo argument order follows `board flash`.
- The script's `.sig` cleanup and "Never a .bin.sig" rule are kept; a `.sig` is never written.

## Open Questions
- [ ] **HTTPS is untested.** No TLS server is available here; the integration tests use a plain-HTTP fake on 127.0.0.1. Only the build, the transport rule and unit tests cover it. Verify once against a real hawkBit or a local TLS proxy.
- [x] **Private CA:** settled by ADR-007: exactly one root from `FLEET_ROOT_CERT`, no public roots; without it `fleet bundle` fails unless `--offline`.
- [ ] **No real hawkBit** was used: the endpoint shapes follow the hawkBit-shaped lab backend, read from its source.
- [ ] **Fleet gaps** (outbox note): the CLI now reads `/targets/{id}/attributes`, but nothing makes a device report a `version` attribute (key and format come from fleetd-ddi's device profile); a real hawkBit probably hides deleted modules, so a proposal could name a version used before.
- [ ] **Signals:** a SIGINT or SIGTERM to the CLI during `espflash save-image` can leave a partial `.bin` without sidecars (no handler is installed), as the script could. A `.bin` without `.sha256` is not an upload candidate; delete it by hand.
- [ ] Not covered by a test: a stdout failure while printing the final lines (the summary writer has a unit test with a failing writer; the order, bundle complete before printing, is in the code).
- [ ] Not exercised here: a real `cargo +esp` build, a real `espflash save-image`, the credential prompt on a terminal.
- [ ] Consumer recipe: midway's `ddi-bundle` recipe calling `fleet bundle`, and the runbook step 3 using `fleet next-version`, are the consumers' change.
- [ ] A bundle also refuses a version used by a module named exactly BINARY (no `-v`), which the server would accept; the ingest rule is name plus version.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [ ] Documentation updated (consumer recipes unchanged)

## Session Log
- 2026-11-28 — Implemented in `src/fleet.rs` (versions, URL and credential rules, client, `next-version`) and `src/bundle.rs` (the `ddi-bundle.sh` port), reusing `flash.rs` for name, cargo metadata and build plan. Tests: unit tests for every pure rule, `tests/fleet.rs` against a fake Management server and fake cargo, git and espflash. ADR-004 records the crates; `deny.toml` gained ISC, BSD-3-Clause and CDLA-Permissive-2.0.

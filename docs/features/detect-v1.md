---
gate: none
desk-work: available
---

# Feature: detect v1

Picks the board before any port is opened: by chip and MAC through `espflash board-info`, or by USB VID:PID and serial for `detect = false` boards.
Contract: `../rustyfarian-bench` v0.9.0 `device.py` (`candidate_ports`, `probe`, `probe_error`, `matches`, `wait_for`, `usb_ports`, `wait_for_usb`), `runner.py` (`_device_for`, `_undetected`, `_still_fits`), `cli.py` (`_cmd_detect`, `run`'s detection flags); tests `test_device.py`, `test_cli.py`, `test_cli_contract.py`.

Two parts, as in Python:
- **`detect` command:** a diagnostic.
  It reads no config, takes no flags, probes every candidate port once and prints a table.
- **Board selection:** a library module used by `run` (see `run-v1.md`).
  It matches one `bench_config::Board` and waits, skips busy ports, and honours `--port`, `--detect-timeout` and `--unique-board`.
  In Python these three flags belong to `run`, not to `detect`.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| `detect` keeps Python's surface: no flags, no positionals, table on stdout | `test_cli_contract.py` pins `"detect": set()` | New flags on the contract command |
| Selection is `src/detect/` with `PortSource`, `Prober` and `Clock` traits; `select(board, …)` is pure | Every `test_device.py` case ports 1:1 on a fake clock, no hardware | Selection logic inside `run` |
| Probe argv `espflash board-info --port P --non-interactive`, env `ESPFLASH_SKIP_UPDATE_CHECK=true`, 30 s timeout, child killed on timeout | Python's `probe`; espflash stays a subprocess (VISION) | Linking espflash as a crate |
| espflash's exit code ignored; success means a `Chip type:` line was parsed | Python's rule; espflash exits non-zero on some good reads | Exit-code based success |
| Chip normalised as `split("(")[0].strip().lower()` without `-`; MAC lowercased and optional | `normalize_chip`; `"ESP32-S3"` and `"esp32s3 (revision v0.2)"` both give `esp32s3` | Exact chip string |
| Busy = espflash text holds `unable to acquire exclusive lock` or `resource busy`; busy ports are re-probed every poll, warned once, never counted as silent | `probe_error`, `BUSY`; a parallel session holds the port | Opening the port ourselves to test the lock |
| The MAC parser in `board.rs` is reused | One parser for `device-id` and selection | A second regex |
| Poll 0.25 s; no probe starts at or after the deadline; a running probe may overrun it | `wait_for` timing, pinned by `test_device.py:270-404` | Wall-clock timer thread |
| `--detect-timeout` absent means wait forever | Python default; only `serve` defaults to 30 s | A local default |
| `guard = unique && board.mac.is_none() && port.is_none()` | A pinned MAC or an explicit `--port` disables the uniqueness rule | Uniqueness always on |
| USB match (`detect = false` + `usb_id`): exact VID:PID, plus exact case-sensitive `usb_serial`; more than one match fails at once, zero waits | `wait_for_usb`; never guess between ports | Picking the first |
| Messages kept verbatim, `{timeout:g}` included (`1.0` → `1`, `2.5` → `2.5`) | Consumers and agents read them; tests assert substrings | Rewording |
| Diagnostics stay `• `/`! ` lines on stdout via `ui.rs` | `ui.rs` and `list` already mirror Python's stdout | stderr (see open question) |
| `detect` exits 0 with ports listed (even all `?`), 1 for no candidate port or espflash missing | `_cmd_detect` | 2 for a missing tool |

## Constraints
- Never pick a board on zero or several matches (AGENTS.md); the ambiguity and `PortRequired` messages name the fix (`mac` in `bench/bench.local.toml`, `usb_serial`, `--port`).
- The local `mac` (with `mac_source = "bench.local.toml"`) is matched; `committed_mac` never is.
- A device without a parsed MAC never matches a pinned MAC.
- A wrong-chip or wrong-MAC port is not probed again until it vanishes; a vanished port forgets all its state.
- With `--unique-board`, a busy or silent port blocks the decision until the deadline, and the timeout names it (`; unresolved: /dev/x (busy)`).
- espflash missing (`ENOENT`) or not runnable (`EACCES`) stops at once: `cannot run 'espflash' (<reason>)`, with `; install it with \`cargo install espflash\`` only for a missing binary.
- `detect` table lines: `{port:32} {chip:10} {mac}`, or `{port:32} ?          {error}`; a missing MAC prints `None`, as in Python.
- Port candidates: known VIDs `303a`, `10c4`, `1a86`, `0403`, or a path starting `/dev/cu.usbmodem`, `/dev/cu.usbserial`, `/dev/ttyUSB`, `/dev/ttyACM`; a macOS `tty.X` is dropped when `cu.X` exists; sorted.
- No test touches hardware: unit tests use the traits; CLI tests use a fake `espflash` on `PATH` (the `tests/cli.rs` pattern) and `RUSTYFARIAN_DEV_DIR` for ports.
- The release builds are static musl (ADR-009): port enumeration must not need libudev.

## Not ported
- `probe_port.py` and `boards --probe`: server-side probes run by `serve` (non-goal).
- `serve`'s 30 s `DETECT_TIMEOUT`: the bench host's default, not the client's.
- Python's `ui` status-line and colour machinery beyond `• `/`! ` lines.
- The device cache `_still_fits`: it belongs to a session and moves to `run-v1.md`.
- Windows port names: POSIX only, as in Python.

## Open Questions
- [ ] **Port enumeration crate.**
  - `serialport` gives VID, PID and serial, but is MPL-2.0 (to verify), which `deny.toml` does not allow.
  - The options are a licence exception (via an ADR), or `serial2` (BSD-2-Clause OR Apache-2.0) for I/O plus our own sysfs/IOKit enumeration.
  - Recommendation: the exception, since it is less own code; also check that `default-features = false` drops libudev.
- [ ] **`detect BOARD` extension.** Add an optional `detect <TARGET> [--port] [--detect-timeout] [--unique-board]` that runs the selection and prints only the chosen port?
  - It is useful to recipes and to test selection without flashing, but it widens the contract.
  - Recommendation: yes, as an addition that leaves bare `detect` unchanged.
- [ ] **Verify an explicit `--port`.** Python uses `--port` unchecked for `detect = false` boards.
  - Should Rust refuse a `--port` whose VID:PID differs from the board's `usb_id`?
  - Recommendation: yes, because it serves "never flash the wrong board"; it is a divergence.
- [ ] **Candidate filter.** `board.rs` also accepts `cu.SLAB_USBtoUART` and `cu.wchusbserial`, which Python's filter misses unless the VID is known.
  - Unify on the union? Chip and MAC still guard the match.
- [ ] **Stream.** Keep Python's stdout diagnostics, or move `!`/`•` lines to stderr so stdout carries only the table (and `--json`, step 4)?
- [ ] **Sleep hint.** `misses` is counted across all ports, so two silent probes on different ports trigger `SLEEP_HINT`. Port the quirk verbatim?

## State
- [ ] Design approved
- [ ] Core implementation
- [ ] Tests passing
- [ ] Documentation updated
- [ ] Hardware pass: a C3 and an S3 attached, one busy, one `detect = false` board by `usb_id`

## Session Log
- 2026-12-01 — Feature doc created from rustyfarian-bench v0.9.0 `device.py` and its tests

---
gate: none
desk-work: available
---

# Feature: detect v1

Picks the board before any port is opened: by chip and MAC through `espflash board-info`, or by USB VID:PID and serial for `detect = false` boards.
Contract: `../rustyfarian-bench` v0.9.0 `device.py` (`candidate_ports`, `probe`, `probe_error`, `matches`, `wait_for`, `usb_ports`, `wait_for_usb`), `runner.py` (`_device_for`, `_undetected`, `_still_fits`), `cli.py` (`_cmd_detect`, `run`'s detection flags); tests `test_device.py`, `test_cli.py`, `test_cli_contract.py`.

Two parts:
- **Bare `detect`:** the Python diagnostic.
  It reads no config, takes no flags, probes every candidate port once and prints a table.
- **Board selection:** `src/detect/`, used by `run` (see `run-v1.md`) and exposed as `detect <TARGET> [--port] [--detect-timeout] [--unique-board]`.
  It matches one `bench_config::Board` and waits, skips busy ports, and prints only the chosen port.
  In Python these three flags belong to `run` only; the targeted form is a Rust addition.

## Decisions
| Decision | Reason | Rejected Alternative |
|----------|--------|----------------------|
| Bare `detect` keeps Python's surface: no flags, table on stdout | `test_cli_contract.py` pins `"detect": set()` | New flags on the bare command |
| `detect <TARGET>` added; the three flags require TARGET (user decision 2026-12-02) | Recipes use `$(rustyfarian-cli detect s3)`; selection is testable without flashing | Selection inside `run` only |
| TARGET resolved by `find` (example, `board/check`, board key); several boards is a config error, exit 2 | Python's `find`; one board must be named | Picking the first board |
| Targeted form: only the port on stdout, all `•`/`!` lines on stderr | stdout is captured by `$(…)` | Python's stdout lines in both forms |
| Enumeration with `serialport` (MPL-2.0 exception, no libudev) | [ADR-011](../adr/011-serialport-mpl-exception.md) | `serial2` plus own IOKit/sysfs code |
| An explicit `--port` for a `detect = false` board with `usb_id` is refused when its VID:PID or serial differs or cannot be read (user decision) | Never flash the wrong board; a divergence from Python | Using `--port` unchecked |
| Candidates: Python's filter plus `board.rs`'s `cu.SLAB_USBtoUART` and `cu.wchusbserial` | One port list in the CLI; chip and MAC still guard the match | Two lists |
| `SLEEP_HINT` counted across all ports, as Python | Verbatim port; harmless | Per-port counting |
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
| Bare `detect`: diagnostics stay `• `/`! ` lines on stdout via `ui.rs` | `ui.rs` and `list` already mirror Python's stdout | stderr |
| Bare `detect` exits 0 with ports listed (even all `?`), 1 for no candidate port or espflash missing | `_cmd_detect` | 2 for a missing tool |
| `detect <TARGET>` exits 0 with the port, 1 for a detection error (`error: …`), 2 for config or usage | Same classes as `run` and `list` | Python's `run` row-and-summary output |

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

## Divergences from Python
- `detect <TARGET>` and its three flags do not exist in Python.
- An explicit `--port` for a board with `usb_id` is checked against its USB identity.
  - A symlink such as `/dev/serial/by-id/…` is resolved before the check.
- A failed port enumeration warns `cannot list serial ports (…)` once, then counts as no ports; pyserial stays silent.
- `--port ""` counts as no port; Python's `_undetected` would use the empty string.
- In the targeted form, a config error is `! <msg>` on stderr (exit 2), and a detection error is `error: <msg>` on stderr (exit 1).
- A target used by several boards is refused: `'x' is used by several boards (a, b); name one board instead`.

## Not ported
- `probe_port.py` and `boards --probe`: server-side probes run by `serve` (non-goal).
- `serve`'s 30 s `DETECT_TIMEOUT`: the bench host's default, not the client's.
- Python's `ui` status-line and colour machinery beyond `• `/`! ` lines.
- The device cache `_still_fits`: it belongs to a session and moves to `run-v1.md`.
- Windows port names: POSIX only, as in Python.

## Open Questions
- [x] Port enumeration crate: `serialport` 4.10 is MPL-2.0 (checked on crates.io); allowed by exception, ADR-011.
- [x] `detect <TARGET>`: added; bare `detect` unchanged.
- [x] Explicit `--port`: checked against `usb_id`/`usb_serial`, refused on mismatch.
- [x] Candidate filter: the union.
- [x] Stream: stdout as Python for bare `detect`; stderr for diagnostics in the targeted form.
- [x] Sleep hint: ported verbatim.

## State
- [x] Design approved
- [x] Core implementation
- [x] Tests passing
- [x] Documentation updated
- [ ] Hardware pass: a C3 and an S3 attached, one busy, one `detect = false` board by `usb_id`

## Session Log
- 2026-12-01 — Feature doc created from rustyfarian-bench v0.9.0 `device.py` and its tests
- 2026-12-02 — Design approved: `detect <TARGET>`, `--port` USB check, `serialport` by exception (ADR-011)
- 2026-12-03 — Implemented; review fixes (MAC parse as `re.search`, enumeration warning, symlinked `--port`); 929 tests green; hardware pass open

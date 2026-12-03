# ADR-011: serialport under an MPL-2.0 licence exception

## Status
Accepted

## Context
`detect` matches `detect = false` boards by USB VID:PID and serial number (`usb_id`, `usb_serial`), as the Python client does with pyserial's `list_ports`.
`run` will open the port itself, with DTR and RTS set in a fixed order (`run-v1.md`).
`serialport` 4.10 does both on Linux and macOS, and is the de facto Rust serial crate, but it is MPL-2.0.
`deny.toml` allows only MIT, Apache-2.0, Unicode-3.0, ISC and BSD-3-Clause.
Its default `libudev` feature links a system library, which the static musl release builds cannot use (ADR-009).

## Decision
- Add `serialport` with `default-features = false`; Linux enumeration then reads sysfs instead of libudev.
- Allow MPL-2.0 for `serialport` only, through a `[[licenses.exceptions]]` entry in `deny.toml`; the global allow list stays unchanged.
- The crate is used unmodified; MPL-2.0 is file-level copyleft, so the CLI stays MIT OR Apache-2.0 (ADR-002).

## Consequences
- `detect` reads VID, PID and serial number on both host kinds without our own platform code.
- A future change to `serialport`'s source files would have to be published under MPL-2.0; we do not patch it.
- A new transitive licence still fails `cargo deny`, because the exception names one crate.
- `Cargo.lock` must not gain `libudev-sys`; the musl builds would break.

## Alternatives Considered
| Alternative | Pros | Cons | Why Rejected |
|------------:|-----:|:-----|:-------------|
| `serial2` (BSD-2-Clause OR Apache-2.0) | Licence-clean, DTR/RTS control | Lists port paths only, no VID:PID or serial | `usb_id` matching needs our own sysfs and IOKit code |
| Own sysfs plus IOKit enumeration | No new licence | FFI or `ioreg` parsing on macOS; untested on hardware in CI | Against "proven crates, little own code" (VISION) |
| `nusb` (Apache-2.0 OR MIT) | Licence-clean USB enumeration | No mapping from a USB device to its tty path | Still needs own platform code |
| Allow MPL-2.0 globally | One line | Every future MPL crate passes silently | The exception keeps the decision per crate |

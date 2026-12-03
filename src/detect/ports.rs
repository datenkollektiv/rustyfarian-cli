//! Which serial ports exist, and what USB device each one is: `device.py`'s `candidate_ports`
//! and `usb_ports`.
//!
//! Production asks `serialport` (VID, PID and serial number; sysfs on Linux, IOKit on macOS).
//! With `RUSTYFARIAN_DEV_DIR` set, ports come from that directory through `board::candidates`
//! and carry no USB identity: the seam the CLI tests use, as `board` does.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use crate::board::{self, Os};
use crate::ui::{self, Stream};

/// Espressif native USB Serial/JTAG, plus the common USB-UART bridges on dev boards.
const KNOWN_VIDS: [u16; 4] = [0x303A, 0x10C4, 0x1A86, 0x0403];
/// Python's prefixes, plus the two macOS bridges `board.rs` already knows.
const PORT_PREFIXES: [&str; 6] = [
    "/dev/cu.usbmodem",
    "/dev/cu.usbserial",
    "/dev/cu.SLAB_USBtoUART",
    "/dev/cu.wchusbserial",
    "/dev/ttyUSB",
    "/dev/ttyACM",
];

/// A USB device's identity as the OS reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbId {
    pub vid: u16,
    pub pid: u16,
    pub serial: Option<String>,
}

/// One enumerated port; `usb` is `None` for a port that is not (known to be) USB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub path: String,
    pub usb: Option<UsbId>,
}

pub trait PortSource {
    /// Plausible ESP serial ports, sorted (`candidate_ports`).
    fn candidates(&self) -> Vec<String>;
    /// Ports with this USB `vid:pid` (and serial, when given), sorted (`usb_ports`).
    fn usb_ports(&self, vid: u16, pid: u16, serial: Option<&str>) -> Vec<String>;
    /// The USB identity of `path`; `None` when the OS cannot say.
    fn usb_identity(&self, path: &str) -> Option<UsbId>;
    /// Whether the device node is there now; a replugged board vanishes for a moment.
    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }
}

/// macOS lists each device as `tty.X` and `cu.X`; `cu.X` is the one to open.
fn is_tty_twin(path: &str, exists: &dyn Fn(&str) -> bool) -> bool {
    path.starts_with("/dev/tty.") && exists(&path.replace("/dev/tty.", "/dev/cu."))
}

/// The candidate filter over an enumeration: a known VID or a known path prefix.
pub fn filter_candidates(raw: &[Port], exists: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut found: Vec<String> = raw
        .iter()
        .filter(|p| {
            p.usb.as_ref().is_some_and(|u| KNOWN_VIDS.contains(&u.vid))
                || PORT_PREFIXES.iter().any(|x| p.path.starts_with(x))
        })
        .filter(|p| !is_tty_twin(&p.path, exists))
        .map(|p| p.path.clone())
        .collect();
    found.sort();
    found
}

/// The USB match over an enumeration: no prefix filter, serial compared exactly.
pub fn match_usb(
    raw: &[Port],
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    exists: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let mut found: Vec<String> = raw
        .iter()
        .filter(|p| {
            p.usb.as_ref().is_some_and(|u| {
                u.vid == vid
                    && u.pid == pid
                    && serial.is_none_or(|s| u.serial.as_deref() == Some(s))
            })
        })
        .filter(|p| !is_tty_twin(&p.path, exists))
        .map(|p| p.path.clone())
        .collect();
    found.sort();
    found
}

/// Ports as `serialport` lists them. An enumeration failure reads as "no ports", as pyserial's
/// `comports` does; the callers then wait or report that nothing was found.
pub struct SystemPorts {
    stream: Stream,
    warned: Cell<bool>,
}

/// The ports, or (after one warning per process) none when listing failed.
fn ports_or_warn(
    listed: Result<Vec<Port>, String>,
    warned: &Cell<bool>,
    warn: &dyn Fn(&str),
) -> Vec<Port> {
    listed.unwrap_or_else(|e| {
        if !warned.replace(true) {
            warn(&format!("cannot list serial ports ({e})"));
        }
        Vec::new()
    })
}

/// The identity of the port `path` names, also through a symlink such as `/dev/serial/by-id/...`:
/// both sides are compared by `canon`.
fn find_identity(raw: &[Port], path: &str, canon: &dyn Fn(&str) -> String) -> Option<UsbId> {
    let wanted = canon(path);
    raw.iter()
        .find(|p| p.path == path || canon(&p.path) == wanted)
        .and_then(|p| p.usb.clone())
}

fn canonical(path: &str) -> String {
    std::fs::canonicalize(path)
        .map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned())
}

impl SystemPorts {
    pub fn new(stream: Stream) -> Self {
        SystemPorts {
            stream,
            warned: Cell::new(false),
        }
    }

    fn all(&self) -> Vec<Port> {
        let listed = serialport::available_ports().map_err(|e| e.to_string());
        let stream = self.stream;
        ports_or_warn(listed.map(Self::convert), &self.warned, &|m| {
            ui::warn_to(stream, m)
        })
    }

    fn convert(infos: Vec<serialport::SerialPortInfo>) -> Vec<Port> {
        infos
            .into_iter()
            .map(|i| Port {
                path: i.port_name,
                usb: match i.port_type {
                    serialport::SerialPortType::UsbPort(u) => Some(UsbId {
                        vid: u.vid,
                        pid: u.pid,
                        serial: u.serial_number,
                    }),
                    _ => None,
                },
            })
            .collect()
    }
}

impl PortSource for SystemPorts {
    fn candidates(&self) -> Vec<String> {
        filter_candidates(&self.all(), &|p| self.exists(p))
    }

    fn usb_ports(&self, vid: u16, pid: u16, serial: Option<&str>) -> Vec<String> {
        match_usb(&self.all(), vid, pid, serial, &|p| self.exists(p))
    }

    fn usb_identity(&self, path: &str) -> Option<UsbId> {
        find_identity(&self.all(), path, &canonical)
    }
}

/// Ports from a directory standing in for `/dev` (tests): no USB identity at all.
pub struct DevDirPorts(pub PathBuf);

impl PortSource for DevDirPorts {
    fn candidates(&self) -> Vec<String> {
        board::candidates(Os::current(), &self.0)
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    fn usb_ports(&self, _: u16, _: u16, _: Option<&str>) -> Vec<String> {
        Vec::new()
    }

    fn usb_identity(&self, _: &str) -> Option<UsbId> {
        None
    }
}

/// `RUSTYFARIAN_DEV_DIR` (non-empty) selects the directory source, else the real enumeration.
pub fn from_env(stream: Stream) -> Box<dyn PortSource> {
    match std::env::var_os("RUSTYFARIAN_DEV_DIR") {
        Some(d) if !d.is_empty() => Box::new(DevDirPorts(PathBuf::from(d))),
        _ => Box::new(SystemPorts::new(stream)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(path: &str, vid: u16, pid: u16, serial: &str) -> Port {
        Port {
            path: path.into(),
            usb: Some(UsbId {
                vid,
                pid,
                serial: Some(serial.into()),
            }),
        }
    }

    fn plain(path: &str) -> Port {
        Port {
            path: path.into(),
            usb: None,
        }
    }

    fn ports() -> Vec<Port> {
        vec![
            usb("/dev/cu.usbserial-AQ01L7M0", 0x0403, 0x6001, "AQ01L7M0"),
            usb("/dev/tty.usbserial-AQ01L7M0", 0x0403, 0x6001, "AQ01L7M0"),
            usb("/dev/cu.usbserial-0001", 0x10C4, 0xEA60, "0001"),
            usb("/dev/cu.usbserial-B", 0x0403, 0x6001, "OTHER"),
        ]
    }

    #[test]
    fn usb_ports_match_vid_pid_and_prefer_cu() {
        let all = |_: &str| true;
        assert_eq!(
            match_usb(&ports(), 0x0403, 0x6001, None, &all),
            ["/dev/cu.usbserial-AQ01L7M0", "/dev/cu.usbserial-B"]
        );
        assert_eq!(
            match_usb(&ports(), 0x0403, 0x6001, Some("AQ01L7M0"), &all),
            ["/dev/cu.usbserial-AQ01L7M0"]
        );
        assert!(match_usb(&ports(), 0x1a86, 0x7523, None, &all).is_empty());
    }

    #[test]
    fn the_serial_number_is_case_sensitive_and_a_missing_one_never_matches() {
        let all = |_: &str| true;
        assert!(match_usb(&ports(), 0x0403, 0x6001, Some("aq01l7m0"), &all).is_empty());
        let no_serial = [Port {
            path: "/dev/ttyUSB0".into(),
            usb: Some(UsbId {
                vid: 0x0403,
                pid: 0x6001,
                serial: None,
            }),
        }];
        assert!(match_usb(&no_serial, 0x0403, 0x6001, Some("x"), &all).is_empty());
        assert_eq!(match_usb(&no_serial, 0x0403, 0x6001, None, &all).len(), 1);
    }

    #[test]
    fn a_tty_is_kept_when_there_is_no_cu_twin() {
        let none = |_: &str| false;
        assert_eq!(
            match_usb(&ports()[1..2], 0x0403, 0x6001, None, &none),
            ["/dev/tty.usbserial-AQ01L7M0"]
        );
    }

    #[test]
    fn candidates_keep_a_known_vid_or_a_known_prefix_sorted() {
        let all = |_: &str| true;
        let raw = vec![
            plain("/dev/ttyUSB1"),
            plain("/dev/cu.Bluetooth-Incoming-Port"),
            plain("/dev/cu.SLAB_USBtoUART"),
            plain("/dev/cu.wchusbserial1"),
            plain("/dev/ttyACM0"),
            usb("/dev/odd-name", 0x303A, 0x1001, "x"),
            usb("/dev/other", 0x1234, 0x1, "x"),
            plain("/dev/ttyS0"),
        ];
        assert_eq!(
            filter_candidates(&raw, &all),
            [
                "/dev/cu.SLAB_USBtoUART",
                "/dev/cu.wchusbserial1",
                "/dev/odd-name",
                "/dev/ttyACM0",
                "/dev/ttyUSB1",
            ]
        );
    }

    #[test]
    fn candidates_drop_a_tty_when_its_cu_exists() {
        let raw = vec![
            plain("/dev/tty.usbmodem1"),
            plain("/dev/cu.usbmodem1"),
            usb("/dev/tty.usbserial-9", 0x10C4, 1, "x"),
        ];
        let only_modem = |p: &str| p == "/dev/cu.usbmodem1";
        // tty.usbmodem1 has a twin; tty.usbserial-9 has none (its prefix is not /dev/tty.usb…
        // matched, but its VID is known), so it stays.
        assert_eq!(
            filter_candidates(&raw, &only_modem),
            ["/dev/cu.usbmodem1", "/dev/tty.usbserial-9"]
        );
    }

    #[test]
    fn a_listing_failure_warns_once_and_reads_as_no_ports() {
        let warned = Cell::new(false);
        let said = std::cell::RefCell::new(Vec::new());
        let warn = |m: &str| said.borrow_mut().push(m.to_string());
        for _ in 0..2 {
            assert!(ports_or_warn(Err("boom".into()), &warned, &warn).is_empty());
        }
        assert_eq!(*said.borrow(), ["cannot list serial ports (boom)"]);
        assert_eq!(
            ports_or_warn(Ok(vec![plain("/dev/x")]), &warned, &warn).len(),
            1
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_finds_the_identity_of_the_port_it_points_to() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("ttyUSB0");
        std::fs::write(&real, "").unwrap();
        let link = dir.path().join("by-id-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let real = std::fs::canonicalize(&real)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let raw = vec![usb(&real, 0x0403, 0x6001, "S")];
        let found = find_identity(&raw, link.to_str().unwrap(), &canonical);
        assert_eq!(found.map(|u| (u.vid, u.pid)), Some((0x0403, 0x6001)));
        assert_eq!(find_identity(&raw, "/nonexistent/x", &canonical), None);
    }

    #[test]
    fn the_dev_dir_source_has_no_usb_identity() {
        let src = DevDirPorts(PathBuf::from("/nonexistent/rf-detect-dir"));
        assert!(src.candidates().is_empty());
        assert!(src.usb_ports(1, 2, None).is_empty());
        assert_eq!(src.usb_identity("/x"), None);
    }
}

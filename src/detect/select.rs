//! Board selection: `device.py`'s `wait_for` and `wait_for_usb`, and `runner.py`'s `_undetected`.
//!
//! Pure over its collaborators: ports, the prober, a clock and a message sink are injected, so
//! every case of Python's `test_device.py` runs here on a fake clock without hardware or sleeping.
//! Messages are kept verbatim; consumers and agents read them.
//!
//! Safety rule: a board is never chosen on zero or several matches. A lone port is no proof of
//! which board it is, so nothing here falls back to "the only port present".

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use rustyfarian_cli::bench_config::Board;

use super::ports::{PortSource, UsbId};
use super::probe::{BUSY, Device, MissingTool, ProbeOutcome, Prober, normalize_chip};

/// Seconds between two passes over the ports.
const POLL: f64 = 0.25;

const SLEEP_HINT: &str = "No ESP answers on the port. If the board is in deep sleep (native USB is off while it \
sleeps), put it in download mode: hold BOOT, tap RESET, release BOOT. Or replug it.";

pub trait Clock {
    /// Seconds from an arbitrary start; only differences matter.
    fn now(&self) -> f64;
    fn sleep(&self, seconds: f64);
}

/// Where the `• ` and `! ` lines go.
pub trait Say {
    fn info(&self, msg: &str);
    fn warn(&self, msg: &str);
}

pub struct Env<'a> {
    pub ports: &'a dyn PortSource,
    pub prober: &'a dyn Prober,
    pub clock: &'a dyn Clock,
    pub say: &'a dyn Say,
}

/// What the operator asked for: `--port`, `--detect-timeout`, `--unique-board`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Request<'a> {
    pub port: Option<&'a str>,
    /// Seconds; `None` waits for ever.
    pub timeout: Option<f64>,
    pub unique: bool,
}

/// Why no board was chosen. Each variant carries its full one-line message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectError {
    /// espflash cannot be run; no later probe can fare better.
    MissingTool(String),
    /// An undetected board's port cannot be inferred; only `--port` can settle it.
    PortRequired(String),
    NoBoardInTime(String),
    /// Several attached boards fit and nothing tells them apart; only `mac` can.
    AmbiguousBoard(String),
    /// `--port` names a port whose USB identity is not the board's (or cannot be read).
    PortMismatch(String),
}

impl SelectError {
    pub fn message(&self) -> &str {
        match self {
            SelectError::MissingTool(m)
            | SelectError::PortRequired(m)
            | SelectError::NoBoardInTime(m)
            | SelectError::AmbiguousBoard(m)
            | SelectError::PortMismatch(m) => m,
        }
    }
}

impl fmt::Display for SelectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for SelectError {}

impl From<MissingTool> for SelectError {
    fn from(e: MissingTool) -> Self {
        SelectError::MissingTool(e.0)
    }
}

/// Python's `format(x, "g")`: six significant digits, no trailing zeros (`1.0` -> `1`).
pub fn fmt_g(x: f64) -> String {
    if x.is_nan() {
        return "nan".into();
    }
    if x.is_infinite() {
        return if x < 0.0 { "-inf" } else { "inf" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    let trim = |s: &str| -> String {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    let sci = format!("{x:.5e}");
    let Some((mantissa, exp)) = sci.split_once('e') else {
        return sci;
    };
    let exp: i32 = exp.parse().unwrap_or(0);
    if !(-4..6).contains(&exp) {
        let sign = if exp < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(mantissa), exp.abs())
    } else {
        let precision = usize::try_from(5 - exp).unwrap_or(0);
        trim(&format!("{x:.precision$}"))
    }
}

/// The chip must be the board's; a pinned `mac` must be the device's, and a device whose MAC
/// could not be read never matches a pinned one.
pub fn matches(board: &Board, device: &Device) -> bool {
    if device.chip != normalize_chip(&board.chip) {
        return false;
    }
    board
        .mac
        .as_ref()
        .is_none_or(|m| device.mac.as_deref() == Some(m.to_lowercase().as_str()))
}

fn no_board(board: &Board, timeout: Option<f64>, detail: &str) -> SelectError {
    let mut msg = format!(
        "no {} ({}) found within {} s",
        board.name,
        board.chip,
        fmt_g(timeout.unwrap_or_default())
    );
    if !detail.is_empty() {
        msg.push_str("; ");
        msg.push_str(detail);
    }
    SelectError::NoBoardInTime(msg)
}

fn detected(board: &Board, device: &Device) -> String {
    let pinned = if board.mac_source.is_some() {
        ", pinned by bench.local.toml"
    } else {
        ""
    };
    format!(
        "Detected {} on {} (MAC {}{pinned})",
        device.chip,
        device.port,
        device.mac.as_deref().unwrap_or("None")
    )
}

/// `vid:pid` in hex, as `bench.toml` validates it.
fn parse_usb_id(id: &str) -> Option<(u16, u16)> {
    let (vid, pid) = id.split_once(':')?;
    Some((
        u16::from_str_radix(vid, 16).ok()?,
        u16::from_str_radix(pid, 16).ok()?,
    ))
}

fn bad_usb_id(board: &Board, id: &str) -> SelectError {
    SelectError::PortRequired(format!(
        "{}: usb_id {id:?} is not 'vid:pid' in hex; pass --port",
        board.name
    ))
}

/// Pick the board the way `run` does: probe for a detectable board, else the undetected rules.
pub fn select(board: &Board, req: Request<'_>, env: &Env<'_>) -> Result<Device, SelectError> {
    let req = Request {
        port: req.port.filter(|p| !p.is_empty()),
        ..req
    };
    if board.detect {
        wait_for(board, req, env)
    } else {
        undetected(board, req, env)
    }
}

/// Block until exactly one port carries the board's USB identity. Never runs espflash. Several
/// matches fail at once: a serial number (`usb_serial`) or `--port` must tell them apart.
pub fn wait_for_usb(
    board: &Board,
    timeout: Option<f64>,
    env: &Env<'_>,
) -> Result<Device, SelectError> {
    let usb_id = board.usb_id.as_deref().unwrap_or_default();
    let (vid, pid) = parse_usb_id(usb_id).ok_or_else(|| bad_usb_id(board, usb_id))?;
    let deadline = timeout.map(|t| env.clock.now() + t);
    let mut asked = false;
    loop {
        let ports = env.ports.usb_ports(vid, pid, board.usb_serial.as_deref());
        match ports.as_slice() {
            [one] => {
                env.say
                    .info(&format!("Detected {} on {one} (USB {usb_id})", board.name));
                return Ok(Device {
                    port: one.clone(),
                    chip: normalize_chip(&board.chip),
                    mac: None,
                });
            }
            [] => {}
            many => {
                return Err(SelectError::PortRequired(format!(
                    "{} ports match USB {usb_id} ({}); set usb_serial for the board or pass --port",
                    many.len(),
                    many.join(", ")
                )));
            }
        }
        if !asked {
            env.say.info(&format!(
                "Please plug in the test device: {} (USB {usb_id})",
                board.name
            ));
            asked = true;
        }
        if deadline.is_some_and(|d| env.clock.now() >= d) {
            return Err(no_board(board, timeout, ""));
        }
        env.clock.sleep(POLL);
    }
}

/// A board with `detect = false`. Never runs espflash. Found by `--port`, else by its `usb_id`,
/// else `--port` is required.
///
/// Divergence from Python: an explicit `--port` for a board with a `usb_id` must carry that USB
/// identity (VID:PID, and the serial when `usb_serial` is set); a port whose identity differs
/// or cannot be read is refused, so a typo cannot flash the wrong board.
pub fn undetected(board: &Board, req: Request<'_>, env: &Env<'_>) -> Result<Device, SelectError> {
    let Some(port) = req.port else {
        if board.usb_id.is_some() {
            return wait_for_usb(board, req.timeout, env);
        }
        return Err(SelectError::PortRequired(format!(
            "{} cannot be detected; pick its port with --port",
            board.name
        )));
    };
    if let Some(usb_id) = board.usb_id.as_deref() {
        check_identity(board, port, usb_id, env)?;
    }
    env.say.info(&format!(
        "Using {port} for {} (not detected: {})",
        board.name, board.chip
    ));
    Ok(Device {
        port: port.to_string(),
        chip: normalize_chip(&board.chip),
        mac: None,
    })
}

fn describe(vid: u16, pid: u16, serial: Option<&str>) -> String {
    match serial {
        Some(s) => format!("USB {vid:04x}:{pid:04x} (serial {s})"),
        None => format!("USB {vid:04x}:{pid:04x}"),
    }
}

fn check_identity(
    board: &Board,
    port: &str,
    usb_id: &str,
    env: &Env<'_>,
) -> Result<(), SelectError> {
    let (vid, pid) = parse_usb_id(usb_id).ok_or_else(|| bad_usb_id(board, usb_id))?;
    let serial = board.usb_serial.as_deref();
    let expects = describe(vid, pid, serial);
    let refuse = |what: String| {
        SelectError::PortMismatch(format!(
            "{port} {what}, but {} expects {expects}; refusing to use it, pass the port of the {}",
            board.name, board.name
        ))
    };
    let Some(UsbId {
        vid: v,
        pid: p,
        serial: s,
    }) = env.ports.usb_identity(port)
    else {
        return Err(refuse("has a USB identity that cannot be read".into()));
    };
    let same = v == vid && p == pid && serial.is_none_or(|want| s.as_deref() == Some(want));
    if same {
        Ok(())
    } else {
        Err(refuse(format!(
            "is {}",
            match &s {
                Some(s) => format!("{} (serial {s})", describe(v, p, None)),
                None => describe(v, p, None),
            }
        )))
    }
}

/// Block until a matching board answers.
///
/// A port with the wrong chip is skipped until it disappears (board swapped). A port held by
/// another process is skipped while it stays held and never counts as a silent board; with
/// `port` given, that means waiting. A port where no chip answers is retried: a sleeping or
/// resetting board re-enumerates and may answer later. No probe starts at or after the deadline;
/// a probe already running may overrun it.
///
/// With `unique` (and neither `mac` nor `port` given) the first match is not enough: every
/// listed port is probed, and a second match is `AmbiguousBoard`. A match is returned only once
/// every other port is a wrong chip, so a busy or silent port blocks the decision until it
/// resolves or the deadline names it.
pub fn wait_for(board: &Board, req: Request<'_>, env: &Env<'_>) -> Result<Device, SelectError> {
    env.say
        .info(&format!("Checking for {} ({})...", board.name, board.chip));
    let deadline = req.timeout.map(|t| env.clock.now() + t);
    let past = || deadline.is_some_and(|d| env.clock.now() >= d);
    let mut asked = false;
    let mut hinted = false;
    let mut wrong_chip: BTreeSet<String> = BTreeSet::new();
    let mut busy: BTreeSet<String> = BTreeSet::new();
    // port -> the last error already reported
    let mut silent: BTreeMap<String, String> = BTreeMap::new();
    let guard = req.unique && board.mac.is_none() && req.port.is_none();
    // `guard` only: matches found so far, not probed again
    let mut matched: BTreeMap<String, Device> = BTreeMap::new();
    // Counted across all ports, as in Python: two silent ports are enough for the hint.
    let mut misses = 0u32;

    loop {
        let listed = match req.port {
            Some(p) => vec![p.to_string()],
            None => env.ports.candidates(),
        };
        let ports: Vec<String> = listed.into_iter().filter(|p| env.ports.exists(p)).collect();
        // Forget ports that went away, so a swapped or replugged board is probed again.
        wrong_chip.retain(|p| ports.contains(p));
        busy.retain(|p| ports.contains(p));
        matched.retain(|p, _| ports.contains(p));
        silent.retain(|p, _| ports.contains(p));
        let out_of_time = |matched: &BTreeMap<String, Device>,
                           wrong_chip: &BTreeSet<String>,
                           busy: &BTreeSet<String>| {
            let left: Vec<&String> = ports
                .iter()
                .filter(|p| !matched.contains_key(*p) && !wrong_chip.contains(*p))
                .collect();
            if !guard || left.is_empty() {
                return no_board(board, req.timeout, "");
            }
            let state: Vec<String> = left
                .iter()
                .map(|p| {
                    format!(
                        "{p} ({})",
                        if busy.contains(*p) {
                            "busy"
                        } else {
                            "no answer"
                        }
                    )
                })
                .collect();
            no_board(
                board,
                req.timeout,
                &format!("unresolved: {}", state.join(", ")),
            )
        };

        for p in &ports {
            if past() {
                return Err(out_of_time(&matched, &wrong_chip, &busy));
            }
            if wrong_chip.contains(p) || matched.contains_key(p) {
                continue;
            }
            let (device, error) = match env.prober.probe(p)? {
                ProbeOutcome::Found(d) => (Some(d), String::new()),
                ProbeOutcome::Failed(e) => (None, e),
            };
            if let Some(d) = &device
                && matches(board, d)
            {
                if guard {
                    matched.insert(p.clone(), d.clone());
                    continue;
                }
                env.say.info(&detected(board, d));
                return Ok(d.clone());
            }
            if error == BUSY {
                if busy.insert(p.clone()) {
                    env.say.warn(&format!(
                        "{p}: in use by another process — waiting until it is released"
                    ));
                }
                continue;
            }
            if busy.remove(p) {
                silent.remove(p);
            }
            if let Some(d) = device {
                wrong_chip.insert(p.clone());
                let pin = match &board.mac {
                    Some(mac) => format!(
                        "; pinned MAC {mac} ({})",
                        board.mac_source.as_deref().unwrap_or("bench.toml")
                    ),
                    None => String::new(),
                };
                env.say.warn(&format!(
                    "{p}: found {} (MAC {}), expected {}{pin} — swap the board",
                    d.chip,
                    d.mac.as_deref().unwrap_or("None"),
                    board.name
                ));
                continue;
            }
            misses += 1;
            if silent.get(p) != Some(&error) {
                env.say
                    .warn(&format!("{p}: no answer yet ({error}) — retrying"));
                silent.insert(p.clone(), error);
            }
            if misses >= 2 && !hinted {
                env.say.info(SLEEP_HINT);
                hinted = true;
            }
        }
        if matched.len() >= 2 {
            let names: Vec<&str> = matched.keys().map(String::as_str).collect();
            return Err(SelectError::AmbiguousBoard(format!(
                "{} {} boards attached ({}); pin one with `mac` in bench/bench.local.toml",
                matched.len(),
                board.chip,
                names.join(", ")
            )));
        }
        if matched.len() == 1
            && ports
                .iter()
                .all(|p| matched.contains_key(p) || wrong_chip.contains(p))
            && let Some(device) = matched.values().next()
        {
            env.say.info(&detected(board, device));
            return Ok(device.clone());
        }
        if ports.is_empty() && !asked {
            env.say
                .info(&format!("Please plug in the test device: {}", board.name));
            asked = true;
        }
        if past() {
            return Err(out_of_time(&matched, &wrong_chip, &busy));
        }
        env.clock.sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;

    use rustyfarian_cli::bench_config::ResetMode;
    use tempfile::TempDir;

    use super::*;

    /// A clock that only moves when `sleep` is called, so no test really waits.
    #[derive(Default)]
    struct FakeClock {
        now: Cell<f64>,
        sleeps: Cell<u32>,
    }

    impl FakeClock {
        fn advance(&self, s: f64) {
            self.now.set(self.now.get() + s);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> f64 {
            self.now.get()
        }
        fn sleep(&self, seconds: f64) {
            self.sleeps.set(self.sleeps.get() + 1);
            self.advance(seconds);
        }
    }

    /// Every line, `info` and `warn` alike, in order.
    #[derive(Default)]
    struct FakeSay(RefCell<Vec<String>>);

    impl Say for FakeSay {
        fn info(&self, msg: &str) {
            self.0.borrow_mut().push(msg.to_string());
        }
        fn warn(&self, msg: &str) {
            self.0.borrow_mut().push(msg.to_string());
        }
    }

    impl FakeSay {
        fn count(&self, needle: &str) -> usize {
            self.0
                .borrow()
                .iter()
                .filter(|l| l.contains(needle))
                .count()
        }
        fn only(&self, needle: &str) -> String {
            let lines = self.0.borrow();
            let hits: Vec<&String> = lines.iter().filter(|l| l.contains(needle)).collect();
            assert_eq!(hits.len(), 1, "{needle}: {lines:?}");
            hits[0].clone()
        }
    }

    struct FakePorts {
        candidates: Box<dyn Fn() -> Vec<String>>,
        usb: Box<dyn Fn() -> Vec<String>>,
        identities: HashMap<String, UsbId>,
    }

    impl FakePorts {
        fn listing(f: impl Fn() -> Vec<String> + 'static) -> Self {
            FakePorts {
                candidates: Box::new(f),
                usb: Box::new(Vec::new),
                identities: HashMap::new(),
            }
        }
        fn fixed(ports: &[String]) -> Self {
            let ports = ports.to_vec();
            Self::listing(move || ports.clone())
        }
        fn usb(f: impl Fn() -> Vec<String> + 'static) -> Self {
            FakePorts {
                usb: Box::new(f),
                ..Self::listing(Vec::new)
            }
        }
    }

    impl PortSource for FakePorts {
        fn candidates(&self) -> Vec<String> {
            (self.candidates)()
        }
        fn usb_ports(&self, _: u16, _: u16, _: Option<&str>) -> Vec<String> {
            (self.usb)()
        }
        fn usb_identity(&self, path: &str) -> Option<UsbId> {
            self.identities.get(path).cloned()
        }
    }

    type Answer = Result<ProbeOutcome, MissingTool>;
    struct FakeProber(Box<dyn Fn(&str) -> Answer>);

    impl FakeProber {
        fn new(f: impl Fn(&str) -> ProbeOutcome + 'static) -> Self {
            FakeProber(Box::new(move |p| Ok(f(p))))
        }
    }

    impl Prober for FakeProber {
        fn probe(&self, port: &str) -> Result<ProbeOutcome, MissingTool> {
            (self.0)(port)
        }
    }

    fn board(key: &str, chip: &str, name: &str) -> Board {
        Board {
            key: key.into(),
            chip: chip.into(),
            name: name.into(),
            mac: None,
            checks: vec![],
            build: vec![],
            flash: vec![],
            image: vec![],
            detect: true,
            baud: 115_200,
            reset: ResetMode::Rts,
            usb_id: None,
            usb_serial: None,
            mac_source: None,
            committed_mac: None,
            committed_baud: 115_200,
        }
    }

    fn s3() -> Board {
        board("s3", "esp32s3", "S3")
    }

    fn usb_board(serial: Option<&str>) -> Board {
        Board {
            detect: false,
            usb_id: Some("0403:6001".into()),
            usb_serial: serial.map(String::from),
            ..board("avr", "atmega328p", "Nano")
        }
    }

    fn dev(port: &str, chip: &str, mac: Option<&str>) -> Device {
        Device {
            port: port.into(),
            chip: chip.into(),
            mac: mac.map(String::from),
        }
    }

    fn found(p: &str, chip: &str) -> ProbeOutcome {
        ProbeOutcome::Found(dev(p, chip, None))
    }

    fn s3_at(p: &str) -> ProbeOutcome {
        found(p, "esp32s3")
    }

    fn silent(_: &str) -> ProbeOutcome {
        ProbeOutcome::Failed("Error: connection failed".into())
    }

    fn busy_outcome(_: &str) -> ProbeOutcome {
        ProbeOutcome::Failed(BUSY.into())
    }

    fn wrong_chip(p: &str) -> ProbeOutcome {
        found(p, "esp32c3")
    }

    /// Real files, because the loop checks that a port exists, as Python does.
    fn files(dir: &TempDir, names: &[&str]) -> Vec<String> {
        names
            .iter()
            .map(|n| {
                let p = dir.path().join(n);
                fs::write(&p, "").unwrap();
                p.to_string_lossy().into_owned()
            })
            .collect()
    }

    struct Rig {
        clock: FakeClock,
        say: FakeSay,
    }

    impl Rig {
        fn new() -> Self {
            Rig {
                clock: FakeClock::default(),
                say: FakeSay::default(),
            }
        }
        fn wait_for(
            &self,
            board: &Board,
            req: Request<'_>,
            ports: &FakePorts,
            prober: &FakeProber,
        ) -> Result<Device, SelectError> {
            wait_for(board, req, &self.env(ports, prober))
        }
        fn env<'a>(&'a self, ports: &'a FakePorts, prober: &'a FakeProber) -> Env<'a> {
            Env {
                ports,
                prober,
                clock: &self.clock,
                say: &self.say,
            }
        }
    }

    fn no_probe() -> FakeProber {
        FakeProber::new(|p| panic!("must not probe {p}"))
    }

    fn timeout(secs: f64) -> Request<'static> {
        Request {
            timeout: Some(secs),
            ..Request::default()
        }
    }

    fn unique() -> Request<'static> {
        Request {
            unique: true,
            ..Request::default()
        }
    }

    // -- matches, fmt_g ------------------------------------------------------------------------

    #[test]
    fn matches_chip_and_optional_mac() {
        let d = dev("p", "esp32s3", Some("dc:54:75:c8:12:34"));
        assert!(matches(&s3(), &d));
        let pinned = |mac: &str| Board {
            mac: Some(mac.into()),
            ..s3()
        };
        assert!(matches(&pinned("DC:54:75:C8:12:34"), &d));
        assert!(!matches(&pinned("00:00:00:00:00:00"), &d));
        assert!(!matches(&board("c3", "esp32c3", "C3"), &d));
    }

    #[test]
    fn the_committed_mac_is_never_matched() {
        let device_b = dev("p", "esp32s3", Some("bb:00:00:00:00:02"));
        // committed only: the board is not pinned, any MAC matches
        let committed_only = Board {
            committed_mac: Some("aa:00:00:00:00:01".into()),
            ..s3()
        };
        assert!(matches(&committed_only, &device_b));
        // pinned locally to A: a device with the committed MAC B does not match
        let local = Board {
            mac: Some("aa:00:00:00:00:01".into()),
            mac_source: Some("bench.local.toml".into()),
            committed_mac: Some("bb:00:00:00:00:02".into()),
            ..s3()
        };
        assert!(!matches(&local, &device_b));
    }

    #[test]
    fn a_device_without_a_mac_never_matches_a_pinned_mac() {
        let pinned = Board {
            mac: Some("dc:54:75:c8:12:34".into()),
            ..s3()
        };
        assert!(!matches(&pinned, &dev("p", "esp32s3", None)));
        assert!(matches(&s3(), &dev("p", "esp32s3", None)));
    }

    #[test]
    fn g_formatting_follows_python() {
        for (x, want) in [
            (1.0, "1"),
            (2.5, "2.5"),
            (0.25, "0.25"),
            (15.0, "15"),
            (30.0, "30"),
            (100_000.0, "100000"),
            (123_456.0, "123456"),
            (1_000_000.0, "1e+06"),
            (1_234_567.0, "1.23457e+06"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (0.1, "0.1"),
            (1e300, "1e+300"),
            (0.0, "0"),
        ] {
            assert_eq!(fmt_g(x), want, "{x}");
        }
        assert_eq!(fmt_g(f64::INFINITY), "inf");
    }

    // -- wait_for ------------------------------------------------------------------------------

    #[test]
    fn retries_a_silent_port_until_it_answers() {
        let dir = TempDir::new().unwrap();
        let port = files(&dir, &["usbmodem"]);
        let probes = Cell::new(0);
        let p = port[0].clone();
        let prober = FakeProber::new(move |_| {
            probes.set(probes.get() + 1);
            if probes.get() < 3 {
                silent("")
            } else {
                ProbeOutcome::Found(dev(&p, "esp32s3", Some("dc:54:75:c8:12:34")))
            }
        });
        let rig = Rig::new();
        let d = rig
            .wait_for(&s3(), Request::default(), &FakePorts::fixed(&port), &prober)
            .unwrap();
        assert_eq!(d.chip, "esp32s3");
        assert_eq!(rig.clock.sleeps.get(), 2); // three probes, two polls between them
    }

    #[test]
    fn skips_a_wrong_chip_until_replugged() {
        let dir = TempDir::new().unwrap();
        let port = files(&dir, &["usbmodem"]);
        let path = Path::new(&port[0]).to_path_buf();
        let calls = std::rc::Rc::new(Cell::new(0));
        let (c1, c2) = (calls.clone(), calls.clone());
        let listed = port[0].clone();
        let ports = FakePorts::listing(move || {
            // Replug after one probe: the port vanishes once, then returns with the right board.
            if c1.get() == 1 && path.exists() {
                fs::remove_file(&path).unwrap();
            } else if !path.exists() {
                fs::write(&path, "").unwrap();
            }
            vec![listed.clone()]
        });
        let prober = FakeProber::new(move |p| {
            c2.set(c2.get() + 1);
            found(p, if c2.get() == 1 { "esp32c3" } else { "esp32s3" })
        });
        let rig = Rig::new();
        let d = rig
            .wait_for(&s3(), Request::default(), &ports, &prober)
            .unwrap();
        assert_eq!(d.chip, "esp32s3");
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_busy_port_is_not_silent_and_is_warned_once() {
        let dir = TempDir::new().unwrap();
        let ports_list = files(&dir, &["usbmodem_s3", "usbserial_c3"]);
        let (held, free) = (ports_list[0].clone(), ports_list[1].clone());
        let counts: std::rc::Rc<RefCell<HashMap<String, u32>>> = std::rc::Rc::default();
        let seen = counts.clone();
        let held2 = held.clone();
        let prober = FakeProber::new(move |p| {
            let mut counts = counts.borrow_mut();
            let n = counts.entry(p.to_string()).or_default();
            *n += 1;
            if p == held2 {
                busy_outcome(p)
            } else if *n < 2 {
                // The C3 answers only on its second probe, as a resetting board would.
                silent(p)
            } else {
                found(p, "esp32c3")
            }
        });
        let rig = Rig::new();
        let d = rig
            .wait_for(
                &board("c3", "esp32c3", "C3"),
                Request::default(),
                &FakePorts::fixed(&ports_list),
                &prober,
            )
            .unwrap();
        assert_eq!(
            (d.chip.as_str(), d.port.as_str()),
            ("esp32c3", free.as_str())
        );
        assert_eq!(rig.say.count("in use by another process"), 1);
        assert_eq!(rig.say.count(SLEEP_HINT), 0);
        // re-checked each poll, never treated as silent: probed in both passes
        assert_eq!(seen.borrow()[&held], 2);
    }

    #[test]
    fn an_explicit_busy_port_waits_until_released() {
        let dir = TempDir::new().unwrap();
        let port = files(&dir, &["usbserial"]);
        let n = Cell::new(0);
        let prober = FakeProber::new(move |p| {
            n.set(n.get() + 1);
            if n.get() < 3 {
                busy_outcome(p)
            } else {
                found(p, "esp32c3")
            }
        });
        let rig = Rig::new();
        let req = Request {
            port: Some(&port[0]),
            ..Request::default()
        };
        let d = rig
            .wait_for(
                &board("c3", "esp32c3", "C3"),
                req,
                &FakePorts::fixed(&[]),
                &prober,
            )
            .unwrap();
        assert_eq!(d.port, port[0]);
        assert_eq!(rig.say.count("waiting until it is released"), 1);
    }

    #[test]
    fn a_missing_espflash_stops_at_once() {
        let dir = TempDir::new().unwrap();
        let port = files(&dir, &["a"]);
        let prober = FakeProber(Box::new(|_| {
            Err(MissingTool("cannot run 'espflash' (x)".into()))
        }));
        let rig = Rig::new();
        let err = rig
            .wait_for(&s3(), Request::default(), &FakePorts::fixed(&port), &prober)
            .unwrap_err();
        assert_eq!(
            err,
            SelectError::MissingTool("cannot run 'espflash' (x)".into())
        );
        assert_eq!(rig.clock.sleeps.get(), 0);
    }

    #[test]
    fn gives_up_after_the_timeout_in_every_situation() {
        type Pick = Option<fn(&str) -> ProbeOutcome>;
        let cases: [(&str, Pick); 4] = [
            ("no-port", None),
            ("silent", Some(silent)),
            ("busy", Some(busy_outcome)),
            ("wrong-chip", Some(wrong_chip)),
        ];
        for (name, answer) in cases {
            let dir = TempDir::new().unwrap();
            let port = files(&dir, &["usbmodem"]);
            let listed = if answer.is_none() { vec![] } else { port };
            let prober = FakeProber::new(move |p| answer.map_or_else(|| silent(p), |f| f(p)));
            let rig = Rig::new();
            let err = rig
                .wait_for(&s3(), timeout(1.0), &FakePorts::fixed(&listed), &prober)
                .unwrap_err();
            assert_eq!(
                err,
                SelectError::NoBoardInTime("no S3 (esp32s3) found within 1 s".into()),
                "{name}"
            );
            let now = rig.clock.now.get();
            assert!((1.0..=1.25).contains(&now), "{name}: {now}"); // the deadline, not a poll later
        }
    }

    /// A shared clock the prober closure can read, as Python's closures read `clock.now`.
    fn rig_rc() -> (std::rc::Rc<Rig>, TempDir, Vec<String>) {
        let dir = TempDir::new().unwrap();
        let port = files(&dir, &["usbmodem"]);
        (std::rc::Rc::new(Rig::new()), dir, port)
    }

    #[test]
    fn returns_a_board_that_shows_up_before_the_deadline() {
        let (rig, _dir, port) = rig_rc();
        let passes = Cell::new(0);
        let prober = FakeProber::new(move |p| {
            passes.set(passes.get() + 1);
            if passes.get() == 3 {
                s3_at(p)
            } else {
                ProbeOutcome::Failed("no answer".into())
            }
        });
        let d = rig
            .wait_for(&s3(), timeout(10.0), &FakePorts::fixed(&port), &prober)
            .unwrap();
        assert_eq!(d.chip, "esp32s3");
        assert_eq!(rig.clock.now.get(), 0.5);
    }

    #[test]
    fn returns_a_board_answering_on_a_pass_that_starts_before_the_deadline() {
        let (rig, _dir, port) = rig_rc();
        let r = rig.clone();
        // poll 0.25 and timeout 1.0: the fourth pass starts at t = 0.75, before the deadline
        let prober = FakeProber::new(move |p| {
            if r.clock.now() >= 0.75 {
                s3_at(p)
            } else {
                ProbeOutcome::Failed("no answer".into())
            }
        });
        let d = rig
            .wait_for(&s3(), timeout(1.0), &FakePorts::fixed(&port), &prober)
            .unwrap();
        assert_eq!(d.chip, "esp32s3");
    }

    #[test]
    fn does_not_probe_on_a_pass_that_starts_at_the_deadline() {
        let (rig, _dir, port) = rig_rc();
        let r = rig.clone();
        let probed_at = std::rc::Rc::new(RefCell::new(Vec::new()));
        let log = probed_at.clone();
        let prober = FakeProber::new(move |p| {
            log.borrow_mut().push(r.clock.now());
            // would answer on the pass starting exactly at t = 1.0, which must not happen
            if r.clock.now() >= 1.0 {
                s3_at(p)
            } else {
                ProbeOutcome::Failed("no answer".into())
            }
        });
        let err = rig
            .wait_for(&s3(), timeout(1.0), &FakePorts::fixed(&port), &prober)
            .unwrap_err();
        assert!(matches!(err, SelectError::NoBoardInTime(_)));
        assert_eq!(*probed_at.borrow(), [0.0, 0.25, 0.5, 0.75]);
    }

    #[test]
    fn stops_before_probing_the_remaining_ports_once_the_deadline_passes() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["usbmodem0", "usbmodem1", "usbmodem2"]);
        let rig = std::rc::Rc::new(Rig::new());
        let r = rig.clone();
        let probed = std::rc::Rc::new(RefCell::new(Vec::new()));
        let log = probed.clone();
        let prober = FakeProber::new(move |p| {
            log.borrow_mut().push(p.to_string());
            r.clock.advance(10.0); // a slow probe
            ProbeOutcome::Failed("no answer".into())
        });
        let err = rig
            .wait_for(&s3(), timeout(15.0), &FakePorts::fixed(&ports), &prober)
            .unwrap_err();
        assert_eq!(
            err,
            SelectError::NoBoardInTime("no S3 (esp32s3) found within 15 s".into())
        );
        // t = 0 and t = 10 start a probe; t = 20 is past the deadline
        assert_eq!(*probed.borrow(), ports[..2]);
    }

    #[test]
    fn without_a_timeout_it_keeps_waiting() {
        let (rig, _dir, port) = rig_rc();
        let r = rig.clone();
        // An hour of fake time passes before the board answers.
        let prober = FakeProber::new(move |p| {
            if r.clock.now() >= 3600.0 {
                s3_at(p)
            } else {
                ProbeOutcome::Failed("no answer".into())
            }
        });
        let d = rig
            .wait_for(&s3(), Request::default(), &FakePorts::fixed(&port), &prober)
            .unwrap();
        assert_eq!(d.chip, "esp32s3");
        assert!(rig.clock.now.get() >= 3600.0);
    }

    // -- wait_for_usb / undetected -------------------------------------------------------------

    #[test]
    fn usb_waits_until_the_board_appears() {
        let calls = Cell::new(0);
        let ports = FakePorts::usb(move || {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                vec![]
            } else {
                vec!["/dev/cu.usbserial-AQ01L7M0".into()]
            }
        });
        let rig = Rig::new();
        let d = wait_for_usb(&usb_board(None), None, &rig.env(&ports, &no_probe())).unwrap();
        assert_eq!(
            (d.port.as_str(), d.chip.as_str(), d.mac),
            ("/dev/cu.usbserial-AQ01L7M0", "atmega328p", None)
        );
        assert_eq!(rig.clock.sleeps.get(), 2);
        assert_eq!(rig.say.count("Please plug in the test device"), 1);
    }

    #[test]
    fn usb_refuses_to_guess_between_matches_even_with_a_timeout() {
        let ports = FakePorts::usb(|| vec!["/dev/a".into(), "/dev/b".into()]);
        let rig = Rig::new();
        let err =
            wait_for_usb(&usb_board(None), Some(60.0), &rig.env(&ports, &no_probe())).unwrap_err();
        let SelectError::PortRequired(msg) = err else {
            panic!("{err:?}");
        };
        assert!(msg.contains("usb_serial"), "{msg}");
        assert!(msg.contains("/dev/a, /dev/b"), "{msg}");
        assert_eq!(rig.clock.sleeps.get(), 0);
    }

    #[test]
    fn usb_gives_up_after_the_timeout() {
        let ports = FakePorts::usb(Vec::new);
        let rig = Rig::new();
        let err =
            wait_for_usb(&usb_board(None), Some(2.0), &rig.env(&ports, &no_probe())).unwrap_err();
        assert_eq!(
            err,
            SelectError::NoBoardInTime("no Nano (atmega328p) found within 2 s".into())
        );
        assert!((2.0..=2.25).contains(&rig.clock.now.get()));
    }

    #[test]
    fn usb_returns_a_board_plugged_in_before_the_deadline() {
        let rig = std::rc::Rc::new(Rig::new());
        let r = rig.clone();
        let ports = FakePorts::usb(move || {
            if r.clock.now() >= 0.5 {
                vec!["/dev/cu.usbserial-1".into()]
            } else {
                vec![]
            }
        });
        let d = wait_for_usb(&usb_board(None), Some(5.0), &rig.env(&ports, &no_probe())).unwrap();
        assert_eq!(d.port, "/dev/cu.usbserial-1");
    }

    #[test]
    fn an_undetected_board_needs_a_port_or_a_usb_id() {
        let rig = Rig::new();
        let ports = FakePorts::fixed(&["/dev/only-port".into()]);
        let bare = Board {
            detect: false,
            ..board("avr", "atmega328p", "Nano")
        };
        let err = undetected(&bare, Request::default(), &rig.env(&ports, &no_probe())).unwrap_err();
        assert_eq!(
            err,
            SelectError::PortRequired("Nano cannot be detected; pick its port with --port".into())
        );
    }

    #[test]
    fn an_undetected_board_without_usb_id_takes_the_given_port_as_is() {
        let rig = Rig::new();
        let ports = FakePorts::fixed(&[]);
        let bare = Board {
            detect: false,
            ..board("avr", "atmega328p", "Nano")
        };
        let req = Request {
            port: Some("/dev/x"),
            ..Request::default()
        };
        let d = undetected(&bare, req, &rig.env(&ports, &no_probe())).unwrap();
        assert_eq!(d, dev("/dev/x", "atmega328p", None));
        assert_eq!(
            rig.say.only("Using"),
            "Using /dev/x for Nano (not detected: atmega328p)"
        );
    }

    fn with_identity(port: &str, vid: u16, pid: u16, serial: Option<&str>) -> FakePorts {
        let mut ports = FakePorts::fixed(&[]);
        ports.identities.insert(
            port.into(),
            UsbId {
                vid,
                pid,
                serial: serial.map(String::from),
            },
        );
        ports
    }

    fn select_with_port(
        board: &Board,
        port: &str,
        ports: &FakePorts,
    ) -> Result<Device, SelectError> {
        let rig = Rig::new();
        let req = Request {
            port: Some(port),
            ..Request::default()
        };
        select(board, req, &rig.env(ports, &no_probe()))
    }

    #[test]
    fn an_explicit_port_with_the_boards_usb_identity_is_accepted() {
        let ports = with_identity("/dev/p", 0x0403, 0x6001, Some("AQ01L7M0"));
        assert!(select_with_port(&usb_board(None), "/dev/p", &ports).is_ok());
        assert!(select_with_port(&usb_board(Some("AQ01L7M0")), "/dev/p", &ports).is_ok());
    }

    #[test]
    fn an_explicit_port_with_another_vid_pid_is_refused_naming_both_sides() {
        let ports = with_identity("/dev/p", 0x10c4, 0xea60, Some("0001"));
        let err = select_with_port(&usb_board(None), "/dev/p", &ports).unwrap_err();
        let SelectError::PortMismatch(msg) = err else {
            panic!("{err:?}");
        };
        assert!(
            msg.starts_with("/dev/p is USB 10c4:ea60 (serial 0001)"),
            "{msg}"
        );
        assert!(msg.contains("Nano expects USB 0403:6001"), "{msg}");
        assert!(msg.contains("refusing"), "{msg}");
    }

    #[test]
    fn an_explicit_port_with_another_serial_is_refused() {
        let ports = with_identity("/dev/p", 0x0403, 0x6001, Some("OTHER"));
        let err = select_with_port(&usb_board(Some("AQ01L7M0")), "/dev/p", &ports).unwrap_err();
        let SelectError::PortMismatch(msg) = err else {
            panic!("{err:?}");
        };
        assert!(msg.contains("serial AQ01L7M0"), "{msg}");
        // a port with no serial at all cannot be the pinned one either
        let bare = with_identity("/dev/p", 0x0403, 0x6001, None);
        assert!(matches!(
            select_with_port(&usb_board(Some("AQ01L7M0")), "/dev/p", &bare),
            Err(SelectError::PortMismatch(_))
        ));
    }

    #[test]
    fn an_explicit_port_whose_identity_cannot_be_read_is_refused() {
        let err = select_with_port(&usb_board(None), "/dev/p", &FakePorts::fixed(&[])).unwrap_err();
        let SelectError::PortMismatch(msg) = err else {
            panic!("{err:?}");
        };
        assert!(
            msg.starts_with("/dev/p has a USB identity that cannot be read"),
            "{msg}"
        );
        assert!(msg.contains("Nano expects USB 0403:6001"), "{msg}");
    }

    // -- unique --------------------------------------------------------------------------------

    #[test]
    fn unique_two_matches_are_ambiguous_naming_both_ports_sorted_without_sleeping() {
        let dir = TempDir::new().unwrap();
        let listed = files(&dir, &["b", "a"]);
        let (b, a) = (listed[0].clone(), listed[1].clone());
        let rig = Rig::new();
        let err = rig
            .wait_for(
                &s3(),
                unique(),
                &FakePorts::fixed(&listed),
                &FakeProber::new(s3_at),
            )
            .unwrap_err();
        let SelectError::AmbiguousBoard(msg) = err else {
            panic!("{err:?}");
        };
        assert!(msg.contains(&a) && msg.contains(&b), "{msg}");
        assert!(msg.find(&a) < msg.find(&b), "sorted: {msg}");
        assert!(msg.contains("bench.local.toml"), "{msg}");
        assert!(msg.contains("`mac`"), "{msg}");
        assert_eq!(rig.clock.sleeps.get(), 0);
    }

    fn logging(
        f: impl Fn(&str) -> ProbeOutcome + 'static,
    ) -> (FakeProber, std::rc::Rc<RefCell<Vec<String>>>) {
        let log = std::rc::Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        (
            FakeProber::new(move |p| {
                l.borrow_mut().push(p.to_string());
                f(p)
            }),
            log,
        )
    }

    #[test]
    fn unique_probes_every_port_in_the_pass_before_deciding() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let (prober, log) = logging(s3_at);
        let rig = Rig::new();
        let err = rig
            .wait_for(&s3(), unique(), &FakePorts::fixed(&ports), &prober)
            .unwrap_err();
        assert!(matches!(err, SelectError::AmbiguousBoard(_)));
        assert_eq!(*log.borrow(), ports);
    }

    #[test]
    fn unique_one_match_and_a_wrong_chip_returns_the_match() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let m = ports[0].clone();
        let prober = FakeProber::new(move |p| if p == m { s3_at(p) } else { wrong_chip(p) });
        let rig = Rig::new();
        let d = rig
            .wait_for(&s3(), unique(), &FakePorts::fixed(&ports), &prober)
            .unwrap();
        assert_eq!(d.port, ports[0]);
    }

    #[test]
    fn unique_a_single_board_alone_is_returned() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a"]);
        let rig = Rig::new();
        let d = rig
            .wait_for(
                &s3(),
                unique(),
                &FakePorts::fixed(&ports),
                &FakeProber::new(s3_at),
            )
            .unwrap();
        assert_eq!(d.port, ports[0]);
    }

    #[test]
    fn unique_a_pinned_mac_picks_its_board_among_same_chip_boards() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let pinned = Board {
            mac: Some("BB:00:00:00:00:02".into()),
            ..s3()
        };
        let (a, b) = (ports[0].clone(), ports[1].clone());
        let prober = FakeProber::new(move |p| {
            let mac = if p == a {
                "aa:00:00:00:00:01"
            } else {
                "bb:00:00:00:00:02"
            };
            ProbeOutcome::Found(dev(p, "esp32s3", Some(mac)))
        });
        let rig = Rig::new();
        let d = rig
            .wait_for(&pinned, unique(), &FakePorts::fixed(&ports), &prober)
            .unwrap();
        assert_eq!(d.port, b);
    }

    #[test]
    fn unique_an_explicit_port_applies_no_rule() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let (prober, log) = logging(s3_at);
        let rig = Rig::new();
        let req = Request {
            port: Some(&ports[1]),
            unique: true,
            ..Request::default()
        };
        let d = rig
            .wait_for(&s3(), req, &FakePorts::fixed(&ports), &prober)
            .unwrap();
        assert_eq!(d.port, ports[1]);
        assert_eq!(*log.borrow(), [ports[1].clone()]);
    }

    #[test]
    fn without_unique_the_first_match_wins_and_the_rest_is_not_probed() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let (prober, log) = logging(s3_at);
        let rig = Rig::new();
        let d = rig
            .wait_for(
                &s3(),
                Request::default(),
                &FakePorts::fixed(&ports),
                &prober,
            )
            .unwrap();
        assert_eq!(d.port, ports[0]);
        assert_eq!(*log.borrow(), [ports[0].clone()]);
    }

    #[test]
    fn unique_an_unresolved_port_keeps_polling_until_the_deadline_and_is_named() {
        for (answer, reason) in [
            (busy_outcome as fn(&str) -> ProbeOutcome, "busy"),
            (silent, "no answer"),
        ] {
            let dir = TempDir::new().unwrap();
            let ports = files(&dir, &["a", "b"]);
            let m = ports[0].clone();
            let prober = FakeProber::new(move |p| if p == m { s3_at(p) } else { answer(p) });
            let rig = Rig::new();
            let req = Request {
                timeout: Some(2.0),
                unique: true,
                ..Request::default()
            };
            let err = rig
                .wait_for(&s3(), req, &FakePorts::fixed(&ports), &prober)
                .unwrap_err();
            let SelectError::NoBoardInTime(msg) = err else {
                panic!("{err:?}");
            };
            assert!(msg.starts_with("no S3 (esp32s3) found within 2 s"), "{msg}");
            assert!(msg.contains(&format!("{} ({reason})", ports[1])), "{msg}");
            assert!(!msg.contains(&ports[0]), "{msg}");
            assert!(rig.clock.sleeps.get() > 0);
        }
    }

    #[test]
    fn unique_returns_once_the_unresolved_port_turns_out_to_be_another_chip() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let (m, stray_probes) = (ports[0].clone(), Cell::new(0));
        let prober = FakeProber::new(move |p| {
            if p == m {
                return s3_at(p);
            }
            stray_probes.set(stray_probes.get() + 1);
            if stray_probes.get() < 3 {
                silent(p)
            } else {
                wrong_chip(p)
            }
        });
        let rig = Rig::new();
        let req = Request {
            timeout: Some(60.0),
            unique: true,
            ..Request::default()
        };
        let d = rig
            .wait_for(&s3(), req, &FakePorts::fixed(&ports), &prober)
            .unwrap();
        assert_eq!(d.port, ports[0]);
        assert_eq!(rig.clock.sleeps.get(), 2); // the stray was probed three times
    }

    #[test]
    fn unique_a_matched_port_is_not_probed_again_on_later_passes() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let (m, stray) = (ports[0].clone(), ports[1].clone());
        let n = Cell::new(0);
        let (prober, log) = logging(move |p| {
            if p == m {
                return s3_at(p);
            }
            n.set(n.get() + 1);
            if n.get() < 3 {
                silent(p)
            } else {
                wrong_chip(p)
            }
        });
        let rig = Rig::new();
        let req = Request {
            timeout: Some(60.0),
            unique: true,
            ..Request::default()
        };
        rig.wait_for(&s3(), req, &FakePorts::fixed(&ports), &prober)
            .unwrap();
        let log = log.borrow();
        assert_eq!(log.iter().filter(|p| **p == ports[0]).count(), 1);
        assert_eq!(log.iter().filter(|p| **p == stray).count(), 3);
    }

    #[test]
    fn unique_a_matched_port_that_disappears_is_probed_again_when_it_returns() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let (replugged, other) = (ports[0].clone(), ports[1].clone());
        let passes = std::rc::Rc::new(Cell::new(0));
        let (p1, p2) = (passes.clone(), passes.clone());
        let (path, listed) = (replugged.clone(), ports.clone());
        let fake_ports = FakePorts::listing(move || {
            p1.set(p1.get() + 1);
            match p1.get() {
                2 => fs::remove_file(&path).unwrap(), // unplugged between passes
                3 => fs::write(&path, "").unwrap(),   // and plugged back in
                _ => {}
            }
            listed.clone()
        });
        let r2 = replugged.clone();
        let (prober, log) = logging(move |p| {
            if p == other && p2.get() < 3 {
                silent(p) // keeps the pass unresolved, so more passes happen
            } else if p == other {
                wrong_chip(p)
            } else {
                assert_eq!(p, r2);
                s3_at(p)
            }
        });
        let rig = Rig::new();
        let req = Request {
            timeout: Some(60.0),
            unique: true,
            ..Request::default()
        };
        let d = rig.wait_for(&s3(), req, &fake_ports, &prober).unwrap();
        assert_eq!(d.port, replugged);
        // once before it vanished, once after it returned
        assert_eq!(log.borrow().iter().filter(|p| **p == replugged).count(), 2);
    }

    // -- messages ------------------------------------------------------------------------------

    const MAC: &str = "dc:54:75:c8:12:34";

    #[test]
    fn the_detection_line_names_bench_local_toml_only_when_it_pinned_the_mac() {
        for unique in [false, true] {
            for (mac_source, pinned) in [(Some("bench.local.toml"), true), (None, false)] {
                let dir = TempDir::new().unwrap();
                let ports = files(&dir, &["a"]);
                let b = Board {
                    mac: Some(MAC.into()),
                    mac_source: mac_source.map(String::from),
                    ..s3()
                };
                let prober = FakeProber::new(|p| ProbeOutcome::Found(dev(p, "esp32s3", Some(MAC))));
                let rig = Rig::new();
                let req = Request {
                    unique,
                    ..Request::default()
                };
                rig.wait_for(&b, req, &FakePorts::fixed(&ports), &prober)
                    .unwrap();
                let line = rig.say.only("Detected");
                assert!(line.contains(MAC), "{line}");
                assert_eq!(
                    line.contains("pinned by bench.local.toml"),
                    pinned,
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn the_detection_line_of_an_unpinned_board_is_unchanged() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a"]);
        let prober = FakeProber::new(|p| ProbeOutcome::Found(dev(p, "esp32s3", Some(MAC))));
        let rig = Rig::new();
        rig.wait_for(&s3(), unique(), &FakePorts::fixed(&ports), &prober)
            .unwrap();
        let line = rig.say.only("Detected");
        assert!(!line.contains("pinned"), "{line}");
        assert_eq!(
            line,
            format!("Detected esp32s3 on {} (MAC {MAC})", ports[0])
        );
    }

    #[test]
    fn the_wrong_mac_warning_names_the_pinned_mac_and_where_it_came_from() {
        for mac_source in [Some("bench.local.toml"), None] {
            let dir = TempDir::new().unwrap();
            let ports = files(&dir, &["a"]);
            let pinned = "00:11:22:33:44:55";
            let b = Board {
                mac: Some(pinned.into()),
                mac_source: mac_source.map(String::from),
                ..s3()
            };
            let prober = FakeProber::new(|p| ProbeOutcome::Found(dev(p, "esp32s3", Some(MAC))));
            let rig = Rig::new();
            let err = rig
                .wait_for(&b, timeout(5.0), &FakePorts::fixed(&ports), &prober)
                .unwrap_err();
            assert!(matches!(err, SelectError::NoBoardInTime(_)));
            let warning = rig.say.only("swap the board");
            assert!(
                warning.contains(&format!("pinned MAC {pinned}")),
                "{warning}"
            );
            assert!(
                warning.contains(mac_source.unwrap_or("bench.toml")),
                "{warning}"
            );
            assert_eq!(warning.contains("bench.local.toml"), mac_source.is_some());
        }
    }

    #[test]
    fn the_wrong_chip_warning_has_no_pin_note_without_a_mac() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a"]);
        let rig = Rig::new();
        rig.wait_for(
            &s3(),
            timeout(5.0),
            &FakePorts::fixed(&ports),
            &FakeProber::new(wrong_chip),
        )
        .unwrap_err();
        assert!(!rig.say.only("swap the board").contains("pinned MAC"));
    }

    #[test]
    fn the_sleep_hint_counts_misses_across_ports_once() {
        let dir = TempDir::new().unwrap();
        let ports = files(&dir, &["a", "b"]);
        let rig = Rig::new();
        // Two silent ports: the second miss of the first pass already triggers the hint.
        rig.wait_for(
            &s3(),
            timeout(1.0),
            &FakePorts::fixed(&ports),
            &FakeProber::new(silent),
        )
        .unwrap_err();
        assert_eq!(rig.say.count(SLEEP_HINT), 1);
    }

    #[test]
    fn nothing_attached_asks_once_to_plug_in() {
        let rig = Rig::new();
        rig.wait_for(&s3(), timeout(1.0), &FakePorts::fixed(&[]), &no_probe())
            .unwrap_err();
        assert_eq!(rig.say.count("Please plug in the test device: S3"), 1);
    }
}

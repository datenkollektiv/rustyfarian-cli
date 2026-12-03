//! Ask `espflash board-info` which chip answers on a port: a port of `device.py`'s `probe`,
//! `probe_error`, `parse_board_info` and `normalize_chip`.
//!
//! espflash stays a subprocess (VISION). Its exit code is ignored: success means a `Chip type:`
//! line could be parsed, as in Python, because espflash exits non-zero on some good reads.

use std::fmt;
use std::io::{self, ErrorKind, Read};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// How long `espflash board-info` may take before a probe gives up (Python's `PROBE_TIMEOUT`).
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often the child is checked while waiting.
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Once the child is gone: how long a reader thread may take to drain its pipe.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// What `probe_error` says for a port another process holds.
pub const BUSY: &str = "port held by another process";
const BUSY_MARKERS: [&str; 2] = ["unable to acquire exclusive lock", "resource busy"];

/// A board that answered on `port`; `chip` is normalised, `mac` lowercase when espflash printed one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub port: String,
    pub chip: String,
    pub mac: Option<String>,
}

/// What one probe of one port found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    Found(Device),
    /// espflash's condensed error (or `BUSY`); the port may still answer later.
    Failed(String),
}

/// A required external program cannot be run; no later probe can fare better.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingTool(pub String);

impl fmt::Display for MissingTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MissingTool {}

pub trait Prober {
    fn probe(&self, port: &str) -> Result<ProbeOutcome, MissingTool>;
}

/// `ESP32-S3`, `esp32s3 (revision v0.2)` -> `esp32s3`.
pub fn normalize_chip(raw: &str) -> String {
    raw.split('(')
        .next()
        .unwrap_or("")
        .trim()
        .to_lowercase()
        .replace('-', "")
}

/// Chip and MAC of `espflash board-info` output; either may be missing.
pub fn parse_board_info(text: &str) -> (Option<String>, Option<String>) {
    let chip = text
        .split_once("Chip type:")
        .map(|(_, rest)| rest.trim_start())
        .and_then(|rest| rest.lines().next())
        .map(normalize_chip)
        .filter(|c| !c.is_empty());
    let mac = parse_mac(text);
    (chip, mac)
}

/// Python's `re.search(r"MAC address:\s*([0-9A-Fa-f:]{17})")`: the first occurrence anywhere in
/// the text that is followed by 17 hex-or-colon characters; malformed ones are skipped.
fn parse_mac(text: &str) -> Option<String> {
    text.split("MAC address:").skip(1).find_map(|rest| {
        rest.trim_start()
            .get(..17)
            .filter(|m| m.bytes().all(|c| c.is_ascii_hexdigit() || c == b':'))
            .map(str::to_lowercase)
    })
}

/// espflash's failure output condensed to one line; `BUSY` for a locked port.
pub fn probe_error(text: &str) -> String {
    let lowered = text.to_lowercase();
    if BUSY_MARKERS.iter().any(|m| lowered.contains(m)) {
        return BUSY.to_string();
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let last_error = lines
        .iter()
        .rev()
        .find(|l| l.to_lowercase().contains("error"));
    last_error
        .or(lines.last())
        .map_or("no output", |l| l)
        .to_string()
}

/// `cannot run 'espflash' (<reason>)`, with the install hint only for a missing binary.
fn missing_tool(e: &io::Error) -> MissingTool {
    let shown = e.to_string();
    // Python prints `strerror` alone; Rust appends ` (os error N)`.
    let reason = shown
        .rsplit_once(" (os error ")
        .map_or(shown.as_str(), |(head, _)| head);
    let mut msg = format!("cannot run 'espflash' ({reason})");
    if e.kind() == ErrorKind::NotFound {
        msg.push_str("; install it with `cargo install espflash`");
    }
    MissingTool(msg)
}

enum Ran {
    /// stdout followed by stderr, as Python concatenates them.
    Text(String),
    TimedOut,
}

fn drain<R: Read + Send + 'static>(mut pipe: R) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        // A read error ends the capture; what arrived so far is still useful.
        let _ = pipe.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    rx
}

/// Run `cmd` with both streams captured and no stdin. Both pipes are drained on threads, so a
/// chatty child cannot block on a full pipe; a child past `timeout` is killed.
fn run_captured(mut cmd: Command, timeout: Duration) -> io::Result<Ran> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(e) => {
                // Do not leave a running espflash holding the port.
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(Ran::TimedOut);
        }
        thread::sleep(POLL_INTERVAL);
    }
    let collect = |rx: Option<mpsc::Receiver<Vec<u8>>>| {
        rx.and_then(|rx| rx.recv_timeout(DRAIN_GRACE).ok())
            .unwrap_or_default()
    };
    let mut bytes = collect(out);
    bytes.extend(collect(err));
    Ok(Ran::Text(String::from_utf8_lossy(&bytes).into_owned()))
}

/// The real thing: `espflash board-info --port P --non-interactive`.
pub struct EspflashProber;

impl Prober for EspflashProber {
    fn probe(&self, port: &str) -> Result<ProbeOutcome, MissingTool> {
        let mut cmd = crate::proc::command("espflash");
        cmd.args(["board-info", "--port", port, "--non-interactive"])
            // espflash accepts only the literal "true"/"false" here.
            .env("ESPFLASH_SKIP_UPDATE_CHECK", "true");
        match run_captured(cmd, PROBE_TIMEOUT) {
            Err(e) => Err(missing_tool(&e)),
            Ok(Ran::TimedOut) => Ok(ProbeOutcome::Failed(
                "espflash board-info timed out".to_string(),
            )),
            Ok(Ran::Text(text)) => {
                let (chip, mac) = parse_board_info(&text);
                Ok(match chip {
                    Some(chip) => ProbeOutcome::Found(Device {
                        port: port.to_string(),
                        chip,
                        mac,
                    }),
                    None => ProbeOutcome::Failed(probe_error(&text)),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOARD_INFO: &str = "
[2026-11-05T10:00:00Z INFO ] Serial port: '/dev/cu.usbmodem2101'
[2026-11-05T10:00:00Z INFO ] Connecting...
[2026-11-05T10:00:01Z INFO ] Using flash stub
Chip type:         esp32s3 (revision v0.2)
Crystal frequency: 40 MHz
Flash size:        16MB
Features:          WiFi, BLE
MAC address:       DC:54:75:C8:12:34
";

    #[test]
    fn board_info_gives_chip_and_lowercase_mac() {
        assert_eq!(
            parse_board_info(BOARD_INFO),
            (Some("esp32s3".into()), Some("dc:54:75:c8:12:34".into()))
        );
        assert_eq!(parse_board_info("Error: no device"), (None, None));
    }

    #[test]
    fn a_chip_without_a_mac_and_a_short_mac() {
        assert_eq!(
            parse_board_info("Chip type: ESP32-C3\n"),
            (Some("esp32c3".into()), None)
        );
        assert_eq!(parse_board_info("MAC address: dc:54\n").1, None);
    }

    #[test]
    fn the_mac_is_found_anywhere_and_the_first_valid_one_wins() {
        let mac = |t: &str| parse_board_info(t).1;
        assert_eq!(
            mac("   MAC address: AA:BB:CC:DD:EE:01\n").as_deref(),
            Some("aa:bb:cc:dd:ee:01")
        );
        assert_eq!(
            mac("[INFO] MAC address: AA:BB:CC:DD:EE:02").as_deref(),
            Some("aa:bb:cc:dd:ee:02")
        );
        assert_eq!(
            mac("MAC address: nonsense\nMAC address: AA:BB:CC:DD:EE:03\n").as_deref(),
            Some("aa:bb:cc:dd:ee:03")
        );
        assert_eq!(mac("MAC address: nonsense\n"), None);
    }

    #[test]
    fn chips_are_normalised() {
        assert_eq!(normalize_chip("ESP32-S3"), "esp32s3");
        assert_eq!(normalize_chip("esp32c3 (revision v0.4)"), "esp32c3");
    }

    const ESPFLASH_BUSY: &str = "
[2026-11-06T20:38:50Z INFO ] Serial port: '/dev/cu.usbserial-110'
[2026-11-06T20:38:50Z INFO ] Connecting...
Error:   x Failed to open serial port /dev/cu.usbserial-110
  ├─▶ Error while connecting to device
  ╰─▶ Unable to acquire exclusive lock on serial port
";

    #[test]
    fn a_locked_port_is_busy_and_other_failures_keep_their_last_error() {
        assert_eq!(probe_error(ESPFLASH_BUSY), BUSY);
        assert_eq!(
            probe_error("Error: Device or resource busy (os error 16)"),
            BUSY
        );
        assert_eq!(
            probe_error("x\nError: connection failed\n"),
            "Error: connection failed"
        );
        assert_eq!(probe_error("first\nlast line\n"), "last line");
        assert_eq!(probe_error(""), "no output");
    }

    #[test]
    fn a_missing_binary_gets_the_install_hint_and_an_unrunnable_one_does_not() {
        let missing = missing_tool(&io::Error::from_raw_os_error(2));
        assert!(
            missing.0.starts_with("cannot run 'espflash' ("),
            "{missing}"
        );
        assert!(!missing.0.contains("os error"), "{missing}");
        assert!(
            missing
                .0
                .ends_with("; install it with `cargo install espflash`")
        );
        let denied = missing_tool(&io::Error::from_raw_os_error(13));
        assert!(denied.0.starts_with("cannot run 'espflash' ("));
        assert!(!denied.0.contains("cargo install"));
    }

    #[cfg(unix)]
    #[test]
    fn a_slow_child_is_killed_at_the_timeout() {
        let mut cmd = crate::proc::command("sh");
        cmd.args(["-c", "sleep 30"]);
        let start = Instant::now();
        let ran = run_captured(cmd, Duration::from_millis(200)).unwrap();
        assert!(matches!(ran, Ran::TimedOut));
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn output_is_stdout_then_stderr_and_a_big_one_does_not_block() {
        let mut cmd = crate::proc::command("sh");
        cmd.args([
            "-c",
            "echo err >&2; head -c 300000 /dev/zero | tr '\\0' x; echo",
        ]);
        let Ran::Text(text) = run_captured(cmd, Duration::from_secs(20)).unwrap() else {
            panic!("timed out");
        };
        assert!(text.ends_with("err\n"));
        assert!(text.len() > 300_000);
    }
}

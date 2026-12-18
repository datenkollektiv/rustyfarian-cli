//! `board` subcommands: talk to the attached board through `espflash`.

use std::ffi::OsStr;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};

use anyhow::Context;

/// Operating systems with distinct USB serial naming rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Mac,
    Linux,
    Other,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(target_os = "linux") {
            Os::Linux
        } else {
            Os::Other
        }
    }
}

/// Outcome of port selection.
#[derive(Debug, PartialEq, Eq)]
pub enum PortChoice {
    /// `ESPFLASH_PORT`, used verbatim without scanning.
    Explicit(PathBuf),
    /// Exactly one USB serial port was detected.
    Single(PathBuf),
    Zero,
    Several(Vec<PathBuf>),
}

const MACOS_CU: [&str; 4] = [
    "cu.usbmodem",
    "cu.usbserial",
    "cu.SLAB_USBtoUART",
    "cu.wchusbserial",
];
const MACOS_TTY: [&str; 4] = [
    "tty.usbmodem",
    "tty.usbserial",
    "tty.SLAB_USBtoUART",
    "tty.wchusbserial",
];
const LINUX: [&str; 2] = ["ttyUSB", "ttyACM"];

fn scan(dev_dir: &Path, prefixes: &[&str]) -> Vec<PathBuf> {
    // A missing or unreadable directory means "no ports", as the shell glob did.
    let Ok(entries) = std::fs::read_dir(dev_dir) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        // Device names are ASCII; a non-UTF-8 name cannot match a prefix, so skip it.
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| prefixes.iter().any(|p| n.starts_with(p)))
        })
        .map(|e| e.path())
        // `exists` follows symlinks, so a dangling link is excluded like `[ -e ]` did.
        .filter(|p| p.exists())
        .collect();
    found.sort();
    found.dedup();
    found
}

/// USB serial device candidates under `dev_dir`, sorted.
pub fn candidates(os: Os, dev_dir: &Path) -> Vec<PathBuf> {
    match os {
        Os::Mac => {
            let cu = scan(dev_dir, &MACOS_CU);
            // tty.* is the same device as cu.*; only fall back when no cu.* exists.
            if cu.is_empty() {
                scan(dev_dir, &MACOS_TTY)
            } else {
                cu
            }
        }
        Os::Linux => scan(dev_dir, &LINUX),
        Os::Other => Vec::new(),
    }
}

/// Pick the port: a non-empty override wins and skips the scan entirely.
pub fn choose_port(espflash_port: Option<&OsStr>, os: Os, dev_dir: &Path) -> PortChoice {
    if let Some(port) = espflash_port.filter(|p| !p.is_empty()) {
        return PortChoice::Explicit(PathBuf::from(port));
    }
    let mut found = candidates(os, dev_dir);
    match found.len() {
        0 => PortChoice::Zero,
        1 => PortChoice::Single(found.remove(0)),
        _ => PortChoice::Several(found),
    }
}

fn advice(choice: &PortChoice) -> Option<String> {
    match choice {
        PortChoice::Zero => Some(
            "Note: no USB serial port detected; espflash will scan all serial devices.\n      \
             If connection fails, set ESPFLASH_PORT=/dev/cu.usbmodemXXXX (macOS) or /dev/ttyUSBn (Linux)."
                .to_string(),
        ),
        PortChoice::Several(ports) => {
            let mut text = String::from(
                "Note: multiple USB serial ports detected; espflash auto-detect may pick the wrong one:",
            );
            for p in ports {
                text.push_str(&format!("\n        {}", p.display()));
            }
            text.push_str("\n      Set ESPFLASH_PORT=<one of the above> to disambiguate.");
            Some(text)
        }
        PortChoice::Explicit(_) | PortChoice::Single(_) => None,
    }
}

fn espflash_args(port: Option<&Path>) -> Vec<std::ffi::OsString> {
    let mut args = vec!["board-info".into()];
    if let Some(p) = port {
        args.push("--port".into());
        args.push(p.as_os_str().to_owned());
    }
    args
}

/// The device directory to scan: `RUSTYFARIAN_DEV_DIR` (test hook), else `/dev`.
pub(crate) fn dev_dir() -> PathBuf {
    match std::env::var_os("RUSTYFARIAN_DEV_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from("/dev"),
    }
}

/// Pick the port from the environment and print the advice note, if any, on stderr.
pub(crate) fn select_port() -> PortChoice {
    let port_env = std::env::var_os("ESPFLASH_PORT");
    let choice = choose_port(port_env.as_deref(), Os::current(), &dev_dir());
    if let Some(note) = advice(&choice) {
        eprintln!("{note}");
    }
    choice
}

pub(crate) fn chosen(choice: &PortChoice) -> Option<&Path> {
    match choice {
        PortChoice::Explicit(p) | PortChoice::Single(p) => Some(p.as_path()),
        PortChoice::Zero | PortChoice::Several(_) => None,
    }
}

/// `espflash board-info [--port P]` with the update check off.
fn espflash_command(port: Option<&Path>) -> Command {
    let mut cmd = crate::proc::command("espflash");
    cmd.args(espflash_args(port))
        // espflash accepts only the literal "true"/"false" here.
        .env("ESPFLASH_SKIP_UPDATE_CHECK", "true");
    cmd
}

pub(crate) fn spawn_error(e: io::Error) -> anyhow::Error {
    if e.kind() == ErrorKind::NotFound {
        anyhow::Error::new(e).context(
            "failed to run espflash — is it installed? (cargo install espflash) and on PATH",
        )
    } else {
        anyhow::Error::new(e).context("failed to run espflash")
    }
}

/// A failing child's exit code is data, not an error: pass it through.
pub(crate) fn exit_code(status: ExitStatus) -> anyhow::Result<ExitCode> {
    match status.code() {
        Some(code) => Ok(ExitCode::from(u8::try_from(code).unwrap_or(1))),
        None => anyhow::bail!("espflash terminated by signal"),
    }
}

/// The value of the first line starting `MAC address:` in `espflash board-info` output.
pub(crate) fn mac_from_board_info(output: &str) -> Option<&str> {
    output
        .lines()
        .find_map(|l| l.strip_prefix("MAC address:"))
        .map(str::trim)
}

/// Validate six colon-separated hex bytes; returns the lowercased MAC.
pub(crate) fn normalise_mac(value: &str) -> anyhow::Result<String> {
    let mac = value.to_ascii_lowercase();
    let ok = mac.split(':').count() == 6
        && mac
            .split(':')
            .all(|b| b.len() == 2 && b.bytes().all(|c| c.is_ascii_hexdigit()));
    if ok {
        Ok(mac)
    } else {
        anyhow::bail!("not a MAC address: {value}")
    }
}

/// Which MAC a device id is derived from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum IdMac {
    /// Bytes 4 and 5 of the base MAC, unchanged.
    Base,
    /// Byte 4 as-is, byte 5 plus one (the SoftAP MAC), wrapping. What `board device-id` uses.
    Softap,
}

/// Four hex digits of the MAC, by the chosen rule.
pub(crate) fn device_suffix(mac: &str, rule: IdMac) -> anyhow::Result<String> {
    let mac = normalise_mac(mac)?;
    let bytes: Vec<&str> = mac.split(':').collect();
    let b5 = u8::from_str_radix(bytes[5], 16).context("invalid last MAC byte")?;
    let b5 = match rule {
        IdMac::Base => b5,
        IdMac::Softap => b5.wrapping_add(1),
    };
    Ok(format!("{}{:02x}", bytes[4], b5))
}

pub(crate) fn format_id(prefix: Option<&str>, suffix: &str) -> String {
    match prefix {
        Some(p) => format!("{p}-{suffix}"),
        None => suffix.to_string(),
    }
}

/// Print the device id; reads the base MAC from the board unless `mac` is given.
pub fn device_id(mac: Option<&str>, prefix: Option<&str>) -> anyhow::Result<ExitCode> {
    let suffix = match mac {
        Some(m) => device_suffix(m, IdMac::Softap)?,
        None => {
            let choice = select_port();
            // stdout is captured so only the id reaches it; stdin/stderr stay inherited.
            let output = espflash_command(chosen(&choice))
                .stdin(Stdio::inherit())
                .stderr(Stdio::inherit())
                .output()
                .map_err(spawn_error)?;
            if !output.status.success() {
                return exit_code(output.status);
            }
            let text = String::from_utf8_lossy(&output.stdout);
            let found = mac_from_board_info(&text)
                .context("no MAC address in the espflash board-info output")?;
            device_suffix(found, IdMac::Softap)?
        }
    };
    let mut out = io::stdout().lock();
    writeln!(out, "{}", format_id(prefix, &suffix)).context("failed to write to stdout")?;
    Ok(ExitCode::SUCCESS)
}

/// Show chip and flash info via `espflash board-info`, propagating its exit code.
pub fn info() -> anyhow::Result<ExitCode> {
    let choice = select_port();
    let port = chosen(&choice);
    if let Some(p) = port {
        let mut out = io::stdout().lock();
        writeln!(out, "Port: {}", p.display()).context("failed to write to stdout")?;
        // Flush so `Port:` precedes the child's output even when stdout is piped.
        out.flush().context("failed to write to stdout")?;
    }
    let status = espflash_command(port).status().map_err(spawn_error)?;
    exit_code(status)
}

/// Strict port choice for a destructive command: exactly one port or an error; there is no
/// "let espflash scan" fallback. `explicit` (`--port`) wins over `ESPFLASH_PORT`.
pub(crate) fn strict_port(
    explicit: Option<&Path>,
    espflash_port: Option<&OsStr>,
    os: Os,
    dev_dir: &Path,
) -> anyhow::Result<PathBuf> {
    let over = explicit.map(Path::as_os_str).or(espflash_port);
    match choose_port(over, os, dev_dir) {
        PortChoice::Explicit(p) | PortChoice::Single(p) => Ok(p),
        PortChoice::Zero => anyhow::bail!(
            "no USB serial port detected; connect the board or pass --port (or set ESPFLASH_PORT)"
        ),
        PortChoice::Several(ports) => {
            let list: Vec<String> = ports.iter().map(|p| p.display().to_string()).collect();
            anyhow::bail!(
                "several USB serial ports detected ({}); pass --port or set ESPFLASH_PORT to choose one",
                list.join(", ")
            )
        }
    }
}

/// One argument as a POSIX shell would need it: single-quoted when it has anything but
/// plain path characters, so the `--dry-run` line can be pasted.
pub(crate) fn shell_quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=+@%".contains(c));
    if plain {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// What `board erase-parts` was asked to do.
pub struct ErasePartsArgs {
    pub label: String,
    pub chip: crate::flash::Chip,
    pub partition_table: Option<PathBuf>,
    pub port: Option<PathBuf>,
    /// `(offset, size)` the table row must match, when given.
    pub expect: Option<(u64, u64)>,
    pub dry_run: bool,
}

/// Erase one named partition with `espflash erase-region`, using the offset and size parsed
/// once from the table we read (espflash never sees the file, so it cannot change under us).
/// The table, the region, the guard and the port are all checked first; any refusal returns
/// before espflash is spawned.
pub fn erase_parts(args: ErasePartsArgs) -> anyhow::Result<ExitCode> {
    use crate::partitions::{self, PartitionError};

    let defaulted = args.partition_table.is_none();
    let given = args
        .partition_table
        .unwrap_or_else(|| PathBuf::from("partitions.csv"));
    let unreadable = |reason: String| PartitionError::TableUnreadable {
        path: given.display().to_string(),
        reason,
        hint: defaulted,
    };
    let table = std::fs::read_to_string(&given).map_err(|e| unreadable(e.to_string()))?;

    let row = partitions::locate(&table, &args.label)?;
    let region = partitions::resolve(&args.label, &row)?;
    match args.expect {
        Some((offset, size)) => partitions::check_guard(&args.label, &row, &region, offset, size)?,
        None => eprintln!(
            "note: no --expect-offset/--expect-size given; \"{}\" is erased without a location check",
            args.label
        ),
    }

    let port = strict_port(
        args.port.as_deref(),
        std::env::var_os("ESPFLASH_PORT").as_deref(),
        Os::current(),
        &dev_dir(),
    )?;

    let argv: Vec<std::ffi::OsString> = vec![
        "erase-region".into(),
        "--chip".into(),
        args.chip.mcu().into(),
        "--port".into(),
        port.into_os_string(),
        format!("{:#x}", region.offset).into(),
        format!("{:#x}", region.size).into(),
    ];
    if args.dry_run {
        let shown: Vec<String> = argv
            .iter()
            .map(|a| shell_quote(&a.to_string_lossy()))
            .collect();
        let mut out = io::stdout().lock();
        writeln!(out, "espflash {}", shown.join(" ")).context("failed to write to stdout")?;
        return Ok(ExitCode::SUCCESS);
    }

    let status = crate::proc::command("espflash")
        .args(&argv)
        .env("ESPFLASH_SKIP_UPDATE_CHECK", "true")
        .status()
        .map_err(spawn_error)?;
    if status.success() {
        eprintln!(
            "erased partition \"{}\" (offset {:#x}, size {:#x})",
            args.label, region.offset, region.size
        );
    }
    exit_code(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn shell_quote_leaves_paths_and_quotes_the_rest() {
        assert_eq!(shell_quote("/dev/cu.usbmodem1"), "/dev/cu.usbmodem1");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    /// Per-test directory under the system temp dir, removed on drop.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str, files: &[&str]) -> Dir {
            let dir = std::env::temp_dir().join(format!("rf-board-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create dir");
            for f in files {
                fs::write(dir.join(f), "").expect("create file");
            }
            Dir(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn macos_prefers_cu_over_tty() {
        let d = Dir::new("pref", &["cu.usbmodem1", "tty.usbmodem1"]);
        assert_eq!(names(&candidates(Os::Mac, &d.0)), ["cu.usbmodem1"]);
    }

    #[test]
    fn macos_falls_back_to_tty() {
        let d = Dir::new(
            "fallback",
            &["tty.usbserial-1", "cu.Bluetooth-Incoming-Port"],
        );
        assert_eq!(names(&candidates(Os::Mac, &d.0)), ["tty.usbserial-1"]);
    }

    #[test]
    fn macos_ignores_non_usb() {
        let d = Dir::new(
            "ignore",
            &["cu.Bluetooth-Incoming-Port", "cu.debug-console"],
        );
        assert!(candidates(Os::Mac, &d.0).is_empty());
    }

    #[test]
    fn macos_matches_all_cu_prefixes() {
        let d = Dir::new(
            "prefixes",
            &[
                "cu.usbmodem1",
                "cu.usbserial-2",
                "cu.SLAB_USBtoUART",
                "cu.wchusbserial3",
            ],
        );
        assert_eq!(candidates(Os::Mac, &d.0).len(), 4);
    }

    #[test]
    fn linux_matches_usb_and_acm_only() {
        let d = Dir::new("linux", &["ttyUSB0", "ttyACM0", "ttyS0", "cu.usbmodem1"]);
        assert_eq!(names(&candidates(Os::Linux, &d.0)), ["ttyACM0", "ttyUSB0"]);
    }

    #[test]
    fn other_os_never_scans() {
        let d = Dir::new("other", &["ttyUSB0", "cu.usbmodem1"]);
        assert!(candidates(Os::Other, &d.0).is_empty());
    }

    #[test]
    fn missing_dir_is_empty() {
        assert!(candidates(Os::Linux, Path::new("/nonexistent/rf-board-dir")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_is_excluded() {
        let d = Dir::new("dangling", &[]);
        std::os::unix::fs::symlink(d.0.join("gone"), d.0.join("ttyUSB0")).expect("symlink");
        assert!(candidates(Os::Linux, &d.0).is_empty());
    }

    #[test]
    fn explicit_port_skips_scan() {
        let d = Path::new("/nonexistent/rf-board-dir");
        assert_eq!(
            choose_port(Some(OsStr::new("/dev/x")), Os::Linux, d),
            PortChoice::Explicit(PathBuf::from("/dev/x"))
        );
    }

    #[test]
    fn explicit_port_beats_several_candidates() {
        let d = Dir::new("explicit", &["ttyUSB0", "ttyUSB1"]);
        assert!(matches!(
            choose_port(Some(OsStr::new("p")), Os::Linux, &d.0),
            PortChoice::Explicit(_)
        ));
    }

    #[test]
    fn empty_port_falls_through_to_scan() {
        let d = Dir::new("empty", &["ttyUSB0"]);
        assert!(matches!(
            choose_port(Some(OsStr::new("")), Os::Linux, &d.0),
            PortChoice::Single(_)
        ));
    }

    #[test]
    fn zero_single_several() {
        let d = Dir::new("counts", &[]);
        assert_eq!(choose_port(None, Os::Linux, &d.0), PortChoice::Zero);
        fs::write(d.0.join("ttyUSB1"), "").unwrap();
        assert_eq!(
            choose_port(None, Os::Linux, &d.0),
            PortChoice::Single(d.0.join("ttyUSB1"))
        );
        fs::write(d.0.join("ttyACM0"), "").unwrap();
        assert_eq!(
            choose_port(None, Os::Linux, &d.0),
            PortChoice::Several(vec![d.0.join("ttyACM0"), d.0.join("ttyUSB1")])
        );
    }

    #[test]
    fn advice_text() {
        let zero = advice(&PortChoice::Zero).unwrap();
        assert!(zero.starts_with("Note: no USB serial port detected"));
        assert!(zero.contains("ESPFLASH_PORT=/dev/cu.usbmodemXXXX"));
        let several = advice(&PortChoice::Several(vec!["/dev/a".into(), "/dev/b".into()])).unwrap();
        assert_eq!(
            several,
            "Note: multiple USB serial ports detected; espflash auto-detect may pick the wrong one:\n        /dev/a\n        /dev/b\n      Set ESPFLASH_PORT=<one of the above> to disambiguate."
        );
        assert_eq!(advice(&PortChoice::Explicit("p".into())), None);
        assert_eq!(advice(&PortChoice::Single("p".into())), None);
    }

    const BOARD_INFO: &str = "[2025-01-01T00:00:00Z INFO ] Serial port: '/dev/cu.usbmodem1'\n\
Chip type:         esp32c3 (revision v0.4)\n\
Crystal frequency: 40 MHz\n\
Flash size:        4MB\n\
Features:          WiFi, BLE\n\
MAC address:       02:00:00:00:97:28\n";

    #[test]
    fn id_rule() {
        let soft = |m| device_suffix(m, IdMac::Softap).unwrap();
        assert_eq!(soft("02:00:00:00:97:28"), "9729");
        assert_eq!(soft("02:00:00:00:97:ff"), "9700");
        assert_eq!(soft("02:00:00:00:97:09"), "970a");
        // Only the last byte wraps; byte 4 is untouched.
        assert_eq!(soft("00:00:00:00:ff:ff"), "ff00");
    }

    #[test]
    fn base_rule_keeps_bytes_four_and_five() {
        let base = |m| device_suffix(m, IdMac::Base).unwrap();
        assert_eq!(base("a0:f2:62:a5:71:68"), "7168");
        assert_eq!(base("02:00:00:00:97:ff"), "97ff");
        assert_eq!(
            device_suffix("a0:f2:62:a5:71:68", IdMac::Softap).unwrap(),
            "7169"
        );
        assert_eq!(
            format_id(Some("diceroller"), &base("a0:f2:62:a5:71:68")),
            "diceroller-7168"
        );
        assert_eq!(format_id(None, &base("a0:f2:62:a5:71:68")), "7168");
    }

    #[test]
    fn uppercase_input_is_lowercased() {
        assert_eq!(
            device_suffix("02:00:00:00:AB:FE", IdMac::Softap).unwrap(),
            "abff"
        );
    }

    #[test]
    fn invalid_macs_are_rejected() {
        for bad in [
            "",
            "02:00:00:00:97",
            "02:00:00:00:97:28:00",
            "02:00:00:00:97:2",
            "40-4c-ca-47-97-28",
            "02:00:00:00:97:zz",
            "404cca479728",
        ] {
            let err = device_suffix(bad, IdMac::Softap).unwrap_err().to_string();
            assert_eq!(err, format!("not a MAC address: {bad}"));
        }
    }

    #[test]
    fn mac_line_is_found_in_board_info() {
        assert_eq!(mac_from_board_info(BOARD_INFO), Some("02:00:00:00:97:28"));
        assert_eq!(
            mac_from_board_info("MAC address:02:00:00:00:97:28"),
            Some("02:00:00:00:97:28")
        );
    }

    #[test]
    fn missing_mac_line_is_none() {
        assert_eq!(
            mac_from_board_info("Chip type: esp32c3\nFlash size: 4MB\n"),
            None
        );
        assert_eq!(mac_from_board_info(""), None);
        // Must start the line.
        assert_eq!(
            mac_from_board_info("  MAC address: 02:00:00:00:97:28"),
            None
        );
    }

    #[test]
    fn id_formatting() {
        assert_eq!(format_id(None, "9729"), "9729");
        assert_eq!(format_id(Some("rgb-clock"), "9729"), "rgb-clock-9729");
    }

    #[test]
    fn espflash_arg_shapes() {
        assert_eq!(espflash_args(None), ["board-info"]);
        assert_eq!(
            espflash_args(Some(Path::new("p"))),
            ["board-info", "--port", "p"]
        );
    }
}

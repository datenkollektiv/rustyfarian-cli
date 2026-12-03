//! `detect` against the built binary, with a fake `espflash` on PATH and ports as files in
//! `RUSTYFARIAN_DEV_DIR` (no hardware, no real enumeration).
//!
//! The fake answers by port number: `...1` is an ESP32-C3 with a MAC, `...2` is silent, `...3`
//! is held by another process.

#![cfg(all(unix, any(target_os = "macos", target_os = "linux")))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;

const FAKE_ESPFLASH: &str = r#"#!/bin/sh
port=
while [ $# -gt 0 ]; do
  [ "$1" = "--port" ] && port=$2
  shift
done
case "$port" in
  *1)
    echo "Chip type:         esp32c3 (revision v0.4)"
    echo "MAC address:       AA:BB:CC:DD:EE:01"
    ;;
  *3)
    echo "Error:   x Failed to open serial port" >&2
    echo "  ╰─▶ Unable to acquire exclusive lock on serial port" >&2
    exit 1
    ;;
  *)
    echo "Error: connection failed" >&2
    exit 1
    ;;
esac
"#;

/// Minimal system dirs for the fake `sh` script; neither holds an `espflash`.
const SYSTEM_PATH: &str = "/usr/bin:/bin";

fn manifest_dir() -> PathBuf {
    fs::canonicalize(env!("CARGO_MANIFEST_DIR")).expect("manifest dir")
}

fn usb_name(n: u8) -> String {
    if cfg!(target_os = "macos") {
        format!("cu.usbmodem{n}")
    } else {
        format!("ttyACM{n}")
    }
}

struct Rig {
    dev: PathBuf,
    bin: PathBuf,
}

impl Rig {
    /// A fresh dir per test: `bin/espflash` (the fake) and `dev/` holding the ports `attached`.
    fn new(name: &str, attached: &[u8]) -> Rig {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("detect-{name}"));
        let _ = fs::remove_dir_all(&root);
        let (bin, dev) = (root.join("bin"), root.join("dev"));
        fs::create_dir_all(&bin).expect("bin dir");
        fs::create_dir_all(&dev).expect("dev dir");
        let fake = bin.join("espflash");
        fs::write(&fake, FAKE_ESPFLASH).expect("write fake");
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).expect("chmod");
        for n in attached {
            fs::write(dev.join(usb_name(*n)), "").expect("port file");
        }
        Rig { dev, bin }
    }

    fn port(&self, n: u8) -> String {
        self.dev.join(usb_name(n)).display().to_string()
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = cargo_bin_cmd!("rustyfarian-cli");
        c.current_dir(manifest_dir())
            .env("PATH", format!("{}:{SYSTEM_PATH}", self.bin.display()))
            .env("RUSTYFARIAN_DEV_DIR", &self.dev)
            .env_remove("ESPFLASH_PORT")
            .args(args);
        c
    }

    /// `detect` on a bench tree from `tests/fixtures`.
    fn targeted(&self, fixture: &str, args: &[&str]) -> Command {
        let repo = format!("tests/fixtures/{fixture}");
        let mut all = vec!["--repo", repo.as_str(), "detect"];
        all.extend_from_slice(args);
        self.cmd(&all)
    }
}

// -- bare `detect`: the Python diagnostic ------------------------------------------------------

#[test]
fn the_table_lists_a_found_port_a_silent_one_and_a_busy_one() {
    let rig = Rig::new("table", &[1, 2, 3]);
    let expected = format!(
        "{:32} esp32c3    aa:bb:cc:dd:ee:01\n{:32} ?          Error: connection failed\n{:32} ?          port held by another process\n",
        rig.port(1),
        rig.port(2),
        rig.port(3)
    );
    rig.cmd(&["detect"])
        .assert()
        .success()
        .stdout(expected)
        .stderr("");
}

#[test]
fn without_ports_it_warns_on_stdout_and_exits_1() {
    let rig = Rig::new("noports", &[]);
    rig.cmd(&["detect"])
        .assert()
        .code(1)
        .stdout("! no candidate serial ports\n")
        .stderr("");
}

#[test]
fn without_espflash_it_exits_1_with_the_install_hint() {
    let rig = Rig::new("noespflash", &[1]);
    let empty = Path::new(env!("CARGO_TARGET_TMPDIR")).join("detect-empty-path");
    fs::create_dir_all(&empty).expect("empty PATH dir");
    rig.cmd(&["detect"])
        .env("PATH", &empty)
        .assert()
        .code(1)
        .stdout(predicate::str::contains("! cannot run 'espflash' ("))
        .stdout(predicate::str::contains("cargo install espflash"));
}

#[test]
fn bare_detect_reads_no_config_and_takes_no_flags() {
    let rig = Rig::new("bareflags", &[1]);
    // Run where there is no bench/ at all: still fine.
    rig.cmd(&["detect"])
        .current_dir(&rig.dev)
        .assert()
        .success();
    for flag in [
        &["detect", "--port", "x"][..],
        &["detect", "--detect-timeout", "1"],
        &["detect", "--unique-board"],
    ] {
        rig.cmd(flag).assert().code(2);
    }
}

// -- detect <TARGET> ---------------------------------------------------------------------------

#[test]
fn a_target_prints_only_the_port_on_stdout() {
    let rig = Rig::new("target", &[2, 1]);
    // c3-mini1 is an esp32c3 without a pinned MAC: port 1 answers, port 2 is silent.
    rig.targeted("power", &["c3-mini1"])
        .assert()
        .success()
        .stdout(format!("{}\n", rig.port(1)))
        .stderr(predicate::str::contains("Checking for"))
        .stderr(predicate::str::contains("Detected esp32c3 on"));
}

#[test]
fn a_target_may_be_a_board_check_name_or_an_example() {
    let rig = Rig::new("targetnames", &[1]);
    for target in ["c3-mini1/retention", "hal_c3_rtc_retention"] {
        rig.targeted("power", &[target])
            .assert()
            .success()
            .stdout(format!("{}\n", rig.port(1)));
    }
}

#[test]
fn an_explicit_port_is_the_only_one_probed() {
    let rig = Rig::new("explicit", &[1, 2]);
    let two = rig.port(2);
    // Port 2 is silent, so naming it never finds the board; the timeout ends the wait.
    rig.targeted(
        "power",
        &["c3-mini1", "--port", &two, "--detect-timeout", "0.3"],
    )
    .assert()
    .code(1)
    .stdout("");
}

#[test]
fn a_missing_board_times_out_with_exit_1_and_names_the_wait() {
    let rig = Rig::new("timeout", &[2]);
    rig.targeted("power", &["c3-mini1", "--detect-timeout", "0.5"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("error: no ESP32-C3-DevKitM-1"))
        .stderr(predicate::str::contains("found within 0.5 s"))
        .stderr(predicate::str::contains("no answer yet"));
}

#[test]
fn unique_board_refuses_to_guess_between_two_matching_boards() {
    let rig = Rig::new("unique", &[1]);
    // A second matching port: same answer as port 1.
    fs::write(rig.dev.join(usb_name(11)), "").expect("port file");
    rig.targeted("power", &["c3-mini1", "--unique-board"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("2 esp32c3 boards attached"))
        .stderr(predicate::str::contains("bench.local.toml"));
}

#[test]
fn a_target_without_espflash_exits_1() {
    let rig = Rig::new("targetnoespflash", &[1]);
    let empty = Path::new(env!("CARGO_TARGET_TMPDIR")).join("detect-empty-path");
    fs::create_dir_all(&empty).expect("empty PATH dir");
    rig.targeted("power", &["c3-mini1"])
        .env("PATH", &empty)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("error: cannot run 'espflash' ("))
        .stderr(predicate::str::contains("cargo install espflash"));
}

#[test]
fn an_unknown_target_is_a_config_error_exit_2() {
    let rig = Rig::new("unknown", &[1]);
    rig.targeted("power", &["nope"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("no bench scenario for 'nope'"));
}

#[test]
fn a_missing_bench_tree_is_a_config_error_exit_2() {
    let rig = Rig::new("nobench", &[1]);
    rig.cmd(&["--repo", "tests/fixtures/does-not-exist", "detect", "s3"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("not found"));
}

#[test]
fn the_three_flags_need_a_target() {
    let rig = Rig::new("needtarget", &[1]);
    for flag in [
        &["detect", "--port", "/dev/x"][..],
        &["detect", "--detect-timeout", "5"],
        &["detect", "--unique-board"],
    ] {
        rig.cmd(flag)
            .assert()
            .code(2)
            .stderr(predicate::str::contains("<TARGET>"));
    }
}

#[test]
fn a_bad_detect_timeout_is_a_usage_error_with_the_python_wording() {
    let rig = Rig::new("badtimeout", &[1]);
    for (value, message) in [
        ("abc", "not a number: 'abc'"),
        ("0", "must be greater than 0: '0'"),
        ("-1", "must be greater than 0: '-1'"),
        ("nan", "must be greater than 0: 'nan'"),
    ] {
        rig.targeted("power", &["c3-mini1", "--detect-timeout", value])
            .assert()
            .code(2)
            .stdout("")
            .stderr(predicate::str::contains(message));
    }
}

// -- detect = false boards (ws2812 `avr`, usb_id 0403:6001) --------------------------------------

#[test]
fn an_undetected_board_without_usb_match_times_out() {
    let rig = Rig::new("avrwait", &[1]);
    // RUSTYFARIAN_DEV_DIR ports carry no USB identity, so nothing matches 0403:6001.
    rig.targeted("ws2812", &["avr", "--detect-timeout", "0.3"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("Please plug in the test device"))
        .stderr(predicate::str::contains("found within 0.3 s"));
}

#[test]
fn an_explicit_port_whose_usb_identity_cannot_be_read_is_refused() {
    let rig = Rig::new("avrport", &[1]);
    let port = rig.port(1);
    rig.targeted("ws2812", &["avr", "--port", &port])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(format!(
            "error: {port} has a USB identity that cannot be read"
        )))
        .stderr(predicate::str::contains("expects USB 0403:6001"))
        .stderr(predicate::str::contains("refusing"));
}

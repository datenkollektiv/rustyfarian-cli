//! `board erase-parts`: a fake `espflash` on PATH logs its argv; ports are files under
//! RUSTYFARIAN_DEV_DIR. Every refusal must leave the log empty (espflash never spawned).

#![cfg(any(target_os = "macos", target_os = "linux"))]

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use tempfile::TempDir;

const TABLE: &str = "# Name, Type, SubType, Offset, Size, Flags\n\
\n\
  # a comment\n\
nvs,      data, nvs,      0x9000,  0x6000,\n\
nvs_keys, data, nvs_keys, 0xf000,  0x1000,\n\
\"phy init\", data, phy,  0x10000, 0x1000,\n\
factory,  app,  factory,  0x20000, 1M,\n\
short,    data, nvs,      0x30000\n\
twice,    data, nvs,      0x40000, 0x1000,\n\
twice,    data, nvs,      0x50000, 0x1000,\n";

struct Fixture {
    _root: TempDir,
    dir: PathBuf,
    table: PathBuf,
    log: PathBuf,
}

impl Fixture {
    fn new() -> Fixture {
        let root = TempDir::new().expect("tempdir");
        // Canonical, so the expected table path matches what the binary passes on (macOS /var).
        let dir = std::fs::canonicalize(root.path()).expect("canonicalize");
        std::fs::create_dir_all(dir.join("bin")).expect("bin");
        std::fs::create_dir_all(dir.join("dev")).expect("dev");
        let log = dir.join("espflash.log");
        let fake = dir.join("bin/espflash");
        std::fs::write(
            &fake,
            "#!/bin/sh\necho \"$*\" >> \"$FAKE_ESPFLASH_LOG\"\n[ \"$ESPFLASH_SKIP_UPDATE_CHECK\" = true ] || echo 'update check on' >> \"$FAKE_ESPFLASH_LOG\"\nexit ${FAKE_ESPFLASH_EXIT:-0}\n",
        )
        .expect("write fake");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let table = dir.join("partitions.csv");
        std::fs::write(&table, TABLE).expect("table");
        Fixture {
            _root: root,
            dir,
            table,
            log,
        }
    }

    /// `board erase-parts <args>` with the fake on PATH and a clean environment.
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = cargo_bin_cmd!("rustyfarian-cli");
        c.args(["board", "erase-parts"])
            .args(args)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.dir.join("bin").display()),
            )
            .env("HOME", self.dir.join("dev"))
            .env("RUSTYFARIAN_DEV_DIR", self.dir.join("dev"))
            .env("FAKE_ESPFLASH_LOG", &self.log)
            .env_remove("ESPFLASH_PORT")
            .env_remove("FAKE_ESPFLASH_EXIT")
            .current_dir(&self.dir);
        c
    }

    fn port(&self, n: u8) -> PathBuf {
        let name = if cfg!(target_os = "macos") {
            format!("cu.usbmodem{n}")
        } else {
            format!("ttyACM{n}")
        };
        let p = self.dir.join("dev").join(name);
        std::fs::write(&p, "").expect("port file");
        p
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// A refusal: exit 1, the stderr names `needle`, and espflash was never run.
fn refused(f: &Fixture, args: &[&str], needle: &str) {
    f.cmd(args)
        .assert()
        .code(1)
        .stderr(predicate::str::contains(needle));
    assert_eq!(f.log(), "", "espflash must not run on a refusal");
}

#[test]
fn one_board_runs_exact_argv() {
    let f = Fixture::new();
    let port = f.port(1);
    f.cmd(&["nvs", "--chip", "c3"])
        .assert()
        .success()
        .stderr(predicate::str::contains("no --expect-offset/--expect-size"))
        .stderr(predicate::str::contains("erased partition \"nvs\""));
    assert_eq!(
        f.log(),
        format!(
            "erase-region --chip esp32c3 --port {} 0x9000 0x6000\n",
            port.display()
        )
    );
}

#[test]
fn default_table_is_partitions_csv_in_cwd() {
    let f = Fixture::new();
    f.cmd(&["nvs", "--chip", "s3", "--port", "/dev/x"])
        .assert()
        .success();
    assert_eq!(
        f.log(),
        "erase-region --chip esp32s3 --port /dev/x 0x9000 0x6000\n"
    );
}

#[test]
fn espflash_never_sees_the_table() {
    // TOCTOU regression: the table is read once by us; espflash gets numbers only.
    let f = Fixture::new();
    f.cmd(&["nvs", "--chip", "c3", "--port", "/dev/x"])
        .assert()
        .success();
    let log = f.log();
    assert!(!log.contains("--partition-table"), "{log}");
    assert!(!log.contains(&f.table.display().to_string()), "{log}");
    assert!(!log.contains("partitions.csv"), "{log}");
}

#[test]
fn unusable_rows_are_refused_without_a_guard() {
    for (row, needle) in [
        ("nvs, data, nvs, , 0x6000,\n", "offset \"\""),
        ("nvs, data, nvs, 0x9000, 24K,\n", "size \"24K\""),
        ("nvs, data, nvs, 0x9000, 0,\n", "size 0"),
        ("nvs, data, nvs, 0x9100, 0x6000,\n", "offset 0x9100"),
        ("nvs, data, nvs, 0x9000, 0x6100,\n", "size 0x6100"),
        (
            "nvs, data, nvs, 0xfffff000, 0x1000,\n",
            "ends past 0xffffffff",
        ),
    ] {
        let f = Fixture::new();
        std::fs::write(&f.table, row).unwrap();
        refused(&f, &["nvs", "--chip", "c3", "--port", "/dev/x"], needle);
    }
}

#[test]
fn guard_match_hex_and_decimal() {
    let f = Fixture::new();
    f.cmd(&[
        "nvs",
        "--chip",
        "c6",
        "--port",
        "/dev/x",
        "--expect-offset",
        "0x9000",
        "--expect-size",
        "24576",
    ])
    .assert()
    .success()
    .stderr(predicate::str::contains("offset 0x9000, size 0x6000"))
    .stderr(predicate::str::contains("no --expect").not());
    assert!(f.log().contains("--chip esp32c6"));
}

#[test]
fn several_ports_are_refused() {
    let f = Fixture::new();
    f.port(1);
    f.port(2);
    refused(&f, &["nvs", "--chip", "c3"], "several USB serial ports");
}

#[test]
fn an_empty_port_flag_is_a_usage_error_not_a_scan() {
    let f = Fixture::new();
    f.port(1);
    f.cmd(&["nvs", "--chip", "c3", "--port", ""])
        .assert()
        .code(2);
    assert_eq!(f.log(), "", "espflash must not run on a refusal");
}

#[test]
fn no_port_is_refused() {
    let f = Fixture::new();
    refused(&f, &["nvs", "--chip", "c3"], "no USB serial port");
}

#[test]
fn espflash_port_env_picks_among_several() {
    let f = Fixture::new();
    f.port(1);
    f.port(2);
    f.cmd(&["nvs", "--chip", "c3"])
        .env("ESPFLASH_PORT", "/dev/chosen")
        .assert()
        .success();
    assert!(f.log().contains("--port /dev/chosen 0x9000 0x6000"));
}

#[test]
fn port_flag_beats_env() {
    let f = Fixture::new();
    f.cmd(&["nvs", "--chip", "c3", "--port", "/dev/flag"])
        .env("ESPFLASH_PORT", "/dev/env")
        .assert()
        .success();
    assert!(f.log().contains("--port /dev/flag 0x9000 0x6000"));
}

#[test]
fn dry_run_prints_and_runs_nothing() {
    let f = Fixture::new();
    let line = "espflash erase-region --chip esp32c3 --port /dev/x 0x9000 0x6000\n";
    f.cmd(&["nvs", "--chip", "c3", "--port", "/dev/x", "--dry-run"])
        .assert()
        .success()
        .stdout(line);
    assert_eq!(f.log(), "");
}

#[test]
fn dry_run_still_refuses_without_a_port() {
    let f = Fixture::new();
    refused(
        &f,
        &["nvs", "--chip", "c3", "--dry-run"],
        "no USB serial port",
    );
}

#[test]
fn offset_mismatch_is_refused() {
    let f = Fixture::new();
    refused(
        &f,
        &[
            "nvs",
            "--chip",
            "c3",
            "--port",
            "/dev/x",
            "--expect-offset",
            "0x9001",
            "--expect-size",
            "0x6000",
        ],
        "offset \"0x9000\"",
    );
}

#[test]
fn size_mismatch_is_refused() {
    let f = Fixture::new();
    refused(
        &f,
        &[
            "nvs",
            "--chip",
            "c3",
            "--port",
            "/dev/x",
            "--expect-offset",
            "0x9000",
            "--expect-size",
            "0x5000",
        ],
        "size \"0x6000\"",
    );
}

#[test]
fn unit_suffix_in_table_is_refused_under_guard() {
    let f = Fixture::new();
    refused(
        &f,
        &[
            "factory",
            "--chip",
            "c3",
            "--port",
            "/dev/x",
            "--expect-offset",
            "0x20000",
            "--expect-size",
            "1048576",
        ],
        "size \"1M\"",
    );
}

#[test]
fn trailing_garbage_in_table_is_refused_under_guard() {
    let f = Fixture::new();
    std::fs::write(&f.table, "nvs, data, nvs, 0x9000zz, 0x6000,\n").unwrap();
    refused(
        &f,
        &[
            "nvs",
            "--chip",
            "c3",
            "--port",
            "/dev/x",
            "--expect-offset",
            "0x9000",
            "--expect-size",
            "0x6000",
        ],
        "0x9000zz",
    );
}

#[test]
fn non_number_in_table_is_refused_under_guard() {
    let f = Fixture::new();
    std::fs::write(&f.table, "nvs, data, nvs, here, there,\n").unwrap();
    refused(
        &f,
        &[
            "nvs",
            "--chip",
            "c3",
            "--port",
            "/dev/x",
            "--expect-offset",
            "0x9000",
            "--expect-size",
            "0x6000",
        ],
        "offset \"here\"",
    );
}

#[test]
fn missing_label_is_refused() {
    let f = Fixture::new();
    refused(
        &f,
        &["otadata", "--chip", "c3", "--port", "/dev/x"],
        "no partition named \"otadata\"",
    );
}

#[test]
fn case_sensitive_label() {
    let f = Fixture::new();
    refused(
        &f,
        &["NVS", "--chip", "c3", "--port", "/dev/x"],
        "no partition named \"NVS\"",
    );
}

#[test]
fn duplicate_label_is_refused() {
    let f = Fixture::new();
    refused(
        &f,
        &["twice", "--chip", "c3", "--port", "/dev/x"],
        "more than once",
    );
}

#[test]
fn nvs_does_not_match_nvs_keys() {
    let f = Fixture::new();
    std::fs::write(&f.table, "nvs_keys, data, nvs_keys, 0xf000, 0x1000,\n").unwrap();
    refused(
        &f,
        &["nvs", "--chip", "c3", "--port", "/dev/x"],
        "no partition named \"nvs\"",
    );
}

#[test]
fn comments_blank_lines_header_and_quoted_fields() {
    let f = Fixture::new();
    // Labels with spaces are usage errors, so the quoted field here is a plain name.
    std::fs::write(
        &f.table,
        "# h\n\n  # c\n\"data\", data, nvs, 0x1000, 0x2000\n",
    )
    .unwrap();
    f.cmd(&[
        "data",
        "--chip",
        "c3",
        "--port",
        "/dev/x",
        "--expect-offset",
        "4096",
        "--expect-size",
        "0x2000",
    ])
    .assert()
    .success();
}

#[test]
fn missing_size_column_is_refused() {
    let f = Fixture::new();
    refused(
        &f,
        &["short", "--chip", "c3", "--port", "/dev/x"],
        "needs at least 5",
    );
}

#[test]
fn missing_table_is_refused() {
    let f = Fixture::new();
    refused(
        &f,
        &[
            "nvs",
            "--chip",
            "c3",
            "--port",
            "/dev/x",
            "--partition-table",
            "nope.csv",
        ],
        "cannot read the partition table nope.csv",
    );
    f.cmd(&[
        "nvs",
        "--chip",
        "c3",
        "--port",
        "/dev/x",
        "--partition-table",
        "nope.csv",
    ])
    .assert()
    .code(1)
    .stderr(predicate::str::contains("pass --partition-table").not());
}

#[test]
fn a_missing_default_table_points_at_the_flag() {
    let f = Fixture::new();
    std::fs::remove_file(&f.table).expect("remove table");
    refused(
        &f,
        &["nvs", "--chip", "c3", "--port", "/dev/x"],
        "(pass --partition-table FILE)",
    );
}

#[test]
fn a_dry_run_quotes_an_argument_with_a_space() {
    let f = Fixture::new();
    f.cmd(&["nvs", "--chip", "c3", "--port", "/dev/my port", "--dry-run"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "--port '/dev/my port' 0x9000 0x6000",
        ));
    assert_eq!(f.log(), "", "a dry run never spawns espflash");
}

#[test]
fn espflash_exit_code_is_passed_through_with_the_skip_flag() {
    let f = Fixture::new();
    f.cmd(&["nvs", "--chip", "c3", "--port", "/dev/x"])
        .env("FAKE_ESPFLASH_EXIT", "7")
        .assert()
        .code(7)
        .stderr(predicate::str::contains("erased partition").not());
    assert!(!f.log().contains("update check on"));
}

#[test]
fn missing_espflash_gives_install_hint() {
    let f = Fixture::new();
    f.cmd(&["nvs", "--chip", "c3", "--port", "/dev/x"])
        .env("PATH", "/nonexistent-bin")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("is it installed?"));
}

#[test]
fn expect_offset_without_size_is_usage_error() {
    let f = Fixture::new();
    f.cmd(&[
        "nvs",
        "--chip",
        "c3",
        "--port",
        "/dev/x",
        "--expect-offset",
        "0x9000",
    ])
    .assert()
    .code(2);
    f.cmd(&[
        "nvs",
        "--chip",
        "c3",
        "--port",
        "/dev/x",
        "--expect-size",
        "0x6000",
    ])
    .assert()
    .code(2);
    assert_eq!(f.log(), "");
}

#[test]
fn missing_chip_is_usage_error() {
    let f = Fixture::new();
    f.cmd(&["nvs", "--port", "/dev/x"]).assert().code(2);
    assert_eq!(f.log(), "");
}

#[test]
fn bad_labels_and_numbers_are_usage_errors() {
    let f = Fixture::new();
    let long = "a".repeat(17);
    for label in ["", "a,b", "a b", long.as_str()] {
        f.cmd(&[label, "--chip", "c3", "--port", "/dev/x"])
            .assert()
            .code(2);
    }
    for n in ["24K", "-1", "0x", " 1", "99999999999999999999"] {
        f.cmd(&[
            "nvs",
            "--chip",
            "c3",
            "--port",
            "/dev/x",
            "--expect-offset",
            n,
            "--expect-size",
            "1",
        ])
        .assert()
        .code(2);
    }
    assert_eq!(f.log(), "");
}

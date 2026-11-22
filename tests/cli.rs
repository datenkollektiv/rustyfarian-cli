use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;

#[test]
fn help_lists_subcommands() {
    let mut assert = cargo_bin_cmd!("rustyfarian-cli")
        .arg("--help")
        .assert()
        .success();
    for name in ["list", "detect", "run", "submit", "host", "board"] {
        let line = predicate::str::is_match(format!(r"(?m)^\s+{name}\s")).expect("valid regex");
        assert = assert.stdout(line);
    }
}

#[test]
fn version_succeeds() {
    cargo_bin_cmd!("rustyfarian-cli")
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(env!("CARGO_PKG_VERSION")));
}

#[test]
fn stubs_exit_1_with_message() {
    for name in ["detect", "run"] {
        cargo_bin_cmd!("rustyfarian-cli")
            .arg(name)
            .assert()
            .code(1)
            .stderr(format!("error: {name} is not implemented yet\n"));
    }
}

#[test]
fn host_target_prints_single_line_triple() {
    let assert = cargo_bin_cmd!("rustyfarian-cli")
        .args(["host", "target"])
        .assert()
        .success();
    let out = String::from_utf8(assert.get_output().stdout.clone()).expect("utf8 stdout");
    let triple = out.strip_suffix('\n').expect("trailing newline");
    assert!(!triple.is_empty() && !triple.contains(char::is_whitespace));
}

#[test]
fn host_target_fails_cleanly_without_rustc() {
    // A real empty directory: an empty PATH would make execvp search the cwd.
    let empty = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("empty-path");
    std::fs::create_dir_all(&empty).expect("create empty PATH dir");
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["host", "target"])
        .env("PATH", &empty)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("is rustc installed?"));
}

#[test]
fn unknown_subcommand_exits_2() {
    cargo_bin_cmd!("rustyfarian-cli")
        .arg("bogus")
        .assert()
        .code(2);
}

#[test]
fn no_args_exits_2_with_usage() {
    cargo_bin_cmd!("rustyfarian-cli")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("Usage"));
}

#[test]
fn board_help_lists_info() {
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["board", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::is_match(r"(?m)^\s+info\s").expect("valid regex"))
        .stdout(predicate::str::is_match(r"(?m)^\s+device-id\s").expect("valid regex"))
        .stdout(predicate::str::is_match(r"(?m)^\s+save-image\s").expect("valid regex"));
}

// ---- host ramdisk ----
// No test runs attach, detach or prune where diskutil could see a live volume: those run
// only on non-macOS, where they fail at the OS gate before any subprocess starts.

#[test]
fn host_ramdisk_help_lists_subcommands() {
    let mut assert = cargo_bin_cmd!("rustyfarian-cli")
        .args(["host", "ramdisk", "--help"])
        .assert()
        .success();
    for name in ["attach", "detach", "prune", "mounted"] {
        let line = predicate::str::is_match(format!(r"(?m)^\s+{name}\s")).expect("valid regex");
        assert = assert.stdout(line);
    }
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["host", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ramdisk"));
}

#[test]
fn host_ramdisk_usage_errors_exit_2() {
    // Every one is rejected by clap before any handler runs.
    for args in [
        vec!["host", "ramdisk"],
        vec!["host", "ramdisk", "prune", "0"],
        vec!["host", "ramdisk", "prune", "abc"],
        vec!["host", "ramdisk", "mounted", "extra"],
        vec!["host", "ramdisk", "attach", "--size", "4"],
    ] {
        cargo_bin_cmd!("rustyfarian-cli")
            .args(&args)
            .assert()
            .code(2);
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn host_ramdisk_mutating_commands_fail_naming_macos() {
    for args in [
        vec!["attach"],
        vec!["detach"],
        vec!["prune"],
        vec!["prune", "7"],
    ] {
        cargo_bin_cmd!("rustyfarian-cli")
            .args(["host", "ramdisk"])
            .args(&args)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::starts_with("error: ").and(predicate::str::contains("macOS")));
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn host_ramdisk_attach_gate_comes_before_size_validation() {
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["host", "ramdisk", "attach"])
        .env("RUSTBUILDS_RAMDISK_SIZE_GB", "abc")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("macOS"));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn host_ramdisk_mounted_is_silent_exit_1_off_macos() {
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["host", "ramdisk", "mounted"])
        .assert()
        .code(1)
        .stdout("")
        .stderr("");
}

#[cfg(target_os = "macos")]
#[test]
fn host_ramdisk_mounted_is_silent_and_exits_0_or_1() {
    // Read-only: runs `diskutil info` only; does not assume the disk's state.
    let assert = cargo_bin_cmd!("rustyfarian-cli")
        .args(["host", "ramdisk", "mounted"])
        .assert()
        .stdout("")
        .stderr("");
    let code = assert.get_output().status.code();
    assert!(matches!(code, Some(0) | Some(1)), "{code:?}");
}

#[cfg(unix)]
mod board {
    use assert_cmd::Command;
    use assert_cmd::cargo::cargo_bin_cmd;
    use predicates::prelude::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// Fresh fixture dir under the cargo tmp dir, one per test name.
    fn fixture(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("board-info-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        dir
    }

    /// Fake `espflash` that echoes its argv and exits with FAKE_ESPFLASH_EXIT.
    fn fake_espflash(dir: &Path) {
        let path = dir.join("espflash");
        std::fs::write(
            &path,
            "#!/bin/sh\necho \"ARGS:$*\"\necho \"SKIP:$ESPFLASH_SKIP_UPDATE_CHECK\"\n[ -n \"$FAKE_ESPFLASH_MAC\" ] && echo \"MAC address:       $FAKE_ESPFLASH_MAC\"\n[ -n \"$FAKE_ESPFLASH_WRITE\" ] && { for a; do last=$a; done; echo image > \"$last\"; }\necho fake-stderr >&2\nexit ${FAKE_ESPFLASH_EXIT:-0}\n",
        )
        .expect("write fake");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// Command with a fake espflash on PATH and no leaking developer environment.
    fn cmd(name: &str) -> (Command, PathBuf) {
        let (mut c, dev) = base(name);
        c.args(["board", "info"]);
        (c, dev)
    }

    /// Minimal system dirs for the fake `sh` scripts; neither holds `xtensa-esp32-elf-gcc`.
    const SYSTEM_PATH: &str = "/usr/bin:/bin";

    fn base(name: &str) -> (Command, PathBuf) {
        let root = fixture(name);
        let bin = root.join("bin");
        let dev = root.join("dev");
        std::fs::create_dir_all(&bin).expect("bin dir");
        std::fs::create_dir_all(&dev).expect("dev dir");
        fake_espflash(&bin);
        let mut c = cargo_bin_cmd!("rustyfarian-cli");
        // HOME is the empty fixture dir and PATH is only the fixture bin plus the minimal system
        // dirs the fake scripts need, so Xtensa discovery never sees the developer's toolchain.
        c.env("PATH", format!("{}:{SYSTEM_PATH}", bin.display()))
            .env("HOME", &dev)
            .env("RUSTYFARIAN_DEV_DIR", &dev)
            .env_remove("ESPFLASH_PORT")
            .env_remove("FAKE_ESPFLASH_EXIT")
            .env_remove("FAKE_ESPFLASH_MAC")
            .env_remove("FAKE_ESPFLASH_WRITE");
        (c, dev)
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn usb_name(n: u8) -> String {
        if cfg!(target_os = "macos") {
            format!("cu.usbmodem{n}")
        } else {
            format!("ttyACM{n}")
        }
    }

    #[test]
    fn explicit_port_is_used_verbatim() {
        let (mut c, _) = cmd("explicit");
        let out = c.env("ESPFLASH_PORT", "/dev/fake9").assert().success();
        let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
        assert!(stdout.starts_with("Port: /dev/fake9\nARGS:board-info --port /dev/fake9\n"));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn single_detected_port() {
        let (mut c, dev) = cmd("single");
        std::fs::write(dev.join(usb_name(1)), "").expect("device file");
        let port = dev.join(usb_name(1));
        let expected = format!("Port: {0}\nARGS:board-info --port {0}\n", port.display());
        c.assert()
            .success()
            .stdout(predicate::str::starts_with(expected));
    }

    #[test]
    fn zero_ports_omits_port_and_notes() {
        let (mut c, _) = cmd("zero");
        c.assert()
            .success()
            .stdout(predicate::str::contains("Port:").not())
            .stdout(predicate::str::contains("ARGS:board-info\n"))
            .stderr(predicate::str::contains("no USB serial port detected"))
            .stderr(predicate::str::contains("ESPFLASH_PORT"));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn several_ports_lists_them() {
        let (mut c, dev) = cmd("several");
        std::fs::write(dev.join(usb_name(1)), "").expect("device file");
        std::fs::write(dev.join(usb_name(2)), "").expect("device file");
        c.assert()
            .success()
            .stdout(predicate::str::contains("--port").not())
            .stdout(predicate::str::contains("Port:").not())
            .stderr(predicate::str::contains("multiple USB serial ports"))
            .stderr(predicate::str::contains(usb_name(1)))
            .stderr(predicate::str::contains(usb_name(2)));
    }

    #[test]
    fn propagates_espflash_exit_code() {
        let (mut c, _) = cmd("exitcode");
        c.env("FAKE_ESPFLASH_EXIT", "7").assert().code(7);
    }

    #[test]
    fn missing_espflash_fails_cleanly() {
        let (mut c, _) = cmd("missing");
        let empty = fixture("missing-empty-path");
        c.env("PATH", &empty)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("is it installed?"));
    }

    #[test]
    fn sets_skip_update_check() {
        let (mut c, _) = cmd("skip");
        c.assert()
            .success()
            .stdout(predicate::str::contains("SKIP:true"));
    }

    fn id_cmd(name: &str, args: &[&str]) -> Command {
        let (mut c, _) = base(name);
        c.args(["board", "device-id"]).args(args);
        c
    }

    #[test]
    fn device_id_help_warns_about_reset() {
        cargo_bin_cmd!("rustyfarian-cli")
            .args(["board", "device-id", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("RESETS"));
    }

    #[test]
    fn device_id_from_mac_argument() {
        id_cmd("id-arg", &["02:00:00:00:97:28"])
            .assert()
            .success()
            .stdout("9729\n");
    }

    #[test]
    fn device_id_with_prefix_and_wrap() {
        id_cmd("id-prefix", &["02:00:00:00:97:ff", "--prefix", "rgb-clock"])
            .assert()
            .success()
            .stdout("rgb-clock-9700\n");
    }

    #[test]
    fn device_id_empty_prefix_is_usage_error() {
        id_cmd("id-empty-prefix", &["02:00:00:00:97:28", "--prefix", ""])
            .assert()
            .code(2);
    }

    #[test]
    fn device_id_invalid_mac_argument() {
        id_cmd("id-bad", &["02:00:00:00:97"])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(
                "not a MAC address: 02:00:00:00:97",
            ));
    }

    #[test]
    fn device_id_mac_argument_never_calls_espflash() {
        let empty = fixture("id-empty-path");
        id_cmd("id-nocall", &["02:00:00:00:97:28"])
            .env("PATH", &empty)
            .assert()
            .success()
            .stdout("9729\n");
    }

    #[test]
    fn device_id_from_board_prints_only_the_id() {
        let mut c = id_cmd("id-board", &["--prefix", "rgb-clock"]);
        c.env("FAKE_ESPFLASH_MAC", "02:00:00:00:97:28")
            .env("ESPFLASH_PORT", "/dev/fake9")
            .assert()
            .success()
            .stdout("rgb-clock-9729\n")
            // espflash's stderr is inherited.
            .stderr(predicate::str::contains("fake-stderr"));
    }

    #[test]
    fn device_id_from_board_uses_port_selection() {
        let mut c = id_cmd("id-zero", &[]);
        c.env("FAKE_ESPFLASH_MAC", "02:00:00:00:97:28")
            .assert()
            .success()
            .stdout("9729\n")
            .stderr(predicate::str::contains("no USB serial port detected"));
    }

    #[test]
    fn device_id_board_without_mac_line() {
        id_cmd("id-nomac", &[])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(
                "no MAC address in the espflash board-info output",
            ));
    }

    #[test]
    fn device_id_board_with_garbage_mac() {
        let mut c = id_cmd("id-garbage", &[]);
        c.env("FAKE_ESPFLASH_MAC", "nope")
            .assert()
            .code(1)
            .stderr(predicate::str::contains("not a MAC address: nope"));
    }

    #[test]
    fn device_id_propagates_espflash_failure() {
        let mut c = id_cmd("id-fail", &[]);
        c.env("FAKE_ESPFLASH_EXIT", "7")
            .env("FAKE_ESPFLASH_MAC", "02:00:00:00:97:28")
            .assert()
            .code(7)
            .stdout("");
    }

    #[test]
    fn device_id_missing_espflash() {
        let mut c = id_cmd("id-missing", &[]);
        let empty = fixture("id-missing-empty-path");
        c.env("PATH", &empty)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("is it installed?"));
    }

    // --- board flash: fake cargo + fake espflash in a fixture workspace ---

    struct Flash {
        cmd: Command,
        ws: PathBuf,
        log: PathBuf,
    }

    const IDF_BIN: &str = "idf_c3_watchtower_spiel";
    const IDF_TARGET: &str = "riscv32imc-esp-espidf";
    const IDF_ELF: &str = "target/idf/riscv32imc-esp-espidf/release/idf_c3_watchtower_spiel";
    const IDF_BL: &str = "target/idf/riscv32imc-esp-espidf/release/build/esp-idf-sys-a1/out/build/bootloader/bootloader.bin";

    /// `board flash <args>` run in a fixture workspace whose fake cargo answers
    /// `metadata` and records its build call; the ELF it creates is FAKE_CARGO_ELF.
    fn flash_cmd(name: &str, args: &[&str]) -> Flash {
        sub_cmd("flash", name, args)
    }

    /// `board <sub> <args>` (flash or build) in the same fixture.
    fn sub_cmd(sub: &str, name: &str, args: &[&str]) -> Flash {
        let (mut cmd, dev) = base(name);
        let root = dev.parent().expect("root").to_path_buf();
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).expect("ws dir");
        let log = root.join("cargo.log");
        let pkg = |n: &str, target: &str, kind: &str| {
            format!(
                r#"{{"name":"{n}","manifest_path":"{}/crates/{n}/Cargo.toml","targets":[{{"name":"{target}","kind":["{kind}"]}}]}}"#,
                ws.display()
            )
        };
        let metadata = format!(
            r#"{{"packages":[{},{},{}]}}"#,
            pkg("watchtower-spiel-idf", IDF_BIN, "bin"),
            pkg("watchtower-spiel-hal", "hal_c3_watchtower_spiel", "bin"),
            pkg("demo-pkg", "hal_c3_demo", "example"),
        );
        let meta = root.join("metadata.json");
        std::fs::write(&meta, metadata).expect("metadata");
        let cargo = root.join("bin/cargo");
        std::fs::write(
            &cargo,
            "#!/bin/sh\n[ \"$1\" = metadata ] && { cat \"$FAKE_CARGO_METADATA\"; exit 0; }\n\
             { echo \"$*\"; echo \"MCU=${MCU-unset} ROOT=${ESP_IDF_SYS_ROOT_CRATE-unset}\"; } > \"$FAKE_CARGO_LOG\"\n\
             [ -n \"$FAKE_CARGO_PATH_LOG\" ] && echo \"$PATH\" > \"$FAKE_CARGO_PATH_LOG\"\n\
             [ \"${FAKE_CARGO_EXIT:-0}\" != 0 ] && exit \"$FAKE_CARGO_EXIT\"\n\
             [ -n \"$FAKE_CARGO_ELF\" ] && { mkdir -p \"$(dirname \"$FAKE_CARGO_ELF\")\"; : > \"$FAKE_CARGO_ELF\"; }\n\
             for b in $FAKE_CARGO_BOOTLOADERS; do mkdir -p \"$(dirname \"$b\")\"; : > \"$b\"; done\nexit 0\n",
        )
        .expect("fake cargo");
        std::fs::set_permissions(&cargo, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        cmd.current_dir(&ws)
            .env("FAKE_CARGO_METADATA", &meta)
            .env("FAKE_CARGO_LOG", &log)
            .env_remove("FAKE_CARGO_EXIT")
            .env_remove("FAKE_CARGO_ELF")
            .env_remove("FAKE_CARGO_BOOTLOADERS")
            .env_remove("FAKE_CARGO_PATH_LOG")
            .env_remove("MCU")
            .env_remove("ESP_IDF_SYS_ROOT_CRATE")
            .args(["board", sub])
            .args(args);
        Flash { cmd, ws, log }
    }

    fn read_log(f: &Flash) -> String {
        std::fs::read_to_string(&f.log).unwrap_or_default()
    }

    #[test]
    fn flash_help_says_no_monitor() {
        cargo_bin_cmd!("rustyfarian-cli")
            .args(["board", "flash", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("never opens a monitor"));
    }

    #[test]
    fn flash_idf_happy_path() {
        let mut f = flash_cmd(
            "flash-idf",
            &[IDF_BIN, "ota-ddi-lab", "--no-default-features"],
        );
        std::fs::write(f.ws.join("partitions.csv"), "").expect("csv");
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_CARGO_BOOTLOADERS", IDF_BL);
        f.cmd
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "Building {IDF_BIN} for {IDF_TARGET} (release, features ota-ddi-lab)..."
            )))
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 --partition-table partitions.csv --bootloader {IDF_BL} {IDF_ELF}\n"
            )))
            .stdout(predicate::str::contains("SKIP:true"));
        assert_eq!(
            read_log(&f),
            format!(
                "+esp build --release --target {IDF_TARGET} --target-dir target/idf --bin {IDF_BIN} -p watchtower-spiel-idf --no-default-features --features ota-ddi-lab\nMCU=esp32c3 ROOT=watchtower-spiel-idf\n"
            )
        );
    }

    #[test]
    fn flash_idf_without_bootloader_warns_and_skips_flag() {
        let mut f = flash_cmd("flash-idf-nobl", &[IDF_BIN]);
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 {IDF_ELF}\n"
            )))
            .stderr(predicate::str::contains("built bootloader not found"));
        assert!(read_log(&f).starts_with("+esp build --release"));
        assert!(!read_log(&f).contains("--features"));
    }

    #[test]
    fn flash_hal_happy_path_with_features_and_manifest_partitions() {
        let mut f = flash_cmd("flash-hal", &["hal_c3_demo", "jtag-serial embassy"]);
        let crate_dir = f.ws.join("crates/demo-pkg");
        std::fs::create_dir_all(&crate_dir).expect("crate dir");
        std::fs::write(crate_dir.join("partitions.csv"), "").expect("csv");
        let elf = "target/hal/riscv32imc-unknown-none-elf/debug/examples/hal_c3_demo";
        f.cmd
            .env("FAKE_CARGO_ELF", elf)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 --partition-table {}/partitions.csv {elf}\n",
                crate_dir.display()
            )))
            .stdout(predicate::str::contains("--bootloader").not());
        assert_eq!(
            read_log(&f),
            "build -p demo-pkg --target riscv32imc-unknown-none-elf --target-dir target/hal --example hal_c3_demo --no-default-features --features esp32c3,rt,unstable,jtag-serial,embassy\nMCU=unset ROOT=unset\n"
        );
    }

    #[test]
    fn flash_empty_features_positional_is_accepted() {
        let mut f = flash_cmd("flash-empty", &[IDF_BIN, ""]);
        f.cmd.env("FAKE_CARGO_ELF", IDF_ELF).assert().success();
        assert!(!read_log(&f).contains("--features"));
    }

    #[test]
    fn flash_cargo_failure_propagates_and_skips_espflash() {
        let mut f = flash_cmd("flash-cargo-fail", &[IDF_BIN]);
        f.cmd
            .env("FAKE_CARGO_EXIT", "101")
            .assert()
            .code(101)
            .stdout(predicate::str::contains("ARGS:").not());
    }

    #[test]
    fn flash_several_bootloaders_is_an_error() {
        let mut f = flash_cmd("flash-two-bl", &[IDF_BIN]);
        let other = IDF_BL.replace("esp-idf-sys-a1", "esp-idf-sys-b2");
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_CARGO_BOOTLOADERS", format!("{IDF_BL} {other}"))
            .assert()
            .code(1)
            .stdout(predicate::str::contains("ARGS:").not())
            .stderr(predicate::str::contains("multiple IDF-built bootloaders"))
            .stderr(predicate::str::contains("esp-idf-sys-b2"));
    }

    #[test]
    fn flash_unknown_prefix_exits_1() {
        let mut f = flash_cmd("flash-prefix", &["foo_c3_x"]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("Unknown stack prefix"))
            .stderr(predicate::str::contains("Expected hal or idf"));
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn flash_unknown_binary_exits_1() {
        let mut f = flash_cmd("flash-unknown", &["idf_c3_nope"]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains(
                "no bin or example named \"idf_c3_nope\"",
            ))
            .stdout(predicate::str::contains("ARGS:").not());
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn flash_unknown_chip_token_names_the_flag() {
        let mut f = flash_cmd("flash-chip", &["idf_b3f_button"]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("--chip"));
    }

    #[test]
    fn flash_missing_partition_table_flag_fails_before_build() {
        let mut f = flash_cmd("flash-bad-pt", &[IDF_BIN, "--partition-table", "nope.csv"]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("nope.csv"));
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn flash_port_flag_beats_espflash_port() {
        let mut f = flash_cmd("flash-port", &[IDF_BIN, "--port", "/dev/flag1"]);
        f.cmd
            .env("ESPFLASH_PORT", "/dev/env1")
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 --port /dev/flag1 {IDF_ELF}\n"
            )));
    }

    #[test]
    fn flash_espflash_port_env_is_used_without_flag() {
        let mut f = flash_cmd("flash-port-env", &[IDF_BIN]);
        f.cmd
            .env("ESPFLASH_PORT", "/dev/env1")
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "ARGS:flash --chip esp32c3 --port /dev/env1 ",
            ));
    }

    #[test]
    fn flash_missing_elf_after_build_is_an_error() {
        let mut f = flash_cmd("flash-no-elf", &[IDF_BIN]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("ELF is missing"));
    }

    #[test]
    fn flash_propagates_espflash_exit_code() {
        let mut f = flash_cmd("flash-esp-fail", &[IDF_BIN]);
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_ESPFLASH_EXIT", "7")
            .assert()
            .code(7);
    }

    #[test]
    fn flash_missing_cargo_fails_cleanly() {
        let mut f = flash_cmd("flash-no-cargo", &[IDF_BIN]);
        let empty = fixture("flash-empty-path");
        f.cmd
            .env("PATH", &empty)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("failed to run cargo"));
    }

    // --- board flash: S3, free names (--stack) and --bootloader ---

    /// Point the fake cargo at its own metadata: one `(package, target)` bin per entry,
    /// each manifest under `<ws>/crates/<package>/`.
    fn use_metadata(f: &mut Flash, bins: &[(&str, &str)]) {
        let pkgs: Vec<String> = bins
            .iter()
            .map(|(p, t)| {
                format!(
                    r#"{{"name":"{p}","manifest_path":"{}/crates/{p}/Cargo.toml","targets":[{{"name":"{t}","kind":["bin"]}}]}}"#,
                    f.ws.display()
                )
            })
            .collect();
        let meta = f.log.with_file_name("metadata-own.json");
        std::fs::write(&meta, format!(r#"{{"packages":[{}]}}"#, pkgs.join(","))).expect("meta");
        f.cmd.env("FAKE_CARGO_METADATA", meta);
    }

    const S3_IDF_ELF: &str = "target/idf/xtensa-esp32s3-espidf/release/vault_fw";

    #[test]
    fn flash_idf_s3_by_prefix() {
        let mut f = flash_cmd("flash-idf-s3", &["idf_s3_x"]);
        use_metadata(&mut f, &[("s3-pkg", "idf_s3_x")]);
        let elf = "target/idf/xtensa-esp32s3-espidf/release/idf_s3_x";
        f.cmd
            .env("FAKE_CARGO_ELF", elf)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32s3 {elf}\n"
            )));
        assert_eq!(
            read_log(&f),
            "+esp build --release --target xtensa-esp32s3-espidf --target-dir target/idf --bin idf_s3_x -p s3-pkg\nMCU=esp32s3 ROOT=s3-pkg\n"
        );
    }

    #[test]
    fn flash_hal_s3_by_prefix() {
        let mut f = flash_cmd("flash-hal-s3", &["hal_s3_x"]);
        use_metadata(&mut f, &[("s3-pkg", "hal_s3_x")]);
        let elf = "target/hal/xtensa-esp32s3-none-elf/debug/hal_s3_x";
        f.cmd
            .env("FAKE_CARGO_ELF", elf)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32s3 {elf}\n"
            )));
        assert_eq!(
            read_log(&f),
            "build -p s3-pkg --target xtensa-esp32s3-none-elf --target-dir target/hal --bin hal_s3_x --no-default-features --features esp32s3,rt,unstable\nMCU=unset ROOT=unset\n"
        );
    }

    #[test]
    fn flash_free_name_with_stack_idf_and_chip() {
        let mut f = flash_cmd(
            "flash-free-idf",
            &["vault_fw", "--stack", "idf", "--chip", "s3"],
        );
        use_metadata(&mut f, &[("vault-fw", "vault_fw")]);
        f.cmd
            .env("FAKE_CARGO_ELF", S3_IDF_ELF)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32s3 {S3_IDF_ELF}\n"
            )));
        assert_eq!(
            read_log(&f),
            "+esp build --release --target xtensa-esp32s3-espidf --target-dir target/idf --bin vault_fw -p vault-fw\nMCU=esp32s3 ROOT=vault-fw\n"
        );
    }

    #[test]
    fn flash_free_name_with_stack_hal_and_chip() {
        let mut f = flash_cmd(
            "flash-free-hal",
            &["vault_fw", "--stack", "hal", "--chip", "s3"],
        );
        use_metadata(&mut f, &[("vault-fw", "vault_fw")]);
        let elf = "target/hal/xtensa-esp32s3-none-elf/debug/vault_fw";
        f.cmd
            .env("FAKE_CARGO_ELF", elf)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32s3 {elf}\n"
            )));
        assert_eq!(
            read_log(&f),
            "build -p vault-fw --target xtensa-esp32s3-none-elf --target-dir target/hal --bin vault_fw --no-default-features --features esp32s3,rt,unstable\nMCU=unset ROOT=unset\n"
        );
    }

    #[test]
    fn flash_free_name_without_chip_names_the_flag() {
        let mut f = flash_cmd("flash-free-nochip", &["vault_fw", "--stack", "idf"]);
        use_metadata(&mut f, &[("vault-fw", "vault_fw")]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("--chip"))
            .stdout(predicate::str::contains("ARGS:").not());
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn flash_bootloader_flag_is_used_verbatim() {
        let mut f = flash_cmd(
            "flash-bl-flag",
            &[IDF_BIN, "--bootloader", "boot/custom-bl.bin"],
        );
        std::fs::create_dir_all(f.ws.join("boot")).expect("boot dir");
        std::fs::write(f.ws.join("boot/custom-bl.bin"), "").expect("bl");
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 --bootloader boot/custom-bl.bin {IDF_ELF}\n"
            )));
    }

    #[test]
    fn flash_missing_bootloader_flag_fails_before_build() {
        let mut f = flash_cmd("flash-bl-missing", &[IDF_BIN, "--bootloader", "nope.bin"]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains(
                "--bootloader nope.bin does not exist or is not a file",
            ))
            .stdout(predicate::str::contains("ARGS:").not());
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn flash_two_bootloaders_error_names_the_flag() {
        let mut f = flash_cmd("flash-two-bl-hint", &[IDF_BIN]);
        let other = IDF_BL.replace("esp-idf-sys-a1", "esp-idf-sys-b2");
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_CARGO_BOOTLOADERS", format!("{IDF_BL} {other}"))
            .assert()
            .code(1)
            .stdout(predicate::str::contains("ARGS:").not())
            .stderr(predicate::str::contains("--bootloader"))
            .stderr(predicate::str::contains("nothing flashed"));
    }

    #[test]
    fn flash_two_bootloaders_with_the_flag_flashes_the_given_file() {
        let mut f = flash_cmd("flash-two-bl-flag", &[IDF_BIN, "--bootloader", "pick.bin"]);
        std::fs::write(f.ws.join("pick.bin"), "").expect("bl");
        let other = IDF_BL.replace("esp-idf-sys-a1", "esp-idf-sys-b2");
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_CARGO_BOOTLOADERS", format!("{IDF_BL} {other}"))
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 --bootloader pick.bin {IDF_ELF}\n"
            )));
    }

    #[test]
    fn flash_standalone_package_in_the_current_directory() {
        let mut f = flash_cmd(
            "flash-standalone",
            &[
                "vault_fw",
                "--stack",
                "idf",
                "--chip",
                "s3",
                "--target-dir",
                "target",
            ],
        );
        // One package, manifest in the cwd, no parent workspace.
        let meta = f.log.with_file_name("metadata-standalone.json");
        std::fs::write(
            &meta,
            format!(
                r#"{{"packages":[{{"name":"vault-fw","manifest_path":"{}/Cargo.toml","targets":[{{"name":"vault_fw","kind":["bin"]}}]}}]}}"#,
                f.ws.display()
            ),
        )
        .expect("meta");
        std::fs::write(f.ws.join("partitions.csv"), "").expect("csv");
        let elf = "target/xtensa-esp32s3-espidf/release/vault_fw";
        let bl = "target/xtensa-esp32s3-espidf/release/build/esp-idf-sys-a1/out/build/bootloader/bootloader.bin";
        f.cmd
            .env("FAKE_CARGO_METADATA", meta)
            .env("FAKE_CARGO_ELF", elf)
            .env("FAKE_CARGO_BOOTLOADERS", bl)
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32s3 --partition-table partitions.csv --bootloader {bl} {elf}\n"
            )));
        assert_eq!(
            read_log(&f),
            "+esp build --release --target xtensa-esp32s3-espidf --target-dir target --bin vault_fw -p vault-fw\nMCU=esp32s3 ROOT=vault-fw\n"
        );
    }

    // --- board flash / build: required-features, --release, --build-std, Xtensa PATH, --chip ---

    /// Metadata in the shape rustyfarian-power's `cargo metadata` has: examples that carry
    /// `required-features`.
    fn power_metadata(f: &mut Flash) {
        let man = |n: &str| format!("{}/crates/{n}/Cargo.toml", f.ws.display());
        let json = format!(
            r#"{{"packages":[
              {{"name":"rustyfarian-esp-idf-power","manifest_path":"{}","targets":[
                {{"name":"idf_c3_rtc_retention","kind":["example"],"required-features":["critical-section-impl"]}},
                {{"name":"idf_s3_battery","kind":["example"],"required-features":[]}}]}},
              {{"name":"rustyfarian-esp-hal-power","manifest_path":"{}","targets":[
                {{"name":"hal_c3_sleep_bench","kind":["example"],"required-features":["esp32c3","unstable","examples","bench"]}},
                {{"name":"hal_s3_battery","kind":["example"]}}]}}]}}"#,
            man("idf"),
            man("hal")
        );
        let meta = f.log.with_file_name("metadata-power.json");
        std::fs::write(&meta, json).expect("meta");
        f.cmd.env("FAKE_CARGO_METADATA", meta);
    }

    const POWER_IDF_ELF: &str =
        "target/idf/riscv32imc-esp-espidf/release/examples/idf_c3_rtc_retention";

    #[test]
    fn flash_idf_required_features_are_added() {
        let mut f = flash_cmd("flash-req-idf", &["idf_c3_rtc_retention"]);
        power_metadata(&mut f);
        f.cmd
            .env("FAKE_CARGO_ELF", POWER_IDF_ELF)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "for riscv32imc-esp-espidf (release, features critical-section-impl)...",
            ))
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 {POWER_IDF_ELF}\n"
            )));
        assert_eq!(
            read_log(&f),
            "+esp build --release --target riscv32imc-esp-espidf --target-dir target/idf --example idf_c3_rtc_retention -p rustyfarian-esp-idf-power --features critical-section-impl\nMCU=esp32c3 ROOT=rustyfarian-esp-idf-power\n"
        );
    }

    #[test]
    fn flash_user_features_come_before_missing_required_ones() {
        let mut f = flash_cmd("flash-req-user", &["idf_c3_rtc_retention", "extra"]);
        power_metadata(&mut f);
        f.cmd
            .env("FAKE_CARGO_ELF", POWER_IDF_ELF)
            .assert()
            .success();
        assert!(
            read_log(&f).contains("--features extra,critical-section-impl\n"),
            "{}",
            read_log(&f)
        );
    }

    #[test]
    fn flash_hal_required_features_release_and_build_std() {
        let mut f = flash_cmd(
            "flash-hal-release",
            &[
                "hal_c3_sleep_bench",
                "--release",
                "--build-std",
                "core,alloc",
            ],
        );
        power_metadata(&mut f);
        let elf = "target/hal/riscv32imc-unknown-none-elf/release/examples/hal_c3_sleep_bench";
        f.cmd
            .env("FAKE_CARGO_ELF", elf)
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "(release, features examples,bench)",
            ))
            .stdout(predicate::str::contains(format!(
                "ARGS:flash --chip esp32c3 {elf}\n"
            )));
        assert_eq!(
            read_log(&f),
            "build --release -Zbuild-std=core,alloc -p rustyfarian-esp-hal-power --target riscv32imc-unknown-none-elf --target-dir target/hal --example hal_c3_sleep_bench --no-default-features --features esp32c3,rt,unstable,examples,bench\nMCU=unset ROOT=unset\n"
        );
    }

    #[test]
    fn flash_idf_release_is_a_no_op_and_build_std_is_passed() {
        let mut f = flash_cmd(
            "flash-idf-release",
            &["idf_s3_battery", "--release", "--build-std", "core"],
        );
        power_metadata(&mut f);
        f.cmd
            .env(
                "FAKE_CARGO_ELF",
                "target/idf/xtensa-esp32s3-espidf/release/examples/idf_s3_battery",
            )
            .assert()
            .success();
        assert_eq!(
            read_log(&f),
            "+esp build --release -Zbuild-std=core --target xtensa-esp32s3-espidf --target-dir target/idf --example idf_s3_battery -p rustyfarian-esp-idf-power\nMCU=esp32s3 ROOT=rustyfarian-esp-idf-power\n"
        );
    }

    #[test]
    fn board_build_runs_the_same_cargo_as_flash_and_never_espflash() {
        let args = [
            "hal_c3_sleep_bench",
            "--release",
            "--build-std",
            "core,alloc",
        ];
        let elf = "target/hal/riscv32imc-unknown-none-elf/release/examples/hal_c3_sleep_bench";
        let mut flash = flash_cmd("build-vs-flash-f", &args);
        power_metadata(&mut flash);
        flash.cmd.env("FAKE_CARGO_ELF", elf).assert().success();

        let mut build = sub_cmd("build", "build-vs-flash-b", &args);
        power_metadata(&mut build);
        build
            .cmd
            .env("FAKE_CARGO_ELF", elf)
            .assert()
            .success()
            .stdout(predicate::str::contains("Building hal_c3_sleep_bench"))
            .stdout(predicate::str::contains("ARGS:").not())
            .stdout(predicate::str::contains("Flashing").not());
        assert_eq!(
            std::fs::read_to_string(&build.log).expect("log"),
            read_log(&flash)
        );
    }

    #[test]
    fn board_build_passes_cargos_exit_code_through() {
        let mut f = sub_cmd("build", "build-fail", &[IDF_BIN]);
        f.cmd
            .env("FAKE_CARGO_EXIT", "101")
            .assert()
            .code(101)
            .stdout(predicate::str::contains("ARGS:").not());
    }

    #[test]
    fn board_build_help_has_no_flash_only_flags() {
        let out = cargo_bin_cmd!("rustyfarian-cli")
            .args(["board", "build", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("--release"))
            .stdout(predicate::str::contains("--build-std"));
        let text = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
        for flag in ["--port", "--partition-table", "--bootloader"] {
            assert!(!text.contains(flag), "{flag} in:\n{text}");
        }
    }

    // --- board save-image ---

    #[test]
    fn save_image_idf_argv_and_skip_update_check() {
        let mut f = sub_cmd(
            "save-image",
            "si-idf",
            &[IDF_BIN, "ota-ddi-lab", "--output", "out.bin"],
        );
        std::fs::write(f.ws.join("partitions.csv"), "").expect("csv");
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_CARGO_BOOTLOADERS", IDF_BL)
            .env("FAKE_ESPFLASH_WRITE", "1")
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:save-image --merge --chip esp32c3 --partition-table partitions.csv --bootloader {IDF_BL} {IDF_ELF} out.bin\n"
            )))
            .stdout(predicate::str::contains("SKIP:true"))
            .stdout(predicate::str::contains("--port").not());
        assert!(f.ws.join("out.bin").is_file());
    }

    #[test]
    fn save_image_runs_the_same_cargo_as_flash() {
        let args = [IDF_BIN, "ota-ddi-lab", "--no-default-features"];
        let mut flash = flash_cmd("si-vs-flash-f", &args);
        flash.cmd.env("FAKE_CARGO_ELF", IDF_ELF).assert().success();

        let mut save = sub_cmd(
            "save-image",
            "si-vs-flash-s",
            &[args[0], args[1], args[2], "--output", "out.bin"],
        );
        save.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_ESPFLASH_WRITE", "1")
            .assert()
            .success();
        assert_eq!(read_log(&save), read_log(&flash));
    }

    #[test]
    fn save_image_hal_uses_manifest_partitions_without_bootloader() {
        let mut f = sub_cmd(
            "save-image",
            "si-hal",
            &["hal_c3_demo", "--output", "out.bin"],
        );
        let crate_dir = f.ws.join("crates/demo-pkg");
        std::fs::create_dir_all(&crate_dir).expect("crate dir");
        std::fs::write(crate_dir.join("partitions.csv"), "").expect("csv");
        let elf = "target/hal/riscv32imc-unknown-none-elf/debug/examples/hal_c3_demo";
        f.cmd
            .env("FAKE_CARGO_ELF", elf)
            .env("FAKE_ESPFLASH_WRITE", "1")
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:save-image --merge --chip esp32c3 --partition-table {}/partitions.csv {elf} out.bin\n",
                crate_dir.display()
            )))
            .stdout(predicate::str::contains("--bootloader").not());
    }

    #[test]
    fn save_image_hal_with_explicit_flags() {
        let mut f = sub_cmd(
            "save-image",
            "si-hal-flags",
            &[
                "hal_c3_demo",
                "--partition-table",
                "pt.csv",
                "--bootloader",
                "bl.bin",
                "--output",
                "out.bin",
            ],
        );
        std::fs::write(f.ws.join("pt.csv"), "").expect("csv");
        std::fs::write(f.ws.join("bl.bin"), "").expect("bl");
        let elf = "target/hal/riscv32imc-unknown-none-elf/debug/examples/hal_c3_demo";
        f.cmd
            .env("FAKE_CARGO_ELF", elf)
            .env("FAKE_ESPFLASH_WRITE", "1")
            .assert()
            .success()
            .stdout(predicate::str::contains(format!(
                "ARGS:save-image --merge --chip esp32c3 --partition-table pt.csv --bootloader bl.bin {elf} out.bin\n"
            )));
    }

    #[test]
    fn save_image_idf_without_bootloader_warns_and_skips_flag() {
        let mut f = sub_cmd("save-image", "si-nobl", &[IDF_BIN, "--output", "out.bin"]);
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_ESPFLASH_WRITE", "1")
            .assert()
            .success()
            .stdout(predicate::str::contains("--bootloader").not())
            .stderr(predicate::str::contains("image may not boot"));
    }

    #[test]
    fn save_image_without_output_is_a_usage_error() {
        let mut f = sub_cmd("save-image", "si-no-output", &[IDF_BIN]);
        f.cmd
            .assert()
            .code(2)
            .stderr(predicate::str::contains("--output"));
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn save_image_rejects_port() {
        let mut f = sub_cmd(
            "save-image",
            "si-port",
            &[IDF_BIN, "--output", "out.bin", "--port", "/dev/null"],
        );
        f.cmd
            .assert()
            .code(2)
            .stdout(predicate::str::contains("ARGS:").not());
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn save_image_missing_output_directory_fails_before_the_build() {
        let mut f = sub_cmd(
            "save-image",
            "si-no-dir",
            &[IDF_BIN, "--output", "nope/out.bin"],
        );
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("nope"));
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn save_image_output_that_is_a_directory_fails_before_the_build() {
        let mut f = sub_cmd("save-image", "si-dir", &[IDF_BIN, "--output", "."]);
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("is a directory"));
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn save_image_bad_partition_table_flag_fails_before_the_build() {
        let mut f = sub_cmd(
            "save-image",
            "si-bad-pt",
            &[
                IDF_BIN,
                "--partition-table",
                "missing.csv",
                "--output",
                "o.bin",
            ],
        );
        f.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("--partition-table"));
        assert_eq!(read_log(&f), "");
    }

    #[test]
    fn save_image_several_bootloaders_is_an_error_and_espflash_is_not_run() {
        let mut f = sub_cmd("save-image", "si-two-bl", &[IDF_BIN, "--output", "o.bin"]);
        let other = IDF_BL.replace("esp-idf-sys-a1", "esp-idf-sys-b2");
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_CARGO_BOOTLOADERS", format!("{IDF_BL} {other}"))
            .assert()
            .code(1)
            .stdout(predicate::str::contains("ARGS:").not())
            .stderr(predicate::str::contains("multiple IDF-built bootloaders"));
    }

    #[test]
    fn save_image_passes_cargos_failure_through() {
        let mut f = sub_cmd(
            "save-image",
            "si-cargo-fail",
            &[IDF_BIN, "--output", "o.bin"],
        );
        f.cmd
            .env("FAKE_CARGO_EXIT", "101")
            .assert()
            .code(101)
            .stdout(predicate::str::contains("ARGS:").not());
    }

    #[test]
    fn save_image_passes_espflashs_failure_through() {
        let mut f = sub_cmd("save-image", "si-esp-fail", &[IDF_BIN, "--output", "o.bin"]);
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_ESPFLASH_EXIT", "7")
            .assert()
            .code(7);
    }

    #[test]
    fn save_image_exit_zero_without_an_output_file_is_an_error() {
        let mut f = sub_cmd("save-image", "si-no-file", &[IDF_BIN, "--output", "o.bin"]);
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("wrote no image"));
    }

    #[test]
    fn save_image_replaces_a_stale_output() {
        let mut f = sub_cmd("save-image", "si-stale", &[IDF_BIN, "--output", "o.bin"]);
        std::fs::write(f.ws.join("o.bin"), "stale").expect("stale");
        // Without the opt-in write the stale file must not satisfy the check.
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("wrote no image"));
        // The run failed, so the previous image is back and no backup stays behind.
        assert_eq!(
            std::fs::read_to_string(f.ws.join("o.bin")).expect("old image"),
            "stale"
        );
        assert!(!f.ws.join(".o.bin.previous").exists());

        let mut g = sub_cmd("save-image", "si-stale-2", &[IDF_BIN, "--output", "o.bin"]);
        std::fs::write(g.ws.join("o.bin"), "stale").expect("stale");
        g.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .env("FAKE_ESPFLASH_WRITE", "1")
            .assert()
            .success();
        assert_eq!(
            std::fs::read_to_string(g.ws.join("o.bin")).expect("image"),
            "image\n"
        );
    }

    #[test]
    fn save_image_help_says_it_never_touches_a_port() {
        let out = cargo_bin_cmd!("rustyfarian-cli")
            .args(["board", "save-image", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("never touches a port"))
            .stdout(predicate::str::contains(".previous"));
        let text = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
        assert!(!text.contains("--port"), "--port in:\n{text}");
    }

    /// Replace the fake espflash by one that refuses (exit 2) a `--chip` other than the
    /// attached board's, `FAKE_BOARD_CHIP`.
    fn picky_espflash(f: &Flash) {
        let path = f.log.with_file_name("bin/espflash");
        std::fs::write(
            &path,
            "#!/bin/sh\necho \"ARGS:$*\"\nwhile [ $# -gt 0 ]; do [ \"$1\" = --chip ] && c=$2; shift; done\n[ \"$c\" = \"$FAKE_BOARD_CHIP\" ] || { echo \"chip mismatch\" >&2; exit 2; }\n",
        )
        .expect("fake");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[test]
    fn flash_chip_mismatch_is_refused_by_espflash_on_both_stacks() {
        for (name, stack_elf, board) in [
            (
                "idf_c3_watchtower_spiel",
                IDF_ELF,
                "esp32s3", // an S3 is attached, the name says C3
            ),
            (
                "hal_c3_demo",
                "target/hal/riscv32imc-unknown-none-elf/debug/examples/hal_c3_demo",
                "esp32",
            ),
        ] {
            let mut f = flash_cmd(&format!("flash-mismatch-{name}"), &[name]);
            picky_espflash(&f);
            f.cmd
                .env("FAKE_CARGO_ELF", stack_elf)
                .env("FAKE_BOARD_CHIP", board)
                .assert()
                .code(2)
                .stdout(predicate::str::contains("ARGS:flash --chip esp32c3"))
                .stderr(predicate::str::contains("chip mismatch"));
        }
    }

    #[test]
    fn flash_banner_names_the_chip() {
        let mut f = flash_cmd("flash-banner", &[IDF_BIN]);
        f.cmd
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .success()
            .stdout(predicate::str::contains("  chip            = esp32c3\n"));
    }

    #[test]
    fn xtensa_gcc_dir_is_prepended_for_s3_and_noted() {
        let mut f = flash_cmd("flash-xtensa", &["hal_s3_battery"]);
        power_metadata(&mut f);
        let home = f.log.with_file_name("dev");
        let bin = home.join(".rustup/toolchains/esp/xtensa-esp-elf/esp-14.2.0/xtensa-esp-elf/bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let gcc = bin.join("xtensa-esp32-elf-gcc");
        std::fs::write(&gcc, "").expect("gcc");
        std::fs::set_permissions(&gcc, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let path_log = f.log.with_file_name("cargo-path.txt");
        f.cmd
            .env("FAKE_CARGO_PATH_LOG", &path_log)
            .env(
                "FAKE_CARGO_ELF",
                "target/hal/xtensa-esp32s3-none-elf/debug/examples/hal_s3_battery",
            )
            .assert()
            .success()
            .stderr(predicate::str::contains(format!(
                "using {} for the build",
                bin.display()
            )));
        let seen = std::fs::read_to_string(&path_log).expect("path log");
        assert!(seen.starts_with(&format!("{}:", bin.display())), "{seen}");
    }

    #[test]
    fn xtensa_without_a_gcc_hints_and_still_builds() {
        let mut f = flash_cmd("flash-xtensa-none", &["hal_s3_battery"]);
        power_metadata(&mut f);
        f.cmd
            .env(
                "FAKE_CARGO_ELF",
                "target/hal/xtensa-esp32s3-none-elf/debug/examples/hal_s3_battery",
            )
            .assert()
            .success()
            .stderr(predicate::str::contains("export-esp.sh"));
    }

    #[test]
    fn riscv_chips_never_touch_the_path() {
        let mut f = flash_cmd("flash-riscv-path", &[IDF_BIN]);
        let path_log = f.log.with_file_name("cargo-path.txt");
        f.cmd
            .env("FAKE_CARGO_PATH_LOG", &path_log)
            .env("FAKE_CARGO_ELF", IDF_ELF)
            .assert()
            .success()
            .stderr(predicate::str::contains("xtensa").not());
        let seen = std::fs::read_to_string(&path_log).expect("path log");
        let expected = format!("{}:{SYSTEM_PATH}", f.log.with_file_name("bin").display());
        assert_eq!(seen.trim(), expected, "cargo's PATH must be unchanged");
    }

    #[test]
    fn xtensa_hal_cargo_failure_hints_at_the_esp_toolchain() {
        let mut f = flash_cmd("flash-xtensa-fail", &["hal_s3_battery"]);
        power_metadata(&mut f);
        f.cmd
            .env("FAKE_CARGO_EXIT", "101")
            .assert()
            .code(101)
            .stderr(predicate::str::contains("esp toolchain"));
    }

    /// `board monitor` with a monitor-specific fake espflash; returns the fixture root.
    fn monitor_cmd(name: &str, args: &[&str]) -> (Command, PathBuf) {
        let (mut c, dev) = base(&format!("monitor-{name}"));
        let root = dev.parent().expect("fixture root").to_path_buf();
        let path = root.join("bin").join("espflash");
        std::fs::write(
            &path,
            "#!/bin/sh\necho \"ARGS:$*\"\necho \"SKIP:$ESPFLASH_SKIP_UPDATE_CHECK\"\necho log-line-1\necho log-line-2\nif [ -n \"$FAKE_ESPFLASH_SLEEP\" ]; then exec sleep \"$FAKE_ESPFLASH_SLEEP\"; fi\nexit ${FAKE_ESPFLASH_EXIT:-0}\n",
        )
        .expect("write fake");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        c.env_remove("FAKE_ESPFLASH_SLEEP")
            .args(["board", "monitor"])
            .args(args);
        (c, root)
    }

    fn stdout_of(out: &assert_cmd::assert::Assert) -> String {
        String::from_utf8(out.get_output().stdout.clone()).expect("utf8")
    }

    #[test]
    fn monitor_argument_list() {
        let (mut c, _) = monitor_cmd("args", &["--port", "/dev/fake9"]);
        c.assert()
            .success()
            .stdout(predicate::str::contains(
                "ARGS:monitor --port /dev/fake9 --non-interactive\n",
            ))
            .stdout(predicate::str::contains("SKIP:true\n"));

        let (mut c, _) = monitor_cmd("args-env", &[]);
        c.env("ESPFLASH_PORT", "/dev/fake9")
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "ARGS:monitor --port /dev/fake9 --non-interactive\n",
            ));

        let (mut c, _) = monitor_cmd("args-flag-wins", &["--port", "/dev/flag"]);
        c.env("ESPFLASH_PORT", "/dev/fake9")
            .assert()
            .success()
            .stdout(predicate::str::contains(
                "ARGS:monitor --port /dev/flag --non-interactive\n",
            ));
    }

    #[test]
    fn monitor_zero_ports_omits_port_and_notes() {
        let (mut c, _) = monitor_cmd("zero", &[]);
        c.assert()
            .success()
            .stdout(predicate::str::contains("ARGS:monitor --non-interactive\n"))
            .stderr(predicate::str::contains("no USB serial port detected"));
    }

    #[test]
    fn monitor_timed_stop_exits_zero_quickly() {
        for (name, with_output) in [("timed", false), ("timed-out", true)] {
            let (mut c, root) = monitor_cmd(name, &["--seconds", "1"]);
            let file = root.join("log.txt");
            if with_output {
                c.arg("--output").arg(&file);
            }
            let start = std::time::Instant::now();
            let out = c.env("FAKE_ESPFLASH_SLEEP", "30").assert().code(0);
            assert!(start.elapsed() < std::time::Duration::from_secs(10));
            let stdout = stdout_of(&out);
            assert!(stdout.contains("log-line-2\n"), "{stdout}");
            if with_output {
                let log = std::fs::read_to_string(&file).expect("log file");
                assert_eq!(log, stdout);
            }
        }
    }

    #[test]
    fn monitor_output_file_equals_stdout() {
        let (mut c, root) = monitor_cmd("output", &["--port", "/dev/fake9"]);
        let file = root.join("log.txt");
        let out = c.arg("--output").arg(&file).assert().success();
        let stdout = stdout_of(&out);
        let log = std::fs::read_to_string(&file).expect("log file");
        assert_eq!(log, stdout);
        assert!(log.contains("log-line-1\nlog-line-2\n"), "{log}");
    }

    #[test]
    fn monitor_child_ending_before_the_deadline_keeps_its_code() {
        let (mut c, _) = monitor_cmd("early", &["--seconds", "30"]);
        let start = std::time::Instant::now();
        c.env("FAKE_ESPFLASH_EXIT", "3").assert().code(3);
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn monitor_interactive_omits_non_interactive_and_passes_exit_code() {
        let (mut c, _) = monitor_cmd("interactive", &["--port", "/dev/fake9", "--interactive"]);
        c.env("FAKE_ESPFLASH_EXIT", "4")
            .assert()
            .code(4)
            .stdout(predicate::str::contains("ARGS:monitor --port /dev/fake9\n"));
    }

    #[test]
    fn monitor_interactive_conflicts_exit_2_without_running_espflash() {
        for extra in [&["--seconds", "5"][..], &["--output", "x.log"][..]] {
            let (mut c, _) = monitor_cmd("interactive-conflict", &["--interactive"]);
            c.args(extra)
                .assert()
                .code(2)
                .stdout(predicate::str::contains("ARGS:").not())
                .stderr(predicate::str::contains("cannot be used with"));
        }
    }

    #[test]
    fn monitor_failing_child_code_is_passed_through() {
        let (mut c, _) = monitor_cmd("failing", &[]);
        c.env("FAKE_ESPFLASH_EXIT", "5").assert().code(5);
    }

    #[test]
    fn monitor_missing_espflash_fails_cleanly() {
        let (mut c, _) = monitor_cmd("missing", &[]);
        let empty = fixture("monitor-missing-empty-path");
        c.env("PATH", &empty)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("is it installed?"));
    }

    #[test]
    fn monitor_unwritable_output_fails_before_espflash_starts() {
        let (mut c, root) = monitor_cmd("badout", &[]);
        let file = root.join("no-such-dir").join("log.txt");
        c.arg("--output")
            .arg(&file)
            .assert()
            .code(1)
            .stdout(predicate::str::contains("ARGS:").not())
            .stderr(predicate::str::contains(file.display().to_string()));
    }

    #[test]
    fn monitor_seconds_must_be_a_positive_integer() {
        for (name, value) in [("zero", "0"), ("text", "abc")] {
            let (mut c, _) = monitor_cmd(&format!("seconds-{name}"), &["--seconds", value]);
            c.assert().code(2);
        }
    }

    #[test]
    fn monitor_seconds_beyond_the_clock_fails_before_espflash_starts() {
        let (mut c, _) = monitor_cmd("seconds-huge", &["--seconds", "18446744073709551615"]);
        c.assert()
            .code(1)
            .stdout(predicate::str::contains("ARGS:").not())
            .stderr(predicate::str::contains("is too large"));
    }

    #[test]
    fn board_help_lists_monitor() {
        let (mut c, _) = base("help-monitor");
        c.args(["board", "--help"])
            .assert()
            .success()
            .stdout(predicate::str::contains("monitor"));
    }
}

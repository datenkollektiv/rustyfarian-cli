//! `portal psk` against a fake `espflash` (a directory as the board) and a fake `sops` (a plain db
//! file), both on PATH. The first part ports `portal-psk-tests.sh` of rustyfarian-rgb-clock case by
//! case, in its order; the second part is what the script never checked.
//!
//! Every run goes through `Rig::go` or `Rig::finish`, which look for every password a fake was
//! handed, the db holds or the board holds in stdout, stderr and the argv logs of both fakes: the
//! password must be in none of them. Exit codes: 0 stored and written, 1 nothing stored or written,
//! 3 a usable `pending_password` is on file (this run's or an earlier run's); a corrupt leftover
//! is 1.

#![cfg(any(target_os = "macos", target_os = "linux"))]

#[path = "support/fake_board.rs"]
mod fake_board;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use fake_board::*;

const WRITE: &str = "espflash write-bin 0x3a0000";
const READ_BACK: &str = "espflash read-flash 0x3a0000";
const SET_PENDING: &str = "sops set pending_password";
const SET_AP: &str = "sops set ap_password";
const UNSET_PENDING: &str = "sops unset pending_password";
const OTHER: &str = "Other0Other0Other0Other0";

fn has(lines: &[String], what: &str) -> bool {
    lines.iter().any(|l| l == what)
}

fn first(lines: &[String], what: &str) -> usize {
    lines
        .iter()
        .position(|l| l == what)
        .unwrap_or_else(|| panic!("no `{what}` in {lines:#?}"))
}

fn last(lines: &[String], what: &str) -> usize {
    lines
        .iter()
        .rposition(|l| l == what)
        .unwrap_or_else(|| panic!("no `{what}` in {lines:#?}"))
}

fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

/// The run was refused: `code`, the text in stderr, and nothing written to the board.
fn refused(rig: &Rig, out: &Out, code: i32, needle: &str) {
    assert_eq!(out.code, code, "{}", out.all());
    assert!(
        out.stderr.contains(needle),
        "wanted `{needle}` in:\n{}",
        out.stderr
    );
    assert!(
        !has(&rig.order(), WRITE),
        "the board was written:\n{}",
        out.all()
    );
}

fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(Stdio::null())
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

// ---- argument and table guards --------------------------------------------------------------

#[test]
fn the_chip_is_required() {
    let rig = Rig::new();
    let out = rig.finish(rig.cmd(&["--port", PORT]));
    assert_eq!(out.code, 2, "{}", out.all());
    assert!(out.stderr.contains("--chip"), "{}", out.stderr);
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
}

#[test]
fn a_local_table_without_portal_psk_is_refused_before_anything_runs() {
    let rig = Rig::new();
    fs::write(
        rig.work.join("partitions.csv"),
        "nvs,data,nvs,0x9000,0x6000,\n",
    )
    .unwrap();
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "partitions.csv has no portal_psk row");
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
}

#[test]
fn a_local_portal_psk_that_is_not_one_sector_is_refused() {
    let rig = Rig::new();
    fs::write(
        rig.work.join("partitions.csv"),
        "portal_psk,data,undefined,0x3a0000,0x2000,\n",
    )
    .unwrap();
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "exactly 0x1000");
    assert!(out.stderr.contains("0x2000"));
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
}

#[test]
fn a_missing_default_table_points_at_the_flag() {
    let rig = Rig::new();
    fs::remove_file(rig.work.join("partitions.csv")).unwrap();
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "pass --partition-table FILE");
    assert!(rig.espflash_log().is_empty());
}

#[test]
fn a_board_table_without_portal_psk_is_refused_before_any_password_is_made() {
    let rig = Rig::new();
    rig.set_board_table(Some("nvs,data,nvs,0x9000,0x6000,\n"));
    let out = rig.go(&[]);
    refused(
        &rig,
        &out,
        1,
        "the board's partition table has no portal_psk row",
    );
    assert!(rig.sops_log().is_empty());
    assert!(rig.db_get(MAC, "ap_password").is_none());
}

#[test]
fn a_board_whose_portal_psk_is_not_at_the_local_offset_is_refused() {
    let rig = Rig::new();
    rig.set_board_table(Some("portal_psk,data,undefined,0x3b0000,0x1000,\n"));
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "not 0x3a0000");
    assert!(out.stderr.contains("is at 0x3b0000"));
    assert!(rig.sops_log().is_empty());
}

#[test]
fn a_board_portal_psk_of_another_size_is_refused() {
    let rig = Rig::new();
    rig.set_board_table(Some("portal_psk,data,undefined,0x3a0000,0x2000,\n"));
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "(size 0x2000), not 0x3a0000 (size 0x1000)");
    assert!(rig.sops_log().is_empty());
}

#[test]
fn a_blank_board_has_no_readable_table() {
    let rig = Rig::new();
    rig.set_board_table(None);
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "the board has no readable partition table");
    assert!(rig.sops_log().is_empty());
}

#[test]
fn a_store_that_git_does_not_ignore_is_refused_before_anything_is_stored() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let rig = Rig::new();
    git(&rig.work, &["init", "-q"]);
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "is not git-ignored");
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
    assert!(!rig.store.exists(), "the refused store was created");
    assert!(rig.lock_files().is_empty());
}

#[test]
fn an_ignored_store_in_a_work_tree_is_used() {
    if !git_available() {
        eprintln!("skipped: git is not installed");
        return;
    }
    let rig = Rig::new();
    git(&rig.work, &["init", "-q"]);
    fs::write(rig.work.join(".gitignore"), "store/\n").unwrap();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(rig.store.exists());
}

#[test]
fn a_missing_git_is_not_reported_as_not_ignored() {
    let rig = Rig::new();
    let out = rig.finish({
        let mut c = rig.std_cmd(&[]);
        c.env("PATH", &rig.bin);
        c
    });
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(out.stderr.contains("is git installed?"), "{}", out.stderr);
    assert!(!out.stderr.contains("is not git-ignored"));
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
}

// ---- the write ------------------------------------------------------------------------------

#[test]
fn writes_a_psk_sector_at_the_tables_offset_for_the_device_id() {
    let rig = Rig::new();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stdout.contains(&format!(
            "Portal PSK for {DEVICE_ID} (MAC {MAC}) written at 0x3a0000, read back and stored in {}",
            rig.store.display()
        )),
        "{}",
        out.stdout
    );
    let log = rig.espflash_log();
    let tmp = rig.tmp.display().to_string();
    assert!(log.contains("board-info --port /dev/fake-port\n"), "{log}");
    assert!(log.contains("read-flash --chip esp32c3 --port /dev/fake-port 0x8000 0xc00 "));
    assert!(log.contains("partition-table --to-csv -o "));
    assert!(log.contains("write-bin --chip esp32c3 --port /dev/fake-port 0x3a0000 "));
    assert!(log.contains("read-flash --chip esp32c3 --port /dev/fake-port 0x3a0000 0x1000 "));
    assert!(
        log.contains(&tmp),
        "the files are in the private temp directory"
    );

    let psk = rig.ap().expect("ap_password");
    assert_eq!(psk.len(), 24);
    assert!(psk.bytes().all(|b| b.is_ascii_alphanumeric()));
    // 4096 bytes: RCPK, version, length, the password, CRC-32, then 0xFF.
    assert!(rig.board_sector().expect("sector") == Rig::sector(&psk));
    assert_eq!(rig.db_get(MAC, "device_id").as_deref(), Some(DEVICE_ID));
    assert_eq!(
        rig.pending(),
        None,
        "a successful run leaves no pending_password"
    );
}

#[test]
fn the_store_is_created_encrypted_in_place_with_mode_600() {
    let rig = Rig::new();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(rig.store_mode(), 0o600);
    let log = rig.sops_log();
    assert!(log.contains(&format!("--encrypt --in-place {}\n", rig.store.display())));
    // The password is stored under the full MAC; the index names no value.
    assert!(log.contains(&format!(
        "set --value-stdin {} [\"{MAC}\"][\"ap_password\"]\n",
        rig.store.display()
    )));
    assert!(log.contains(&format!("[\"{MAC}\"][\"device_id\"]\n")));
}

#[test]
fn pending_is_stored_before_the_write_and_promoted_only_after_the_read_back() {
    let rig = Rig::new();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    let order = rig.order();
    assert_eq!(order.iter().filter(|l| *l == SET_PENDING).count(), 1);
    assert_eq!(order.iter().filter(|l| *l == SET_AP).count(), 1);
    let (pending, write) = (first(&order, SET_PENDING), first(&order, WRITE));
    let (read_back, promote) = (last(&order, READ_BACK), last(&order, SET_AP));
    assert!(
        pending < write && write < read_back && read_back < promote,
        "{order:#?}"
    );
    assert!(promote < last(&order, UNSET_PENDING));
}

#[test]
fn every_board_command_went_to_the_pinned_port_and_chip() {
    let rig = Rig::new();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    for line in rig.espflash_log().lines() {
        if line.starts_with("partition-table") {
            continue;
        }
        assert!(line.contains("--port /dev/fake-port"), "{line}");
        if !line.starts_with("board-info") {
            assert!(line.contains("--chip esp32c3"), "{line}");
        }
    }
}

// ---- a failed rotation keeps both passwords on file -----------------------------------------

#[test]
fn a_failed_write_keeps_the_boards_password_as_ap_password() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_PSK_WRITE_FAIL", "1")]);
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(
        out.stderr.contains("the write to 0x3a0000 failed"),
        "{}",
        out.stderr
    );
    assert!(!has(&rig.order(), SET_AP), "no password may be promoted");
    assert_eq!(rig.ap().as_deref(), Some(OLD));
    assert_eq!(rig.board_psk().as_deref(), Some(OLD));
    let pending = rig.pending().expect("the new password is pending");
    assert_ne!(pending, OLD);
}

#[test]
fn a_read_back_that_differs_keeps_both_passwords_on_file() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_PSK_WRITE_CORRUPT", "1")]);
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(
        out.stderr.contains("differs from the record"),
        "{}",
        out.stderr
    );
    assert!(has(&rig.order(), READ_BACK));
    assert!(!has(&rig.order(), SET_AP));
    assert_eq!(rig.ap().as_deref(), Some(OLD));
    assert!(rig.pending().is_some_and(|p| p != OLD));
}

#[test]
fn a_pending_password_the_board_holds_is_promoted_before_the_new_rotation() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stderr.contains("it is now the stored ap_password"),
        "{}",
        out.stderr
    );
    assert!(has(&rig.order(), UNSET_PENDING));
    let ap = rig.ap().expect("ap_password");
    assert_eq!(rig.board_psk().as_deref(), Some(ap.as_str()));
    assert!(ap != OLD && ap != MID);
    assert_eq!(rig.pending(), None);
}

#[test]
fn a_pending_password_the_board_does_not_hold_is_dropped() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(OLD));
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stderr.contains("its pending password is dropped"),
        "{}",
        out.stderr
    );
    assert!(
        !out.stderr.contains("matches neither"),
        "the board holds the stored password"
    );
    let ap = rig.ap().expect("ap_password");
    assert_eq!(rig.board_psk().as_deref(), Some(ap.as_str()));
    assert!(ap != OLD && ap != MID);
    assert_eq!(rig.pending(), None);
}

// ---- one board for the whole run ------------------------------------------------------------

#[test]
fn a_board_swapped_before_the_write_gets_nothing() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_SWAP_AFTER", "1")]);
    refused(
        &rig,
        &out,
        3,
        &format!("is no longer {DEVICE_ID}; stopped before the write"),
    );
    assert!(
        out.stderr
            .contains(&format!("it now answers with MAC {SWAP_MAC}, not {MAC}"))
    );
    assert_eq!(rig.board_psk().as_deref(), Some(OLD));
    assert_eq!(rig.ap().as_deref(), Some(OLD));
}

#[test]
fn a_board_swapped_after_the_write_is_not_promoted() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_SWAP_AFTER", "2")]);
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(
        out.stderr
            .contains("stopped before storing the password as ap_password"),
        "{}",
        out.stderr
    );
    assert!(has(&rig.order(), WRITE));
    assert!(!has(&rig.order(), SET_AP));
    assert_eq!(rig.ap().as_deref(), Some(OLD));
    assert!(rig.pending().is_some_and(|p| p != OLD));
}

#[test]
fn no_unique_port_stops_the_run_before_any_board_command() {
    let rig = Rig::new();
    let store = rig.store.display().to_string();
    let out = rig.finish(rig.cmd(&["--chip", "c3", "--store", &store]));
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(
        out.stderr.contains("no USB serial port detected"),
        "{}",
        out.stderr
    );
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());

    rig.add_port(1);
    rig.add_port(2);
    let out = rig.finish(rig.cmd(&["--chip", "c3", "--store", &store]));
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(
        out.stderr.contains("several USB serial ports detected"),
        "{}",
        out.stderr
    );
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
}

#[test]
fn a_single_detected_port_or_the_env_variable_is_used_and_the_flag_wins() {
    let rig = Rig::new();
    rig.add_port(1);
    let store = rig.store.display().to_string();
    let out = rig.finish(rig.cmd(&["--chip", "c3", "--store", &store]));
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(rig.espflash_log().contains(&format!(
            "--port {}",
            rig.dev
                .join(if cfg!(target_os = "macos") {
                    "cu.usbmodem1"
                } else {
                    "ttyACM1"
                })
                .display()
        )));

    rig.add_port(2);
    let mut c = rig.cmd(&["--chip", "c3", "--store", &store, "--no-board-table"]);
    c.env("ESPFLASH_PORT", "/dev/from-env");
    rig.clear_logs();
    let out = rig.finish(c);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(rig.espflash_log().contains("--port /dev/from-env"));

    let mut c = rig.cmd(&[
        "--chip",
        "c3",
        "--store",
        &store,
        "--port",
        "/dev/from-flag",
    ]);
    c.env("ESPFLASH_PORT", "/dev/from-env");
    rig.clear_logs();
    let out = rig.finish(c);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(rig.espflash_log().contains("--port /dev/from-flag"));
    assert!(!rig.espflash_log().contains("from-env"));
}

#[test]
fn a_board_of_another_chip_is_never_written() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_CHIP", "esp32c6")]);
    refused(&rig, &out, 1, "the board is a esp32c6, not a esp32c3");
    assert!(rig.sops_log().is_empty());
    assert_eq!(rig.board_psk().as_deref(), Some(OLD));
}

// ---- a failed step stops the run ------------------------------------------------------------

#[test]
fn a_failed_store_stops_the_run_before_the_board_is_written() {
    let rig = Rig::new();
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_SET", "1")]);
    refused(&rig, &out, 1, "nothing was written to the board");
    assert!(
        out.stderr.contains("could not record the device id"),
        "{}",
        out.stderr
    );
}

#[test]
fn a_failed_store_encryption_leaves_no_clear_text_store() {
    let rig = Rig::new();
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_ENCRYPT", "1")]);
    refused(&rig, &out, 1, "could not create the encrypted store");
    assert!(!rig.store.exists(), "a clear-text store was left behind");
    let order = rig.order().join("\n");
    assert!(!order.contains("sops set"), "{order}");
    assert!(!order.contains("write-bin"), "{order}");
    assert!(rig.lock_files().is_empty(), "{:?}", rig.lock_files());
    assert!(rig.leftover_dirs().is_empty());
}

#[test]
fn a_failed_pending_write_stops_the_run_before_the_board_is_written() {
    let rig = Rig::new();
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_SET", "pending_password")]);
    refused(&rig, &out, 1, "could not store the password");
    assert_eq!(rig.pending(), None);
    assert_eq!(rig.board_psk(), None);
}

#[test]
fn the_hal_tier_needs_no_board_table_and_writes_the_same_offset() {
    let rig = Rig::new();
    rig.set_board_table(None);
    let out = rig.go(&["--no-board-table"]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(out.stdout.contains("written at 0x3a0000"));
    let log = rig.espflash_log();
    assert!(log.contains("write-bin --chip esp32c3 --port /dev/fake-port 0x3a0000"));
    assert!(
        !log.contains("0x8000"),
        "the board's table must not be read:\n{log}"
    );
}

// ---- entries per board, one run per store ---------------------------------------------------

#[test]
fn two_boards_with_one_device_id_keep_two_passwords() {
    let rig = Rig::new();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    let first_psk = rig.ap().expect("first board");
    assert!(
        out.stdout
            .contains(&format!("Portal PSK for {DEVICE_ID} (MAC {MAC})"))
    );

    rig.set_mac(TWIN_MAC);
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stdout
            .contains(&format!("Portal PSK for {DEVICE_ID} (MAC {TWIN_MAC})"))
    );
    let second = rig.db_get(TWIN_MAC, "ap_password").expect("twin entry");
    assert_eq!(
        rig.ap().as_deref(),
        Some(first_psk.as_str()),
        "the first entry is untouched"
    );
    assert_ne!(second, first_psk);
    assert_eq!(
        rig.db_get(TWIN_MAC, "device_id").as_deref(),
        Some(DEVICE_ID)
    );
    assert!(
        rig.lock_files().is_empty(),
        "no store lock after a successful run"
    );
}

#[test]
fn a_store_held_by_a_live_run_is_refused_before_any_store_or_write() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let lock = format!("{}.lock", rig.store.display());
    let pid = std::process::id();
    fs::write(&lock, format!("{pid}\n")).unwrap();
    let out = rig.go(&[]);
    refused(
        &rig,
        &out,
        1,
        &format!("another portal psk run (pid {pid}) holds {lock}"),
    );
    assert!(!rig.sops_log().contains("set"), "{}", rig.sops_log());
    assert_eq!(
        fs::read_to_string(&lock).unwrap(),
        format!("{pid}\n"),
        "the other run's lock stays"
    );
    assert_eq!(rig.leftover_dirs(), Vec::<String>::new());
}

#[test]
fn a_lock_without_a_pid_counts_as_held_and_is_never_removed() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let lock = format!("{}.lock", rig.store.display());
    fs::write(&lock, "").unwrap();
    let out = rig.go(&[]);
    refused(
        &rig,
        &out,
        1,
        "held by pid <none>, which is not running; remove it by hand",
    );
    assert!(Path::new(&lock).exists());
    assert!(!rig.sops_log().contains("set"));
}

#[test]
fn a_lock_left_by_a_finished_run_stops_the_run_and_names_the_file() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let lock = format!("{}.lock", rig.store.display());
    let mut done = Command::new("true").spawn().expect("true");
    let pid = done.id();
    done.wait().expect("wait");
    fs::write(&lock, format!("{pid}\n")).unwrap();
    let out = rig.go(&[]);
    refused(
        &rig,
        &out,
        1,
        &format!("held by pid {pid}, which is not running; remove it by hand"),
    );
    assert!(out.stderr.contains(&lock));
    assert_eq!(fs::read_to_string(&lock).unwrap(), format!("{pid}\n"));

    // The operator removes it by hand, and the next run goes through.
    fs::remove_file(&lock).unwrap();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(has(&rig.order(), WRITE));
}

#[test]
fn a_pid_of_zero_in_the_lock_is_not_a_live_holder() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let lock = format!("{}.lock", rig.store.display());
    fs::write(&lock, "0\n").unwrap();
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "held by pid <none>, which is not running");
}

/// The write delay of the overlap test: it must exceed the start-up spread of the four processes,
/// or a late run finds the lock already released and wins, leaving nobody refused.
const OVERLAP_DELAY_S: &str = "4";

#[test]
fn four_runs_at_once_each_win_the_lock_or_are_refused() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let outs: Vec<Out> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let mut c = rig.std_cmd(&[]);
                c.env("FAKE_WRITE_DELAY", OVERLAP_DELAY_S);
                s.spawn(move || c.output().expect("run"))
            })
            .collect();
        handles
            .into_iter()
            .map(|h| Rig::collect(h.join().expect("join")))
            .collect()
    });
    for o in &outs {
        rig.assert_no_leak(o);
    }
    let won = outs.iter().filter(|o| o.code == 0).count();
    let lost = outs
        .iter()
        .filter(|o| {
            o.code == 1
                && o.stderr.contains(&format!("{}.lock", rig.store.display()))
                && o.stderr.contains("holds")
        })
        .count();
    assert!(
        won >= 1 && lost >= 1 && won + lost == 4,
        "won {won}, lost {lost}:\n{}",
        outs.iter().map(Out::all).collect::<String>()
    );
    let ap = rig.ap().expect("ap_password");
    assert_eq!(rig.board_psk().as_deref(), Some(ap.as_str()));
    assert_eq!(rig.pending(), None);
    assert!(rig.lock_files().is_empty(), "{:?}", rig.lock_files());
    assert!(rig.leftover_dirs().is_empty());
}

#[test]
fn a_failed_run_releases_its_lock_and_its_temp_directory() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_PSK_WRITE_FAIL", "1")]);
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(rig.lock_files().is_empty());
    assert!(rig.leftover_dirs().is_empty());
}

// ---- the store file itself ------------------------------------------------------------------

#[test]
fn an_existing_store_with_broad_permissions_is_made_private() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    fs::set_permissions(&rig.store, fs::Permissions::from_mode(0o644)).unwrap();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(rig.store_mode(), 0o600);
}

#[test]
fn the_store_is_private_again_after_every_sops_write() {
    // sops rewrites the file and the fake leaves it at 644 after each write.
    let rig = Rig::new();
    let out = rig.go_env(&[], &[("FAKE_SOPS_RESET_MODE", "1")]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(rig.store_mode(), 0o600);

    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go_env(&[], &[("FAKE_SOPS_RESET_MODE", "1")]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(rig.store_mode(), 0o600);
}

/// Clears the immutable flag when dropped, so the temp directory can be removed even on a panic.
struct Unlock(std::path::PathBuf);

impl Drop for Unlock {
    fn drop(&mut self) {
        let _ = Command::new("chflags").arg("nouchg").arg(&self.0).status();
    }
}

#[test]
fn a_failed_chmod_after_the_pending_write_exits_3() {
    // `chflags uchg` makes the chmod fail with EPERM; Linux needs root for `chattr +i`.
    let flags_work = cfg!(target_os = "macos")
        && Command::new("chflags")
            .arg("-h")
            .arg("nouchg")
            .arg("/nonexistent")
            .output()
            .is_ok();
    if !flags_work {
        eprintln!("skipped: needs `chflags uchg` (macOS) to make the store un-chmod-able");
        return;
    }
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let _unlock = Unlock(rig.store.clone());
    let out = rig.go_env(&[], &[("FAKE_SOPS_LOCK_AFTER_SET", "pending_password")]);
    refused(&rig, &out, 3, "could not make");
    assert!(
        out.stderr.contains("chmod 600"),
        "the chmod error is shown:\n{}",
        out.stderr
    );
    assert!(rig.pending().is_some(), "pending_password is on file");
}

#[test]
fn a_store_that_is_a_symlink_is_refused() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let real = rig.store.with_extension("real");
    fs::rename(&rig.store, &real).unwrap();
    std::os::unix::fs::symlink(&real, &rig.store).unwrap();
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "is a symlink; refusing to use it");
    assert!(rig.sops_log().is_empty());
    assert!(rig.lock_files().is_empty());
}

#[test]
fn a_store_swapped_for_a_symlink_after_a_write_is_caught() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    // The fake sops replaces the store by a symlink right after it sets the pending password.
    let out = rig.go_env(&[], &[("FAKE_SOPS_SYMLINK_AFTER_SET", "pending_password")]);
    refused(&rig, &out, 3, "is a symlink; refusing to use it");
    assert!(
        rig.pending().is_some(),
        "the written pending_password is on file"
    );
    assert!(!has(&rig.order(), SET_AP), "no password may be promoted");
}

#[test]
fn a_group_writable_store_directory_is_refused_before_the_board_is_contacted() {
    for extra in [&[][..], &["--dry-run"][..]] {
        let rig = Rig::new();
        let dir = rig.make_store_dir();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o770)).unwrap();
        let out = rig.go(extra);
        refused(&rig, &out, 1, "mode 0770");
        assert!(out.stderr.contains("chmod go-w"), "{}", out.stderr);
        assert!(
            out.stderr.contains("(nothing was stored or written)"),
            "{}",
            out.stderr
        );
        assert!(rig.order().is_empty(), "{extra:?}: {:?}", rig.order());
        assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
        assert!(rig.lock_files().is_empty());
    }
}

#[test]
fn a_store_directory_made_by_the_run_is_private() {
    let rig = Rig::new();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(mode_of(rig.store.parent().unwrap()), 0o700);
}

#[test]
fn an_unaligned_offset_in_the_local_table_is_refused_before_the_board() {
    let rig = Rig::new();
    fs::write(
        rig.work.join("partitions.csv"),
        "portal_psk,data,undefined,0x3a0100,0x1000,\n",
    )
    .unwrap();
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "partitions.csv: partition \"portal_psk\"");
    assert!(
        out.stderr.contains("offset 0x3a0100") && out.stderr.contains("not a multiple of 0x1000"),
        "{}",
        out.stderr
    );
    assert!(rig.order().is_empty(), "the board was contacted");
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
}

#[test]
fn an_unaligned_offset_in_the_boards_table_is_refused_before_any_store_or_write() {
    let rig = Rig::new();
    rig.set_board_table(Some("portal_psk,data,undefined,0x3a0100,0x1000,\n"));
    let out = rig.go(&[]);
    refused(
        &rig,
        &out,
        1,
        "the board's partition table: partition \"portal_psk\"",
    );
    assert!(
        out.stderr.contains("not a multiple of 0x1000"),
        "{}",
        out.stderr
    );
    assert!(rig.sops_log().is_empty());
    assert!(!rig.order().iter().any(|l| l.starts_with("sops")));
    assert!(rig.db_get(MAC, "ap_password").is_none());
}

#[test]
fn a_store_that_is_a_directory_is_refused() {
    let rig = Rig::new();
    fs::create_dir_all(&rig.store).unwrap();
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "is not a regular file; refusing to use it");
    assert!(rig.sops_log().is_empty());
}

#[test]
fn a_store_path_with_a_leading_dash_reaches_sops_as_a_path() {
    let rig = Rig::new();
    let out = rig.finish(rig.cmd(&["--chip", "c3", "--port", PORT, "--store=-dash.yaml"]));
    assert_eq!(out.code, 0, "{}", out.all());
    let log = rig.sops_log();
    assert!(log.contains("--encrypt --in-place ./-dash.yaml\n"), "{log}");
    assert!(!log.contains(" -dash.yaml"), "{log}");
    assert!(rig.work.join("-dash.yaml").exists());
}

// ---- dry run --------------------------------------------------------------------------------

#[test]
fn a_dry_run_prints_the_steps_and_touches_neither_board_nor_store() {
    let rig = Rig::new();
    let out = rig.go(&["--dry-run"]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stdout
            .contains("write-bin --chip esp32c3 --port /dev/fake-port 0x3a0000 "),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("sops set --value-stdin"));
    assert!(out.stdout.contains("'[\"<MAC>\"][\"pending_password\"]'"));
    assert!(out.stdout.contains("never on the command line"));
    assert!(
        out.stdout
            .contains("read-flash --chip esp32c3 --port /dev/fake-port 0x8000 0xc00 ")
    );
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
    assert!(!rig.store.exists(), "a dry run never creates the store");
    assert!(rig.lock_files().is_empty() && rig.leftover_dirs().is_empty());
    assert!(rig.db_get(MAC, "pending_password").is_none() && rig.board_sector().is_none());
    assert!(rig.secrets().is_empty(), "a dry run makes no password");
    assert_eq!(fs::read_to_string(rig.board.join("table")).unwrap(), TABLE);
}

#[test]
fn a_dry_run_with_no_board_table_skips_that_step() {
    let rig = Rig::new();
    let out = rig.go(&["--dry-run", "--no-board-table"]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(!out.stdout.contains("0x8000"));
    assert!(out.stdout.contains("--no-board-table"));
}

#[test]
fn a_dry_run_still_refuses_without_a_port_or_with_a_bad_table() {
    let rig = Rig::new();
    let store = rig.store.display().to_string();
    let out = rig.finish(rig.cmd(&["--chip", "c3", "--store", &store, "--dry-run"]));
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(out.stderr.contains("no USB serial port detected"));
    fs::write(
        rig.work.join("partitions.csv"),
        "nvs,data,nvs,0x9000,0x6000,\n",
    )
    .unwrap();
    let out = rig.go(&["--dry-run"]);
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(out.stderr.contains("has no portal_psk row"));
    assert!(rig.espflash_log().is_empty() && rig.sops_log().is_empty());
}

// ---- beyond the script ----------------------------------------------------------------------

#[test]
fn the_midway_consumer_writes_its_own_offset_and_labels_the_base_mac() {
    let rig = Rig::new();
    let midway =
        "factory,app,factory,0x10000,0x300000,\nportal_psk,data,undefined,0x3c0000,0x1000,\n";
    fs::write(rig.work.join("partitions-fleet.csv"), midway).unwrap();
    rig.set_board_table(Some(midway));
    rig.set_mac("a0:f2:62:a5:71:68");
    let store = rig.store.display().to_string();
    let args: Vec<&str> = vec![
        "--chip",
        "c3",
        "--store",
        &store,
        "--port",
        PORT,
        "--partition-table",
        "partitions-fleet.csv",
        "--prefix",
        "diceroller",
    ];
    let run = |extra: &[&str]| {
        let mut all = args.clone();
        all.extend_from_slice(extra);
        let mut c = rig.cmd(&all);
        c.env("FAKE_PSK_ADDR", "0x3c0000");
        rig.finish(c)
    };
    let out = run(&["--id-mac", "base"]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stdout
            .contains("Portal PSK for diceroller-7168 (MAC a0:f2:62:a5:71:68) written at 0x3c0000"),
        "{}",
        out.stdout
    );
    assert_eq!(
        rig.db_get("a0:f2:62:a5:71:68", "device_id").as_deref(),
        Some("diceroller-7168")
    );
    assert!(
        rig.espflash_log()
            .contains("write-bin --chip esp32c3 --port /dev/fake-port 0x3c0000 ")
    );

    // The default rule is the SoftAP one: byte 5 plus one.
    let out = run(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(
        rig.db_get("a0:f2:62:a5:71:68", "device_id").as_deref(),
        Some("diceroller-7169")
    );
}

#[test]
fn no_prefix_labels_the_bare_four_digits() {
    let rig = Rig::new();
    let store = rig.store.display().to_string();
    let out = rig.finish(rig.cmd(&["--chip", "c3", "--store", &store, "--port", PORT]));
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(rig.db_get(MAC, "device_id").as_deref(), Some("abcd"));
}

#[test]
fn portal_psk_from_the_environment_is_ignored() {
    let rig = Rig::new();
    let wanted = "Fromenv1Fromenv1Fromenv1";
    let out = rig.go_env(&[], &[("PORTAL_PSK", wanted)]);
    assert_eq!(out.code, 0, "{}", out.all());
    let psk = rig.ap().expect("ap_password");
    assert_ne!(psk, wanted);
    assert!(!out.all().contains(wanted) && !rig.sops_log().contains(wanted));
}

fn interrupted_mid_write(signal: &str) {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let mut cmd = rig.std_cmd(&[]);
    cmd.env("FAKE_WRITE_DELAY", "4")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // The mode check below must hold under the common umask 022, whatever the test machine's is.
    // SAFETY: `umask` is async-signal-safe and touches no memory.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o022);
            Ok(())
        });
    }
    let child = cmd.spawn().expect("spawn");
    let pid = child.id();

    let deadline = SystemTime::now() + Duration::from_secs(30);
    while !has(&rig.order(), WRITE) {
        assert!(SystemTime::now() < deadline, "the write never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    // While the write runs, the clear-text copies are in one private directory.
    let dirs = rig.leftover_dirs();
    assert_eq!(dirs.len(), 1, "{dirs:?}");
    let dir = rig.tmp.join(&dirs[0]);
    assert_eq!(mode_of(&dir), 0o700);
    let record = dir.join("psk-record.bin");
    assert_eq!(mode_of(&record), 0o600);
    let pending = rig.pending().expect("pending is stored before the write");
    assert!(fs::read(&record).unwrap() == Rig::sector(&pending));

    let sent = Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .status()
        .expect("kill");
    assert!(sent.success());
    let out = Rig::collect(child.wait_with_output().expect("wait"));
    rig.assert_no_leak(&out);
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(
        out.stderr
            .contains("interrupted before reading the sector back"),
        "{}",
        out.stderr
    );
    assert!(rig.leftover_dirs().is_empty(), "the temp directory must go");
    assert!(rig.lock_files().is_empty(), "the lock must go");

    // The write finished before the run stopped: the next run promotes it.
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stderr.contains("it is now the stored ap_password"),
        "{}",
        out.stderr
    );
}

#[test]
fn sigterm_mid_run_leaves_no_temp_directory_or_lock() {
    interrupted_mid_write("TERM");
}

#[test]
fn ctrl_c_mid_run_leaves_no_temp_directory_or_lock() {
    interrupted_mid_write("INT");
}

#[test]
fn stale_directories_of_this_command_are_swept_and_others_are_left() {
    let rig = Rig::new();
    let make = |name: &str, age: Duration| {
        let dir = rig.tmp.join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("psk-record.bin"), "left behind").unwrap();
        fs::File::open(&dir)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
        dir
    };
    let old = make("rustyfarian-portal-psk-old", Duration::from_secs(2 * 3600));
    let young = make("rustyfarian-portal-psk-young", Duration::from_secs(600));
    let other = make("other-tool-old", Duration::from_secs(2 * 3600));
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        !old.exists(),
        "an hour-old directory of this command is swept"
    );
    assert!(young.exists() && other.exists());
}

#[test]
fn a_tool_that_echoes_every_password_is_scrubbed() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(OLD));
    let echo = format!("old={OLD} pending={MID}");
    let out = rig.go_env(
        &[],
        &[
            ("FAKE_ECHO_STDERR", echo.as_str()),
            ("FAKE_ECHO_SECTOR", "1"),
            ("FAKE_PSK_WRITE_FAIL", "1"),
        ],
    );
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(out.stderr.contains("old=*** pending=***"), "{}", out.stderr);
    assert!(out.stderr.contains("wrote ***"), "{}", out.stderr);
    assert!(!out.all().contains(OLD) && !out.all().contains(MID));
}

#[test]
fn sops_output_is_scrubbed_too() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let echo = format!("the old one was {OLD}");
    let out = rig.go_env(
        &[],
        &[
            ("FAKE_SOPS_FAIL_SET", "ap_password"),
            ("FAKE_SOPS_ECHO_STDIN", "1"),
            ("FAKE_SOPS_ECHO", echo.as_str()),
        ],
    );
    assert_eq!(out.code, 3, "{}", out.all());
    assert!(out.stderr.contains("the old one was ***"), "{}", out.stderr);
    assert!(out.stderr.contains("value: ***"), "{}", out.stderr);
    assert_eq!(rig.ap().as_deref(), Some(OLD));
    assert!(rig.pending().is_some());
}

#[test]
fn a_failed_decrypt_is_an_error_and_never_an_absent_key() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_DECRYPT", "1")]);
    refused(
        &rig,
        &out,
        1,
        "sops decrypt failed: fake sops: decrypt failed: no matching key",
    );
    // Nothing was written or removed: the pending password the board holds is still on file.
    let order = rig.order();
    assert!(
        !order
            .iter()
            .any(|l| l.starts_with("sops set") || l.starts_with("sops unset")),
        "{order:#?}"
    );
    assert_eq!(rig.pending().as_deref(), Some(MID));
    assert_eq!(rig.ap().as_deref(), Some(OLD));
    assert_eq!(rig.board_psk().as_deref(), Some(MID));
}

#[test]
fn an_absent_key_is_no_pending_password() {
    let rig = Rig::new();
    rig.seed(None, None, None);
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(!out.stderr.contains("earlier run"));
    // Only the first decrypt is the reconciliation's; the rest read back what was set.
    assert!(rig.ap().is_some());
}

#[test]
fn a_decrypt_that_is_not_json_is_an_error_that_shows_none_of_it() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go_env(&[], &[("FAKE_SOPS_GARBAGE", "1")]);
    refused(&rig, &out, 1, "not JSON (its output is not shown)");
    assert!(!out.all().contains("not json:"));
}

#[test]
fn a_failed_read_back_of_the_pending_password_stops_before_the_write() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    // Decrypt calls: the reconciliation, the device id's read-back, then the pending password's.
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_DECRYPT", "3")]);
    refused(&rig, &out, 3, "sops decrypt failed");
    assert!(has(&rig.order(), SET_PENDING));
    assert_eq!(rig.board_psk().as_deref(), Some(OLD));
}

#[test]
fn a_set_that_stores_nothing_is_caught_by_the_read_back() {
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_SOPS_IGNORE_SET", "pending_password")]);
    refused(&rig, &out, 3, "differs from what was stored");
    assert_eq!(rig.board_psk().as_deref(), Some(OLD));
}

#[test]
fn a_failed_promotion_of_the_earlier_password_stops_the_run() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_SET", "ap_password")]);
    refused(
        &rig,
        &out,
        3,
        "could not promote the earlier run's password",
    );
    assert_eq!(rig.pending().as_deref(), Some(MID), "it stays on file");
    assert_eq!(rig.ap().as_deref(), Some(OLD));
    assert!(!has(&rig.order(), UNSET_PENDING));
}

#[test]
fn a_sector_that_matches_neither_password_is_said_so() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(OTHER));
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(out.stderr.contains("its pending password is dropped"));
    assert!(
        out.stderr
            .contains("matches neither that pending password nor the stored ap_password"),
        "{}",
        out.stderr
    );

    // A blank board matches neither, either; with no stored password there is nothing to match.
    rig.seed(None, Some(MID), None);
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(out.stderr.contains("matches neither"), "{}", out.stderr);
}

#[test]
fn a_board_swapped_at_each_mac_check_gets_nothing() {
    // With a leftover the MAC is read at the start (the run's own reference), before the
    // reconciliation, before the write and before the promotion. Swapping after call n makes read
    // n+1 differ: 1 the reconciliation, 2 the write, 3 the promotion.
    for (after, class, needle, written) in [
        (
            "1",
            3,
            "stopped before reconciling the earlier run's pending password",
            false,
        ),
        ("2", 3, "stopped before the write", false),
        (
            "3",
            3,
            "stopped before storing the password as ap_password",
            true,
        ),
    ] {
        let rig = Rig::new();
        rig.seed(Some(OLD), Some(MID), Some(OLD));
        let out = rig.go_env(&[], &[("FAKE_SWAP_AFTER", after)]);
        assert_eq!(out.code, class, "swap after {after}: {}", out.all());
        assert!(
            out.stderr.contains(needle),
            "swap after {after}: {}",
            out.stderr
        );
        assert_eq!(has(&rig.order(), WRITE), written, "swap after {after}");
        if after == "1" {
            assert_eq!(rig.pending().as_deref(), Some(MID), "nothing was changed");
            assert!(!has(&rig.order(), READ_BACK));
        }
    }
}

#[test]
fn an_unreadable_board_sector_stops_the_reconciliation_unchanged() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go_env(&[], &[("FAKE_PSK_READ_FAIL", "1")]);
    refused(
        &rig,
        &out,
        3,
        "the board sector could not be read; nothing was changed",
    );
    assert_eq!(rig.pending().as_deref(), Some(MID));
}

#[test]
fn a_corrupt_leftover_is_refused_with_exit_1() {
    // It does not parse as a portal password, so the next run could not reconcile it either.
    let rig = Rig::new();
    rig.seed(Some(OLD), Some("short"), Some(OLD));
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "is not a usable portal password");
    assert_eq!(rig.pending().as_deref(), Some("short"));
}

#[test]
fn a_usable_leftover_beside_a_corrupt_ap_password_is_refused_with_exit_1() {
    // The stored password blocks the reconciliation on every run until it is corrected.
    let rig = Rig::new();
    rig.seed(Some("short"), Some(MID), Some(MID));
    let out = rig.go(&[]);
    refused(&rig, &out, 1, "the ap_password of");
    assert_eq!(rig.pending().as_deref(), Some(MID), "it stays on file");
    assert_eq!(rig.ap().as_deref(), Some("short"));
    assert!(!has(&rig.order(), WRITE));
}

#[test]
fn a_failed_unset_of_the_leftover_exits_3_and_a_rerun_succeeds() {
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_UNSET", "1")]);
    refused(
        &rig,
        &out,
        3,
        "could not drop the earlier run's pending password",
    );
    // The promotion went through; the leftover is still on file.
    assert_eq!(rig.ap().as_deref(), Some(MID));
    assert_eq!(rig.pending().as_deref(), Some(MID));

    rig.clear_logs();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert_eq!(rig.pending(), None);
    let ap = rig.ap().expect("ap_password");
    assert_ne!(ap, MID);
}

#[test]
fn a_failed_device_id_store_after_a_clean_reconcile_exits_1() {
    // The leftover is gone, and this run's own password is not on file yet.
    let rig = Rig::new();
    rig.seed(Some(OLD), Some(MID), Some(MID));
    let out = rig.go_env(&[], &[("FAKE_SOPS_FAIL_SET", "device_id")]);
    refused(&rig, &out, 1, "could not record the device id");
    assert_eq!(rig.pending(), None);
    assert_eq!(rig.ap().as_deref(), Some(MID));
}

#[test]
fn exit_3_then_a_clean_rerun_reconciles_and_succeeds() {
    // The write failed: the pending password is not on the board and is dropped.
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_PSK_WRITE_FAIL", "1")]);
    assert_eq!(out.code, 3, "{}", out.all());
    let failed = rig.pending().expect("pending");
    rig.clear_logs();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(out.stderr.contains("its pending password is dropped"));
    let ap = rig.ap().expect("ap_password");
    assert!(ap != OLD && ap != failed);
    assert_eq!(rig.pending(), None);

    // The board took the write but the MAC check before the promotion failed: promoted next time.
    let rig = Rig::new();
    rig.seed(Some(OLD), None, Some(OLD));
    let out = rig.go_env(&[], &[("FAKE_SWAP_AFTER", "2")]);
    assert_eq!(out.code, 3, "{}", out.all());
    let written = rig.pending().expect("pending");
    assert_eq!(rig.board_psk().as_deref(), Some(written.as_str()));
    rig.clear_logs();
    let out = rig.go(&[]);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(out.stderr.contains("it is now the stored ap_password"));
    let ap = rig.ap().expect("ap_password");
    assert!(ap != OLD && ap != written);
    assert_eq!(rig.board_psk().as_deref(), Some(ap.as_str()));
}

#[test]
fn missing_tools_are_named() {
    let rig = Rig::new();
    let empty = rig.root.join("empty-bin");
    fs::create_dir_all(&empty).unwrap();
    let mut c = rig.std_cmd(&[]);
    c.env("PATH", format!("{}:/usr/bin:/bin", empty.display()));
    let out = rig.finish(c);
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(
        out.stderr
            .contains("failed to run espflash — is it installed?"),
        "{}",
        out.stderr
    );

    // espflash alone on PATH: sops is missing before anything is written.
    let only = rig.root.join("espflash-only");
    fs::create_dir_all(&only).unwrap();
    fs::copy(rig.bin.join("espflash"), only.join("espflash")).unwrap();
    let mut c = rig.std_cmd(&[]);
    c.env("PATH", format!("{}:/usr/bin:/bin", only.display()));
    let out = rig.finish(c);
    refused(&rig, &out, 1, "failed to run sops — is it installed?");
}

#[test]
fn help_shows_the_exit_codes_and_the_temp_file_limit() {
    let rig = Rig::new();
    let out = rig.finish(rig.cmd(&["--help"]));
    assert_eq!(out.code, 0, "{}", out.all());
    for needle in [
        "--chip",
        "--partition-table",
        "--store",
        "--prefix",
        "--id-mac",
        "--no-board-table",
        "--port",
        "--dry-run",
        "Exit codes:",
        "3  a usable pending_password is on file",
        "Temp files:",
        "older than an hour",
        "PORTAL_PSK is not read",
    ] {
        assert!(
            out.stdout.contains(needle),
            "`{needle}` missing:\n{}",
            out.stdout
        );
    }
}

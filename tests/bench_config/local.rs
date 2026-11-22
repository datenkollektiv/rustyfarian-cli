//! `bench/bench.local.toml`: per-machine board values merged over the committed bench.toml.

use rustyfarian_cli::bench_config::{BenchConfig, Board};

use super::common::*;

const TWO_BOARDS_TAIL: &str =
    "\n[boards.c3]\nchip = \"esp32c3\"\nname = \"C3 bench\"\nmac = \"11:11:11:11:11:11\"\n";

fn two_boards() -> String {
    format!("{BENCH}{TWO_BOARDS_TAIL}")
}

fn no_detect() -> String {
    format!("{BENCH}detect = false\n")
}

fn load_local(local: Option<&str>, bench: &str) -> Result<BenchConfig, String> {
    let repo = Repo::new(&[("bench.toml", bench), ("s3/b3f.toml", B3F)]);
    if let Some(text) = local {
        repo.put("bench.local.toml", text);
    }
    repo.load().map_err(|e| e.to_string())
}

fn board(local: Option<&str>, bench: &str, key: &str) -> Board {
    load_local(local, bench).expect("loads").boards[key].clone()
}

fn local_err(local: &str, bench: &str) -> String {
    load_local(Some(local), bench).expect_err("expected a ConfigError")
}

#[test]
fn an_absent_local_file_changes_nothing() {
    let b = board(None, BENCH, "s3");
    assert_eq!((b.mac.as_deref(), b.mac_source.as_deref()), (None, None));
    assert_eq!(b.name, "CrowPanel");
}

#[test]
fn each_allowed_local_key_overrides_the_board() {
    let b = board(
        Some("[boards.s3]\nmac = \"aa:bb:cc:dd:ee:ff\"\n"),
        BENCH,
        "s3",
    );
    assert_eq!(b.mac.as_deref(), Some("aa:bb:cc:dd:ee:ff"));
    let b = board(
        Some("[boards.s3]\nusb_id = \"0403:6001\"\n"),
        &no_detect(),
        "s3",
    );
    assert_eq!(b.usb_id.as_deref(), Some("0403:6001"));
    let bench = format!("{}usb_id = \"0403:6001\"\n", no_detect());
    let b = board(
        Some("[boards.s3]\nusb_serial = \"AQ01L7M0\"\n"),
        &bench,
        "s3",
    );
    assert_eq!(b.usb_serial.as_deref(), Some("AQ01L7M0"));
    let b = board(Some("[boards.s3]\nbaud = 9600\n"), BENCH, "s3");
    assert_eq!(b.baud, 9600);
}

#[test]
fn a_local_table_merges_key_by_key() {
    let bench = format!("{BENCH}mac = \"11:11:11:11:11:11\"\nbaud = 57600\n");
    let b = board(
        Some("[boards.s3]\nmac = \"22:22:22:22:22:22\"\n"),
        &bench,
        "s3",
    );
    assert_eq!(b.mac.as_deref(), Some("22:22:22:22:22:22"));
    assert_eq!(b.baud, 57_600); // not mentioned locally, kept
    assert_eq!((b.chip.as_str(), b.name.as_str()), ("esp32s3", "CrowPanel"));
}

#[test]
fn a_local_mac_beats_the_committed_one_and_is_attributed() {
    let b = board(
        Some("[boards.c3]\nmac = \"22:22:22:22:22:22\"\n"),
        &two_boards(),
        "c3",
    );
    assert_eq!(b.mac.as_deref(), Some("22:22:22:22:22:22"));
    assert_eq!(b.mac_source.as_deref(), Some("bench.local.toml"));
}

#[test]
fn other_boards_are_untouched() {
    let cfg = load_local(
        Some("[boards.s3]\nmac = \"22:22:22:22:22:22\"\n"),
        &two_boards(),
    )
    .expect("loads");
    assert_eq!(cfg.boards["c3"].mac.as_deref(), Some("11:11:11:11:11:11"));
    assert_eq!(cfg.boards["c3"].mac_source, None);
    assert_eq!(
        cfg.boards["s3"].mac_source.as_deref(),
        Some("bench.local.toml")
    );
}

#[test]
fn mac_source_stays_unset_unless_the_local_file_supplied_the_mac() {
    let b = board(Some("[boards.c3]\nbaud = 9600\n"), &two_boards(), "c3");
    assert_eq!(b.mac.as_deref(), Some("11:11:11:11:11:11"));
    assert_eq!(b.baud, 9600);
    assert_eq!(b.mac_source, None);
}

#[test]
fn an_empty_local_file_and_an_empty_board_table_load() {
    assert_eq!(board(Some(""), BENCH, "s3").mac_source, None);
    assert_eq!(board(Some("[boards.s3]\n"), BENCH, "s3").mac_source, None);
}

#[test]
fn a_local_override_replaces_the_board_in_place() {
    let cfg = load_local(
        Some("[boards.s3]\nbaud = 9600\n[boards.c3]\nbaud = 9600\n"),
        &format!("{BENCH}{TWO_BOARDS_TAIL}"),
    )
    .expect("loads");
    assert_eq!(cfg.boards.keys().collect::<Vec<_>>(), ["s3", "c3"]);
}

#[test]
fn local_boards_are_visited_in_file_order_so_the_first_error_wins() {
    // c3 comes first in the local file: its error is reported, not s3's.
    let e = local_err(
        "[boards.c3]\nmac = \"nope\"\n[boards.s3]\nmac = \"nope\"\n",
        &two_boards(),
    );
    has(&e, &["boards.c3.mac"]);
    let e = local_err(
        "[boards.s3]\nmac = \"nope\"\n[boards.c3]\nmac = \"nope\"\n",
        &two_boards(),
    );
    has(&e, &["boards.s3.mac"]);
}

#[test]
fn a_forbidden_local_key_is_a_config_error_naming_the_file_and_key() {
    for key in [
        "chip", "name", "detect", "reset", "checks", "flash", "image",
    ] {
        let e = local_err(&format!("[boards.s3]\n{key} = \"x\"\n"), BENCH);
        has(&e, &["bench.local.toml", key]);
    }
}

#[test]
fn an_unknown_local_key_is_a_config_error() {
    let e = local_err("[boards.s3]\nmacc = \"aa:bb:cc:dd:ee:ff\"\n", BENCH);
    has(&e, &["bench.local.toml", "macc"]);
}

#[test]
fn the_error_for_a_bad_local_key_lists_the_allowed_keys() {
    let e = local_err("[boards.s3]\nchip = \"x\"\n", BENCH);
    has(
        &e,
        &["key ['chip'] not allowed here; allowed keys: ['baud', 'mac', 'usb_id', 'usb_serial']"],
    );
    assert!(e.contains("boards.s3"), "{e}");
}

#[test]
fn a_local_board_that_bench_toml_does_not_define_is_a_config_error() {
    let e = local_err("[boards.nope]\nmac = \"aa:bb:cc:dd:ee:ff\"\n", BENCH);
    has(
        &e,
        &[
            "bench.local.toml",
            "boards.nope: board is not defined in bench.toml",
        ],
    );
}

#[test]
fn only_a_boards_table_is_allowed_at_the_top_of_the_local_file() {
    for local in [
        "[commands]\nbuild = [\"x\"]\n",
        "x = 1\n[boards.s3]\nbaud = 9600\n",
        "boards = 5\n",
    ] {
        has(&local_err(local, BENCH), &["bench.local.toml"]);
    }
    let e = local_err("zz = 1\naa = 2\n", BENCH);
    has(
        &e,
        &["only a [boards] table is allowed, found ['aa', 'zz']"],
    );
    has(
        &local_err("boards = 5\n", BENCH),
        &["'boards' must be a table"],
    );
}

#[test]
fn a_board_value_that_is_not_a_table_is_a_config_error() {
    let e = local_err("[boards]\ns3 = 'x'\n", BENCH);
    has(&e, &["bench.local.toml", "s3", "must be a table"]);
}

#[test]
fn local_file_problems_name_the_file() {
    has(&local_err("[boards.s3\n", BENCH), &["bench.local.toml"]);
    let repo = Repo::new(&[("bench.toml", BENCH), ("s3/b3f.toml", B3F)]);
    repo.put_bytes("bench.local.toml", b"\xff\xfe\x00bad");
    has(&repo.load().unwrap_err().to_string(), &["bench.local.toml"]);
}

#[test]
fn a_wrongly_typed_local_value_names_file_and_field() {
    for (line, field) in [
        ("mac = 5", "mac"),
        ("baud = \"fast\"", "baud"),
        ("baud = 0", "baud"),
        ("baud = true", "baud"),
        ("usb_id = 5", "usb_id"),
    ] {
        let e = local_err(&format!("[boards.s3]\n{line}\n"), &no_detect());
        has(&e, &["bench.local.toml", field]);
    }
}

#[test]
fn local_usb_rules_apply_to_the_merged_board() {
    has(
        &local_err("[boards.s3]\nusb_serial = \"AQ01L7M0\"\n", &no_detect()),
        &["bench.local.toml", "usb_serial"],
    );
    has(
        &local_err("[boards.s3]\nusb_id = \"0403:6001\"\n", BENCH),
        &["bench.local.toml", "usb_id"],
    );
    let bench = format!("{}usb_id = \"0403:6001\"\n", no_detect());
    let b = board(
        Some("[boards.s3]\nusb_serial = \"AQ01L7M0\"\n"),
        &bench,
        "s3",
    );
    assert_eq!(
        (b.usb_id.as_deref(), b.usb_serial.as_deref()),
        (Some("0403:6001"), Some("AQ01L7M0"))
    );
    let b = board(
        Some("[boards.s3]\nmac = \"aa:bb:cc:dd:ee:ff\"\n"),
        &no_detect(),
        "s3",
    );
    assert_eq!(b.mac.as_deref(), Some("aa:bb:cc:dd:ee:ff"));
}

#[test]
fn a_malformed_local_mac_names_the_local_file_and_the_form() {
    let e = local_err("[boards.s3]\nmac = \"dc:54:75:...\"\n", BENCH);
    has(
        &e,
        &["bench.local.toml", "boards.s3.mac", "aa:bb:cc:dd:ee:ff"],
    );
    // the committed one names the board only
    let e = load_local(None, &format!("{BENCH}mac = \"dc:54:75\"\n")).expect_err("error");
    has(&e, &["boards.s3.mac", "aa:bb:cc:dd:ee:ff"]);
    assert!(!e.contains("bench.local.toml"));
}

#[test]
fn an_uppercase_mac_is_accepted_in_the_local_file() {
    let b = board(
        Some("[boards.s3]\nmac = \"AA:BB:CC:DD:EE:FF\"\n"),
        BENCH,
        "s3",
    );
    assert_eq!(b.mac.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
}

#[test]
fn the_committed_mac_survives_a_local_override() {
    let b = board(
        Some("[boards.c3]\nmac = \"22:22:22:22:22:22\"\n"),
        &two_boards(),
        "c3",
    );
    assert_eq!(b.mac.as_deref(), Some("22:22:22:22:22:22"));
    assert_eq!(b.committed_mac.as_deref(), Some("11:11:11:11:11:11"));
    let b = board(None, &two_boards(), "c3");
    assert_eq!(b.committed_mac, b.mac);
}

#[test]
fn a_local_only_mac_leaves_the_committed_mac_unset() {
    let b = board(
        Some("[boards.s3]\nmac = \"22:22:22:22:22:22\"\n"),
        BENCH,
        "s3",
    );
    assert_eq!(b.mac.as_deref(), Some("22:22:22:22:22:22"));
    assert_eq!(b.committed_mac, None);
}

#[test]
fn the_committed_baud_survives_a_local_override() {
    let bench = format!("{BENCH}baud = 57600\n");
    let b = board(Some("[boards.s3]\nbaud = 9600\n"), &bench, "s3");
    assert_eq!((b.baud, b.committed_baud), (9600, 57_600));
    // only the local file sets one: the committed baud is the default
    let b = board(Some("[boards.s3]\nbaud = 9600\n"), BENCH, "s3");
    assert_eq!((b.baud, b.committed_baud), (9600, 115_200));
}

#[test]
fn a_committed_error_is_reported_before_a_local_one_and_names_bench_toml() {
    let bench = BENCH.replace("chip = \"esp32s3\"", "chip = 5");
    let e = local_err("[boards.s3]\nmac = \"aa:bb:cc:dd:ee:ff\"\n", &bench);
    assert!(!e.contains("bench.local.toml") && e.contains("s3"), "{e}");
    // an invalid committed board is not rescued by the local file
    let bench = format!("{BENCH}usb_id = \"0403:6001\"\n");
    for local in [
        "[boards.s3]\nbaud = 9600\n",
        "[boards.s3]\nchip = 'esp32c3'\n",
    ] {
        let e = local_err(local, &bench);
        assert!(
            e.contains("usb_id") && !e.contains("bench.local.toml"),
            "{e}"
        );
    }
}

#[test]
fn the_local_file_is_not_a_scenario() {
    let cfg = load_local(Some("[boards.s3]\nbaud = 9600\n"), BENCH).expect("loads");
    let names: Vec<_> = cfg.scenarios.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["b3f"]);
}

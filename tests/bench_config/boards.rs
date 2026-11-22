//! `[boards.<key>]` in bench.toml: fields, defaults, ordering and validation order.

use rustyfarian_cli::bench_config::ResetMode;

use super::common::*;

fn board_cfg(extra: &str) -> Result<rustyfarian_cli::bench_config::BenchConfig, String> {
    let repo = Repo::new(&[
        ("bench.toml", &format!("{BENCH}{extra}")),
        ("s3/b3f.toml", B3F),
    ]);
    repo.load().map_err(|e| e.to_string())
}

fn board_err(extra: &str) -> String {
    board_cfg(extra).expect_err("expected a ConfigError")
}

#[test]
fn board_fields_are_validated() {
    let head = BENCH.split("[boards.s3]").next().expect("head");
    let cases = [
        ("[boards.s3]\nname = \"x\"\n", "boards.s3: missing 'chip'"),
        (
            "[boards.s3]\nchip = 5\n",
            "boards.s3: 'chip' must be a non-empty string",
        ),
        (
            "[boards.s3]\nchip = \"\"\n",
            "boards.s3: 'chip' must be a non-empty string",
        ),
        (
            "[boards.s3]\nchip = \"esp32s3\"\nname = 5\n",
            "boards.s3: 'name' must be a non-empty string",
        ),
        (
            "[boards.s3]\nchip = \"esp32s3\"\nmac = 5\n",
            "boards.s3: 'mac' must be a non-empty string",
        ),
        (
            "[boards.s3]\nchip = \"esp32s3\"\nchecks = [1]\n",
            "boards.s3.checks: expected a string or a list of strings",
        ),
        ("[boards]\ns3 = 'x'\n", "boards.s3: must be a table"),
    ];
    for (boards, expected) in cases {
        let e = fails_with(&format!("{head}{boards}"), &scenario(&[r#"expect = "a""#]));
        assert!(e.contains(expected), "{e:?} lacks {expected:?}");
    }
}

#[test]
fn board_messages_name_the_board_and_the_problem() {
    let head = BENCH.split("[boards.s3]").next().expect("head");
    let e = fails_with(
        &format!("{head}[boards.s3]\nname = \"x\"\n"),
        &scenario(&["expect = \"a\""]),
    );
    assert_eq!(e, "boards.s3: missing 'chip'");
    let e = fails_with(
        &format!("{head}[boards]\ns3 = 'x'\n"),
        &scenario(&["expect = \"a\""]),
    );
    assert_eq!(e, "boards.s3: must be a table");
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"  \"\n"),
        &scenario(&["expect = \"a\""]),
    );
    assert_eq!(e, "boards.s3: 'chip' must be a non-empty string");
}

#[test]
fn the_name_defaults_to_the_key() {
    let bench = "[commands]\nbuild = \"b\"\nflash = \"f\"\n[boards.c3]\nchip = \"esp32c3\"\n";
    let repo = Repo::new(&[("bench.toml", bench)]);
    assert_eq!(repo.load().expect("loads").boards["c3"].name, "c3");
}

#[test]
fn boards_keep_the_document_order_of_bench_toml() {
    let bench = "[commands]\nbuild = \"b\"\nflash = \"f\"\n\
        [boards.zeta]\nchip = \"x\"\n[boards.alpha]\nchip = \"x\"\n[boards.mid]\nchip = \"x\"\n";
    let repo = Repo::new(&[("bench.toml", bench)]);
    let cfg = repo.load().expect("loads");
    assert_eq!(
        cfg.boards.keys().collect::<Vec<_>>(),
        ["zeta", "alpha", "mid"]
    );
}

#[test]
fn board_checks_run_first_in_the_listed_order_then_the_rest_by_name() {
    let bench = format!("{BENCH}checks = [\"pulse\", \"rainbow\"]\n");
    let files: Vec<(String, &str)> = ["colors", "rainbow", "pulse"]
        .iter()
        .map(|n| (format!("s3/{n}.toml"), B3F))
        .collect();
    let mut all: Vec<(&str, &str)> = vec![("bench.toml", &bench)];
    all.extend(files.iter().map(|(n, t)| (n.as_str(), *t)));
    let cfg = Repo::new(&all).load().expect("loads");
    let names: Vec<_> = cfg.scenarios.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["pulse", "rainbow", "colors"]);
}

#[test]
fn board_checks_must_name_existing_scenarios() {
    let e = board_err("checks = [\"pulse\"]\n");
    has(
        &e,
        &["pulse", "boards.s3.checks names no scenario: ['pulse']"],
    );
}

#[test]
fn duplicate_names_in_board_checks_are_rejected_and_listed_sorted() {
    let e = board_err("checks = [\"c\", \"c\"]\n");
    has(&e, &["boards.s3.checks: duplicate names ['c']"]);
    let e = board_err("checks = [\"a\", \"b\", \"a\", \"b\"]\n");
    has(&e, &["duplicate names ['a', 'b']"]);
}

#[test]
fn distinct_names_in_board_checks_load() {
    let repo = Repo::new(&[
        ("bench.toml", &format!("{BENCH}checks = [\"c\"]\n")),
        ("s3/c.toml", &scenario(&[r#"expect = "a""#])),
    ]);
    let names: Vec<_> = repo
        .load()
        .expect("loads")
        .scenarios
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert_eq!(names, ["c"]);
}

#[test]
fn board_command_placeholders_are_validated_at_load() {
    for (line, field) in [
        (r#"build = ["just", "{porrt}"]"#, "build"),
        (r#"build = ["just", "{port}"]"#, "build"),
        ("build = []", "build"),
        (r#"flash = ["f", "{chip}"]"#, "flash"),
        ("flash = []", "flash"),
        (r#"image = ["just", "{port}"]"#, "image"),
        (r#"image = ["just", "{board}"]"#, "image"),
        ("image = []", "image"),
    ] {
        let e = board_err(&format!("{line}\n"));
        has(&e, &[&format!("s3.{field}")]);
    }
}

#[test]
fn serial_settings_default_to_rts_at_115200() {
    let board = board_cfg("").expect("loads").boards["s3"].clone();
    assert_eq!((board.baud, board.reset), (115_200, ResetMode::Rts));
}

#[test]
fn serial_settings_are_read() {
    for (name, mode) in [
        ("rts", ResetMode::Rts),
        ("dtr", ResetMode::Dtr),
        ("none", ResetMode::None),
    ] {
        let board = board_cfg(&format!("baud = 57600\nreset = \"{name}\"\n"))
            .expect("loads")
            .boards["s3"]
            .clone();
        assert_eq!((board.baud, board.reset), (57_600, mode));
    }
}

#[test]
fn bad_serial_settings_are_rejected() {
    for (line, field) in [
        ("baud = 0", "baud"),
        ("baud = -9600", "baud"),
        ("baud = true", "baud"),
        ("baud = \"9600\"", "baud"),
        ("baud = 9600.0", "baud"),
        ("reset = \"usb\"", "reset"),
        ("reset = true", "reset"),
    ] {
        let e = board_err(&format!("{line}\n"));
        has(&e, &[&format!("s3.{field}")]);
    }
    assert_eq!(
        board_err("reset = \"usb\"\n"),
        "boards.s3.reset: must be one of rts, dtr, none"
    );
    assert_eq!(
        board_err("baud = 0\n"),
        "boards.s3.baud: must be a positive integer"
    );
}

#[test]
fn usb_identity_is_parsed_and_lowercased() {
    let board = board_cfg("detect = false\nusb_id = \"0403:6001\"\nusb_serial = \"AQ01L7M0\"\n")
        .expect("loads")
        .boards["s3"]
        .clone();
    assert_eq!(board.usb_id.as_deref(), Some("0403:6001"));
    assert_eq!(board.usb_serial.as_deref(), Some("AQ01L7M0"));
    let board = board_cfg("detect = false\nusb_id = \"04AB:60Cf\"\n")
        .expect("loads")
        .boards["s3"]
        .clone();
    assert_eq!(board.usb_id.as_deref(), Some("04ab:60cf"));
}

#[test]
fn usb_identity_is_checked() {
    for extra in [
        "detect = false\nusb_id = \"403:6001\"\n",
        "detect = false\nusb_serial = \"AQ01L7M0\"\n",
        "usb_id = \"0403:6001\"\n",
    ] {
        has(&board_err(extra), &["usb_"]);
    }
    assert_eq!(
        board_err("detect = false\nusb_id = \"403:6001\"\n"),
        "boards.s3.usb_id: expected 'vid:pid' in hex, e.g. '0403:6001'"
    );
    assert_eq!(
        board_err("detect = false\nusb_serial = \"x\"\n"),
        "boards.s3.usb_serial: needs usb_id"
    );
    assert_eq!(
        board_err("usb_id = \"0403:6001\"\n"),
        "boards.s3.usb_id: only for boards with detect = false"
    );
}

#[test]
fn a_malformed_mac_is_a_config_error_naming_the_board() {
    for mac in [
        "not-a-mac",
        "dc:54:75",
        "aa:bb:cc:dd:ee:ff:00",
        "aabbccddeeff",
        "dc:54:75:...",
    ] {
        let e = board_err(&format!("mac = \"{mac}\"\n"));
        assert_eq!(e, "boards.s3.mac: expected the form aa:bb:cc:dd:ee:ff");
    }
    // a trailing newline is not part of the form
    has(
        &board_err("mac = \"aa:bb:cc:dd:ee:ff\\n\"\n"),
        &["boards.s3.mac"],
    );
}

#[test]
fn an_uppercase_mac_is_accepted() {
    let cfg = board_cfg("mac = \"AA:BB:CC:DD:EE:FF\"\n").expect("loads");
    assert_eq!(cfg.boards["s3"].mac.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
}

#[test]
fn committed_values_equal_the_values_without_a_local_file() {
    let board = board_cfg("mac = \"11:11:11:11:11:11\"\nbaud = 57600\n")
        .expect("loads")
        .boards["s3"]
        .clone();
    assert_eq!(board.committed_mac, board.mac);
    assert_eq!(board.committed_baud, 57_600);
    let board = board_cfg("").expect("loads").boards["s3"].clone();
    assert_eq!((board.committed_mac, board.committed_baud), (None, 115_200));
    assert_eq!((board.mac, board.mac_source), (None, None));
}

#[test]
fn the_first_board_error_follows_pythons_check_order() {
    // chip is checked before name, checks, usb and mac; detect/usb before mac before baud
    let head = BENCH.split("[boards.s3]").next().expect("head");
    let t = scenario(&[r#"expect = "a""#]);
    let e = fails_with(&format!("{head}[boards.s3]\nname = 5\nmac = 5\n"), &t);
    assert_eq!(e, "boards.s3: missing 'chip'");
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"x\"\nname = 5\nchecks = [1]\n"),
        &t,
    );
    has(&e, &["'name' must be a non-empty string"]);
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"x\"\nmac = 5\nbaud = 0\n"),
        &t,
    );
    has(&e, &["'mac' must be a non-empty string"]);
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"x\"\nmac = \"bad\"\nbaud = 0\n"),
        &t,
    );
    has(&e, &["s3.mac"]);
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"x\"\nbaud = 0\nbuild = []\n"),
        &t,
    );
    has(&e, &["s3.baud"]);
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"x\"\nbuild = []\nreset = \"usb\"\n"),
        &t,
    );
    has(&e, &["s3.build"]);
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"x\"\nreset = \"usb\"\nflash = []\nimage = []\n"),
        &t,
    );
    has(&e, &["s3.flash"]);
    let e = fails_with(
        &format!("{head}[boards.s3]\nchip = \"x\"\ndetect = 1\nchecks = [1]\n"),
        &t,
    );
    has(&e, &["s3.checks"]);
}

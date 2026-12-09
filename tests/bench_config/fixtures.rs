//! Exact values from verbatim copies of two consumers' `bench/` trees (see each `SOURCE` note;
//! refresh with `just sync-bench-fixtures`). The power tree's local file is synthetic.

use std::path::PathBuf;

use rustyfarian_cli::bench_config::{BenchConfig, ResetMode, load};

fn fixture(name: &str) -> BenchConfig {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    load(&repo).unwrap_or_else(|e| panic!("fixture {name} must load: {e}"))
}

fn order(cfg: &BenchConfig, board: &str) -> Vec<String> {
    cfg.scenarios
        .iter()
        .filter(|s| s.board.key == board)
        .map(|s| s.name.clone())
        .collect()
}

fn board_order(cfg: &BenchConfig) -> Vec<&str> {
    cfg.boards.keys().map(String::as_str).collect()
}

#[test]
fn ws2812_commands_and_board_order() {
    let cfg = fixture("ws2812");
    assert_eq!(cfg.build, ["just", "build-example", "{example}"]);
    assert_eq!(
        cfg.flash,
        ["env", "ESPFLASH_PORT={port}", "just", "flash", "{example}"]
    );
    assert!(cfg.image.is_empty());
    // document order of bench.toml, not sorted
    assert_eq!(board_order(&cfg), ["s3", "c3-mini1", "c6", "esp32", "avr"]);
}

#[test]
fn ws2812_avr_is_an_undetected_dtr_board_with_its_own_commands() {
    let cfg = fixture("ws2812");
    let avr = &cfg.boards["avr"];
    assert_eq!(avr.chip, "atmega328p");
    assert!(!avr.detect);
    assert_eq!(avr.usb_id.as_deref(), Some("0403:6001"));
    assert_eq!(avr.usb_serial, None);
    assert_eq!(avr.reset, ResetMode::Dtr);
    assert_eq!(avr.baud, 115_200);
    assert_eq!(avr.build, ["just", "build-avr-bin", "{example}"]);
    assert_eq!(avr.flash, ["just", "flash-avr-bin", "{example}", "{port}"]);
    assert_eq!(cfg.flash_for(avr), avr.flash.as_slice());
    assert_eq!(avr.checks, ["pulse", "rainbow"]);
    let s3 = &cfg.boards["s3"];
    assert!(s3.detect && s3.usb_id.is_none() && s3.reset == ResetMode::Rts);
    assert_eq!(cfg.build_for(s3), cfg.build.as_slice());
}

#[test]
fn ws2812_scenarios_follow_sorted_boards_with_checks_first() {
    let cfg = fixture("ws2812");
    let boards: Vec<_> = cfg.scenarios.iter().map(|s| s.board.key.as_str()).collect();
    let mut sorted = boards.clone();
    sorted.sort();
    assert_eq!(boards, sorted);
    assert_eq!(order(&cfg, "avr"), ["pulse", "rainbow"]);
    assert_eq!(
        order(&cfg, "c3-mini1"),
        ["pulse", "rainbow", "colors", "comet", "frame-sweep"]
    );
    assert_eq!(order(&cfg, "s3"), ["pulse", "rainbow"]);
    assert_eq!(cfg.scenarios.len(), 2 + 5 + 2 + 2 + 2);
}

#[test]
fn ws2812_avr_pulse_scenario() {
    let cfg = fixture("ws2812");
    let s = cfg
        .scenarios
        .iter()
        .find(|s| s.board.key == "avr" && s.name == "pulse")
        .expect("avr/pulse");
    assert_eq!(s.examples, ["bitbang_demo"]);
    assert_eq!(s.steps.len(), 3);
    assert!(s.path.ends_with("bench/avr/pulse.toml"));
    assert_eq!(s.hook_timeout, 60.0);
}

#[test]
fn power_boards_and_local_overrides() {
    let cfg = fixture("power");
    assert_eq!(cfg.build, ["just", "bench-build", "{example}"]);
    assert_eq!(cfg.flash, ["just", "bench-flash", "{example}", "{port}"]);
    assert_eq!(
        board_order(&cfg),
        ["c3-mini1", "s3-heltec", "esp32-feather", "s3"]
    );
    // the synthetic local file pins both ESP32-S3 boards by MAC
    let heltec = &cfg.boards["s3-heltec"];
    assert_eq!(heltec.mac.as_deref(), Some("aa:bb:cc:00:00:01"));
    assert_eq!(heltec.mac_source.as_deref(), Some("bench.local.toml"));
    assert_eq!(heltec.committed_mac, None);
    let s3 = &cfg.boards["s3"];
    assert_eq!(s3.mac.as_deref(), Some("aa:bb:cc:00:00:02"));
    assert_eq!(s3.mac_source.as_deref(), Some("bench.local.toml"));
    // the other boards are untouched
    for name in ["c3-mini1", "esp32-feather"] {
        let b = &cfg.boards[name];
        assert_eq!(
            (b.mac.as_deref(), b.mac_source.as_deref()),
            (None, None),
            "{name}"
        );
    }
    assert_eq!(heltec.chip, "esp32s3");
    assert_eq!(heltec.checks, ["retention"]);
    assert_eq!(s3.checks, ["sleep"]);
}

#[test]
fn power_scenario_order_puts_checks_first_then_names() {
    let cfg = fixture("power");
    assert_eq!(order(&cfg, "c3-mini1"), ["retention", "pir-wake"]);
    assert_eq!(
        order(&cfg, "s3"),
        ["sleep", "r2", "r3", "r4", "r4-guard", "touch-wake"]
    );
    assert_eq!(
        order(&cfg, "s3-heltec"),
        [
            "retention",
            "battery",
            "battery-calib",
            "rail-gate",
            "rail-gate-ve"
        ]
    );
    assert_eq!(
        order(&cfg, "esp32-feather"),
        [
            "anylow",
            "anylow-multi",
            "battery",
            "ext1-wake",
            "retention",
            "sleep"
        ]
    );
}

#[test]
fn power_s3_sleep_scenario_and_captures() {
    let cfg = fixture("power");
    let s = cfg
        .scenarios
        .iter()
        .find(|s| s.board.key == "s3" && s.name == "sleep")
        .expect("s3/sleep");
    assert_eq!(
        s.examples,
        ["hal_s3_deep_sleep_gpio", "idf_s3_deep_sleep_gpio"]
    );
    assert_eq!(s.steps.len(), 3);
    // a later step refers to an earlier step's `cycle` capture and still loads
    assert!(
        s.steps
            .iter()
            .any(|st| st.expect.iter().any(|p| p.contains("(?P=cycle)")))
    );
}

#[test]
fn the_synthetic_local_file_holds_no_real_macs() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/power/bench/bench.local.toml");
    let text = std::fs::read_to_string(path).expect("fixture local file");
    assert!(text.contains("aa:bb:cc:00:00:"));
}

#[test]
fn network_hub_scenarios_load_with_their_hub_fields() {
    use rustyfarian_cli::bench_config::{DataSwitch, Power};
    let cfg = fixture("network-hub");
    let get = |name: &str| {
        cfg.scenarios
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("scenario {name}"))
    };
    let current = get("hub-current");
    let held = &current.steps[1];
    assert_eq!(held.duration, Some(10.0));
    assert_eq!(held.current.expect("current").min_ma, Some(70.0));
    let off = &current.steps[2];
    assert_eq!(off.power, Some(Power::Off));
    assert_eq!(off.current.expect("current").max_ma, Some(30.0));
    let gate = get("hub-gate");
    assert_eq!(gate.steps[1].power, Some(Power::Cycle));
    assert_eq!(gate.steps[1].power_off_s, 2.0);
    assert_eq!(gate.steps[2].data, Some(DataSwitch::Off));
    assert_eq!(gate.steps[3].data, Some(DataSwitch::On));
}

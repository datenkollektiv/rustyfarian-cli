//! Every sibling consumer repo present on this machine loads unchanged. A missing sibling is
//! skipped with a note on stderr, so `just verify` stays usable on a bare clone.

use std::path::PathBuf;

use rustyfarian_cli::bench_config::load;

fn check(repo: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join(format!("rustyfarian-{repo}"));
    if !path.join("bench/bench.toml").is_file() {
        eprintln!(
            "skip live check: {} has no bench/bench.toml",
            path.display()
        );
        return;
    }
    match load(&path) {
        Ok(cfg) => eprintln!(
            "live check: rustyfarian-{repo} loads ({} scenarios)",
            cfg.scenarios.len()
        ),
        Err(e) => panic!("rustyfarian-{repo} bench/ does not load: {e}"),
    }
}

#[test]
fn knob() {
    check("knob");
}

#[test]
fn network() {
    check("network");
}

#[test]
fn peripherals() {
    check("peripherals");
}

#[test]
fn power() {
    check("power");
}

#[test]
fn ws2812() {
    check("ws2812");
}

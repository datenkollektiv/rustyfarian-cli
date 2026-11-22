//! The pure half of `submit`: which scenario a request names, whether the bench host may run it,
//! the base URL rules and the JSON body of `POST /jobs`. No network and no process here.
//!
//! Ported from `rustyfarian_bench` `client.py` (`_select`, `_base_url`, the body in `_submit`)
//! and `remote.py` (`remote_violations`, `loopback`). `remote_violations` is the server's own
//! refusal boundary run early, so a build is never wasted on a scenario the host would refuse.

use std::net::IpAddr;

use base64::Engine as _;
use serde_json::{Value, json};

use crate::bench_config::{BenchConfig, ConfigError, Scenario, py_repr};

/// The scenario for `example` on `board` (and `check`, when given); exactly one must match.
pub fn select<'a>(
    cfg: &'a BenchConfig,
    board: &str,
    example: &str,
    check: Option<&str>,
) -> Result<&'a Scenario, ConfigError> {
    let found: Vec<&Scenario> = cfg
        .scenarios
        .iter()
        .filter(|s| {
            s.board.key == board
                && s.examples.iter().any(|e| e == example)
                && check.is_none_or(|c| c == s.name)
        })
        .collect();
    let mut wanted = format!("example {} on board {}", py_repr(example), py_repr(board));
    // Python tests `if check`, so an empty --check matches nothing but is not named.
    if let Some(c) = check.filter(|c| !c.is_empty()) {
        wanted.push_str(&format!(", check {}", py_repr(c)));
    }
    match found.as_slice() {
        [] => Err(ConfigError::new(format!("no bench scenario for {wanted}"))),
        [one] => Ok(one),
        many => {
            let names: Vec<&str> = many.iter().map(|s| s.name.as_str()).collect();
            Err(ConfigError::new(format!(
                "several checks list {wanted}: {}; pick one with --check",
                names.join(", ")
            )))
        }
    }
}

/// Why `scenario` cannot run on the bench host; empty when it can.
///
/// The host never runs host commands: `setup`, `teardown` and a `probe` or `run` of a step. A
/// step that only an attended run would reach is not run remotely, so it may carry them.
pub fn remote_violations(scenario: &Scenario) -> Vec<String> {
    let mut reasons = Vec::new();
    if !scenario.setup.is_empty() {
        reasons.push("it has setup commands".to_string());
    }
    if !scenario.teardown.is_empty() {
        reasons.push("it has teardown commands".to_string());
    }
    let mut unattended = false;
    for (n, step) in scenario.steps.iter().enumerate() {
        if step.needs_person() {
            continue;
        }
        unattended = true;
        if !step.probe.is_empty() || !step.run.is_empty() {
            let which = if step.probe.is_empty() {
                "run"
            } else {
                "probe"
            };
            reasons.push(format!("step {} runs a host command ({which})", n + 1));
        }
    }
    if !scenario.board.detect {
        reasons.push(format!("board {} has detect = false", scenario.board.key));
    }
    if !unattended {
        reasons.push("it has no unattended step".to_string());
    }
    reasons
}

/// The line `submit` prints when the host would refuse `scenario`.
pub fn violation_line(scenario: &Scenario, reasons: &[String]) -> String {
    format!(
        "{}/{} cannot run remotely: {}",
        scenario.board.key,
        scenario.name,
        reasons.join("; ")
    )
}

/// Whether `host` (a name or an address, no port) can only be this machine.
pub fn loopback(host: &str) -> bool {
    if host == "localhost" {
        return true;
    }
    host.parse::<IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// The host of an `http(s)://` URL, lowercase, without user info, port and brackets.
fn hostname(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host_port.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host_port.split(':').next().unwrap_or(""),
    };
    host.to_ascii_lowercase()
}

/// `--bench` without trailing slashes. Refuses a non-URL, and a token over plain http to any
/// host but this machine. `token_env` only names the variable in the message.
pub fn base_url(raw: &str, token_set: bool, token_env: &str) -> Result<String, ConfigError> {
    let base = raw.trim_end_matches('/');
    // Anything outside printable ASCII or a backslash is parsed differently by different
    // clients; refuse it rather than risk a token reaching another host than the one checked.
    let odd = base.bytes().any(|b| !b.is_ascii_graphic()) || base.contains('\\');
    if !(base.starts_with("http://") || base.starts_with("https://")) || odd {
        return Err(ConfigError::new(format!(
            "--bench {}: expected an http:// or https:// URL",
            py_repr(raw)
        )));
    }
    if token_set && base.starts_with("http://") && !loopback(&hostname(base)) {
        return Err(ConfigError::new(format!(
            "--bench {base}: a token travels only over https:// (or to loopback through a \
             tunnel); unset ${token_env} for an open bench"
        )));
    }
    Ok(base.to_string())
}

/// The scenario file as text, with Python's universal newlines (`\r\n` and `\r` become `\n`).
fn scenario_text(scenario: &Scenario) -> Result<String, ConfigError> {
    let wrap =
        |e: &dyn std::fmt::Display| ConfigError::new(format!("{}: {e}", scenario.path.display()));
    let bytes = std::fs::read(&scenario.path).map_err(|e| wrap(&e))?;
    let text = String::from_utf8(bytes).map_err(|e| wrap(&e))?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// The body of `POST /jobs`. The board's `mac` and `baud` are the committed ones: a value from
/// `bench.local.toml` belongs to this machine and is never uploaded.
///
/// Returned as JSON text, written field by field: a `Value` map is sorted by key (the crate does
/// not turn on serde_json's `preserve_order`, which would reorder other commands' output).
pub fn job_body(scenario: &Scenario, example: &str, image: &[u8]) -> Result<String, ConfigError> {
    let board = &scenario.board;
    // A JSON string, number or object printed by `Display`: no failure path.
    let field = |name: &str, value: Value| format!("{}:{value}", json!(name));
    let mut meta = vec![
        field("key", json!(board.key)),
        field("chip", json!(board.chip)),
        field("name", json!(board.name)),
        field("baud", json!(board.committed_baud)),
        field("reset", json!(board.reset.as_str())),
    ];
    if let Some(mac) = board.committed_mac.as_deref().filter(|m| !m.is_empty()) {
        meta.push(field("mac", json!(mac)));
    }
    let image = base64::engine::general_purpose::STANDARD.encode(image);
    let fields = [
        format!("\"board\":{{{}}}", meta.join(",")),
        field("check", json!(scenario.name)),
        field("example", json!(example)),
        field("scenario", json!(scenario_text(scenario)?)),
        field("image", json!(image)),
    ];
    Ok(format!("{{{}}}", fields.join(",")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench_config::load;
    use tempfile::TempDir;

    const BENCH: &str = r#"
[commands]
build = ["just", "build-example", "{example}"]
flash = ["just", "flash", "{example}", "{port}"]

[boards.s3]
chip = "esp32s3"
name = "CrowPanel"
mac = "aa:bb:cc:dd:ee:ff"
baud = 9600
reset = "dtr"
"#;

    const PLAIN: &str = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = \"ok\"\n";

    fn repo(files: &[(&str, &str)]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join("bench").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn cfg_of(files: &[(&str, &str)]) -> (TempDir, BenchConfig) {
        let dir = repo(files);
        let cfg = load(dir.path()).unwrap();
        (dir, cfg)
    }

    /// The reasons of a one-scenario repo whose scenario file is `text`.
    fn reasons(text: &str) -> Vec<String> {
        let (_dir, cfg) = cfg_of(&[("bench.toml", BENCH), ("s3/c.toml", text)]);
        remote_violations(&cfg.scenarios[0])
    }

    #[test]
    fn select_finds_one_scenario() {
        let (_d, cfg) = cfg_of(&[("bench.toml", BENCH), ("s3/c.toml", PLAIN)]);
        assert_eq!(select(&cfg, "s3", "x", None).unwrap().name, "c");
        assert_eq!(select(&cfg, "s3", "x", Some("c")).unwrap().name, "c");
    }

    #[test]
    fn select_names_what_was_asked_when_nothing_matches() {
        let (_d, cfg) = cfg_of(&[("bench.toml", BENCH), ("s3/c.toml", PLAIN)]);
        let msg = |b, e, c| select(&cfg, b, e, c).unwrap_err().to_string();
        assert_eq!(
            msg("s3", "nope", None),
            "no bench scenario for example 'nope' on board 's3'"
        );
        assert_eq!(
            msg("c3", "x", None),
            "no bench scenario for example 'x' on board 'c3'"
        );
        assert_eq!(
            msg("s3", "x", Some("zzz")),
            "no bench scenario for example 'x' on board 's3', check 'zzz'"
        );
    }

    #[test]
    fn select_refuses_to_guess_between_checks() {
        let (_d, cfg) = cfg_of(&[
            ("bench.toml", BENCH),
            ("s3/a.toml", PLAIN),
            ("s3/b.toml", PLAIN),
        ]);
        assert_eq!(
            select(&cfg, "s3", "x", None).unwrap_err().to_string(),
            "several checks list example 'x' on board 's3': a, b; pick one with --check"
        );
        assert_eq!(select(&cfg, "s3", "x", Some("b")).unwrap().name, "b");
    }

    #[test]
    fn a_plain_scenario_may_run_remotely() {
        assert!(reasons(PLAIN).is_empty());
    }

    #[test]
    fn setup_and_teardown_are_refused() {
        let text = format!("setup = [[\"up\"]]\nteardown = [[\"down\"]]\n{PLAIN}");
        assert_eq!(
            reasons(&text),
            ["it has setup commands", "it has teardown commands"]
        );
    }

    #[test]
    fn an_unattended_step_with_a_host_command_is_refused() {
        let text = "examples = [\"x\"]\n\
            [[step]]\nsay = \"a\"\nexpect = \"ok\"\n\
            [[step]]\nsay = \"b\"\nexpect = \"ok\"\nprobe = [\"curl\", \"x\"]\n\
            [[step]]\nsay = \"c\"\nexpect = \"ok\"\nrun = [\"ls\"]\n";
        assert_eq!(
            reasons(text),
            [
                "step 2 runs a host command (probe)",
                "step 3 runs a host command (run)"
            ]
        );
    }

    #[test]
    fn an_attended_only_step_may_carry_a_host_command() {
        let text = "examples = [\"x\"]\n\
            [[step]]\nsay = \"a\"\nexpect = \"ok\"\n\
            [[step]]\nsay = \"b\"\nexpect = \"ok\"\nattended = true\nrun = [\"ls\"]\n\
            [[step]]\nsay = \"c\"\nconfirm = \"press\"\n";
        assert!(reasons(text).is_empty(), "{:?}", reasons(text));
    }

    #[test]
    fn a_scenario_of_attended_steps_only_has_no_unattended_step() {
        let text = "examples = [\"x\"]\n[[step]]\nsay = \"c\"\nconfirm = \"press\"\n";
        assert_eq!(reasons(text), ["it has no unattended step"]);
    }

    #[test]
    fn detect_false_is_refused() {
        let bench = BENCH.replace("reset = \"dtr\"", "reset = \"dtr\"\ndetect = false");
        let (_d, cfg) = cfg_of(&[("bench.toml", &bench), ("s3/c.toml", PLAIN)]);
        assert_eq!(
            remote_violations(&cfg.scenarios[0]),
            ["board s3 has detect = false"]
        );
    }

    #[test]
    fn the_violation_line_names_board_check_and_every_reason() {
        let (_d, cfg) = cfg_of(&[("bench.toml", BENCH), ("s3/c.toml", PLAIN)]);
        let line = violation_line(&cfg.scenarios[0], &["a".into(), "b".into()]);
        assert_eq!(line, "s3/c cannot run remotely: a; b");
    }

    #[test]
    fn loopback_is_localhost_or_a_loopback_address() {
        for yes in [
            "localhost",
            "127.0.0.1",
            "127.9.9.9",
            "::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(loopback(yes), "{yes}");
        }
        for no in [
            "",
            "example.com",
            "10.0.0.1",
            "::",
            "localhost.evil.test",
            "0.0.0.0",
        ] {
            assert!(!loopback(no), "{no}");
        }
    }

    const TOKEN_ENV: &str = "RUSTYFARIAN_BENCH_TOKEN";

    #[test]
    fn base_url_strips_trailing_slashes() {
        assert_eq!(
            base_url("https://bench.lan:8443//", true, TOKEN_ENV).unwrap(),
            "https://bench.lan:8443"
        );
    }

    #[test]
    fn base_url_refuses_a_non_url_naming_the_value() {
        for bad in [
            "",
            "bench.lan",
            "ftp://x",
            "HTTP://x",
            "http://a b",
            "http://a\\@b",
        ] {
            let msg = base_url(bad, false, TOKEN_ENV).unwrap_err().to_string();
            assert!(
                msg.starts_with("--bench ")
                    && msg.ends_with(": expected an http:// or https:// URL"),
                "{bad:?}: {msg}"
            );
        }
        assert_eq!(
            base_url("bench.lan", false, TOKEN_ENV)
                .unwrap_err()
                .to_string(),
            "--bench 'bench.lan': expected an http:// or https:// URL"
        );
    }

    #[test]
    fn a_token_goes_over_plain_http_to_loopback_only() {
        for ok in [
            "http://localhost:8000",
            "http://127.0.0.1:8000/",
            "http://[::1]:8000",
            "http://user@127.0.0.1",
        ] {
            assert!(base_url(ok, true, TOKEN_ENV).is_ok(), "{ok}");
        }
        for bad in [
            "http://bench.lan:8000",
            "http://127.0.0.1@bench.lan",
            "http://localhost.evil.test",
            "http://127.0.0.1.evil.test",
        ] {
            let msg = base_url(bad, true, TOKEN_ENV).unwrap_err().to_string();
            assert!(
                msg.contains("a token travels only over https://"),
                "{bad}: {msg}"
            );
            assert!(msg.contains("unset $RUSTYFARIAN_BENCH_TOKEN"), "{msg}");
        }
        // No token: plain http to any host is fine (an open bench).
        assert!(base_url("http://bench.lan:8000", false, TOKEN_ENV).is_ok());
        // https is always fine.
        assert!(base_url("https://bench.lan", true, TOKEN_ENV).is_ok());
    }

    fn parsed(body: String) -> Value {
        serde_json::from_str(&body).expect("the body is JSON")
    }

    #[test]
    fn the_body_has_the_python_fields_in_order() {
        let (_d, cfg) = cfg_of(&[("bench.toml", BENCH), ("s3/c.toml", PLAIN)]);
        let body = job_body(&cfg.scenarios[0], "x", b"\x00\x01\xff").unwrap();
        assert_eq!(
            body,
            concat!(
                r#"{"board":{"key":"s3","chip":"esp32s3","name":"CrowPanel","baud":9600,"#,
                r#""reset":"dtr","mac":"aa:bb:cc:dd:ee:ff"},"check":"c","example":"x","#,
                r#""scenario":"examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = \"ok\"\n","#,
                r#""image":"AAH/"}"#
            )
        );
    }

    #[test]
    fn a_board_without_a_mac_sends_none() {
        let bench = BENCH.replace("mac = \"aa:bb:cc:dd:ee:ff\"\n", "");
        let (_d, cfg) = cfg_of(&[("bench.toml", &bench), ("s3/c.toml", PLAIN)]);
        let body = parsed(job_body(&cfg.scenarios[0], "x", b"i").unwrap());
        assert!(body["board"].get("mac").is_none(), "{body}");
        assert_eq!(body["board"]["reset"], "dtr");
    }

    #[test]
    fn bench_local_toml_is_never_uploaded() {
        let local = "[boards.s3]\nmac = \"11:22:33:44:55:66\"\nbaud = 115200\n";
        let (_d, cfg) = cfg_of(&[
            ("bench.toml", BENCH),
            ("bench.local.toml", local),
            ("s3/c.toml", PLAIN),
        ]);
        let board = &cfg.scenarios[0].board;
        // The merged board uses the local values ...
        assert_eq!(board.baud, 115_200);
        assert_eq!(board.mac.as_deref(), Some("11:22:33:44:55:66"));
        // ... the body keeps the committed ones.
        let body = parsed(job_body(&cfg.scenarios[0], "x", b"i").unwrap());
        assert_eq!(body["board"]["baud"], 9600);
        assert_eq!(body["board"]["mac"], "aa:bb:cc:dd:ee:ff");
        assert!(!body.to_string().contains("11:22:33"));
    }

    #[test]
    fn the_scenario_text_uses_universal_newlines() {
        let crlf = "examples = [\"x\"]\r\n[[step]]\r\nsay = \"s\"\rexpect = \"ok\"\r\n";
        let (_d, cfg) = cfg_of(&[("bench.toml", BENCH), ("s3/c.toml", crlf)]);
        let body = parsed(job_body(&cfg.scenarios[0], "x", b"i").unwrap());
        assert_eq!(
            body["scenario"],
            "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = \"ok\"\n"
        );
    }

    #[test]
    fn a_vanished_scenario_file_is_a_config_error_naming_it() {
        let (dir, cfg) = cfg_of(&[("bench.toml", BENCH), ("s3/c.toml", PLAIN)]);
        std::fs::remove_file(dir.path().join("bench/s3/c.toml")).unwrap();
        let err = job_body(&cfg.scenarios[0], "x", b"i").unwrap_err();
        assert!(err.to_string().contains("c.toml"), "{err}");
    }
}

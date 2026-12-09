//! `[[step]]` tables: types, ranges, kinds, probe/run/serial_reject, and Python's check order.

use rustyfarian_cli::bench_config::Step;

use super::common::*;

const PROBE: &str = r#"probe = ["just", "mqtt-watch", "{example}"]"#;
const RUN: &str = r#"run = ["just", "mqtt-pub", "cmd", "{example}"]"#;
const EXPECT_A: &str = r#"expect = "a""#;

fn step_of(lines: &[&str]) -> Step {
    ok(&scenario(lines)).scenarios[0].steps[0].clone()
}

fn bare() -> Step {
    step_of(&[EXPECT_A])
}

#[test]
fn a_step_needs_exactly_one_kind() {
    let bad = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = \"a\"\nduration = 1\n";
    has(&fails(bad), &["exactly one"]);
    has(
        &fails(&scenario(&[])),
        &["needs exactly one of 'expect', 'duration' or 'confirm'"],
    );
    // a probe or a run alone is not a kind
    has(&fails(&scenario(&[PROBE])), &["exactly one"]);
    has(&fails(&scenario(&[RUN])), &["exactly one"]);
}

#[test]
fn an_unknown_step_key_is_rejected_with_a_python_list() {
    let bad = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpcet = \"a\"\n";
    let e = fails(bad);
    assert_eq!(e, "bench/s3/c.toml step 1: unknown keys ['expcet']");
    let bad = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nzz = 1\naa = 2\n";
    has(&fails(bad), &["unknown keys ['aa', 'zz']"]);
}

#[test]
fn a_step_must_be_an_array_of_tables() {
    for steps in ["step = {say = \"s\", expect = \"a\"}\n", "step = [1]\n"] {
        let e = fails(&format!("examples = [\"x\"]\n{steps}"));
        has(&e, &["step"]);
    }
    has(
        &fails("examples = [\"x\"]\nstep = 5\n"),
        &["'step' must be an array of [[step]] tables"],
    );
    has(
        &fails("examples = [\"x\"]\nstep = [1]\n"),
        &["step 1: must be a table"],
    );
}

#[test]
fn bool_fields_reject_non_bool() {
    for (field, value) in [
        ("optional", "\"false\""),
        ("optional", "1"),
        ("arm", "\"true\""),
        ("arm", "0"),
        ("attended", "\"true\""),
        ("attended", "1"),
        ("reset", "1"),
    ] {
        let e = fails(&scenario(&[EXPECT_A, &format!("{field} = {value}")]));
        has(&e, &[&format!("'{field}' must be true or false")]);
    }
}

#[test]
fn numeric_fields_need_finite_real_numbers() {
    for field in ["timeout", "duration", "settle"] {
        for value in ["\"5\"", "true", "[1]", "nan", "inf", "-inf", "+nan"] {
            let lines: Vec<String> = match field {
                "duration" => vec!["reject = \"r\"".into(), format!("duration = {value}")],
                "settle" => vec![
                    EXPECT_A.into(),
                    format!("settle = {value}"),
                    "reject = \"r\"".into(),
                ],
                _ => vec![EXPECT_A.into(), format!("timeout = {value}")],
            };
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            let e = fails(&scenario(&refs));
            has(&e, &[&format!("'{field}' must be a finite number")]);
        }
    }
}

#[test]
fn numeric_ranges() {
    for (lines, field, msg) in [
        (vec![EXPECT_A, "timeout = 0"], "timeout", "must be > 0"),
        (vec![EXPECT_A, "timeout = -1"], "timeout", "must be > 0"),
        (vec!["duration = 0"], "duration", "must be > 0"),
        (vec!["duration = -2.5"], "duration", "must be > 0"),
        (vec![EXPECT_A, "settle = -1"], "settle", "must be >= 0"),
    ] {
        let e = fails(&scenario(&lines));
        has(&e, &[&format!("'{field}' {msg}")]);
    }
}

#[test]
fn numeric_boundaries_load() {
    let s = step_of(&[EXPECT_A, "settle = 0", "timeout = 5"]);
    assert_eq!((s.settle, s.timeout), (0.0, 5.0));
    let s = step_of(&["duration = 0.001"]);
    assert_eq!(s.duration, Some(0.001));
}

#[test]
fn defaults() {
    let s = bare();
    assert_eq!((s.timeout, s.settle, s.run_timeout), (30.0, 0.0, 30.0));
    assert_eq!(
        (s.arm, s.optional, s.attended, s.reset),
        (true, false, false, false)
    );
    assert!(s.probe.is_empty() && s.run.is_empty());
    assert_eq!(
        (s.duration, s.reject, s.confirm, s.serial_reject),
        (None, None, None, None)
    );
}

#[test]
fn string_fields_are_type_checked() {
    for line in [
        "reject = 5",
        "reject = ['a']",
        "reject = ''",
        "confirm = 5",
        "confirm = true",
        "confirm = ''",
        "expect = []",
        "expect = [1]",
        "expect = ''",
    ] {
        let key = line.split(" =").next().expect("key");
        let extra = if key == "reject" { EXPECT_A } else { "" };
        let e = fails(&scenario(&[line, extra]));
        has(&e, &[key]);
    }
    has(
        &fails(&scenario(&["expect = []"])),
        &["'expect' must hold non-empty patterns"],
    );
    has(
        &fails(&scenario(&["expect = [1]"])),
        &["step 1: expect: expected a string or a list of strings"],
    );
    has(
        &fails(&scenario(&["expect = ['ok', '  ']"])),
        &["'expect' must hold non-empty patterns"],
    );
    // blank is judged with Python's strip, which includes \x1f and U+00A0
    has(
        &fails(&scenario(&["confirm = \"\\u001f\\u00a0\""])),
        &["'confirm' must be a non-empty string"],
    );
}

#[test]
fn say_must_be_a_non_empty_string() {
    for say in ["say = 5", "say = \"\"", "say = \"   \""] {
        let text = format!("examples = [\"x\"]\n[[step]]\n{say}\nexpect = \"a\"\n");
        has(&fails(&text), &["say"]);
    }
    let text = "examples = [\"x\"]\n[[step]]\nexpect = \"a\"\n";
    has(&fails(text), &["step 1: missing 'say'"]);
}

#[test]
fn invalid_regexes_fail_at_load_naming_the_step() {
    for pattern in ["(", "[a-"] {
        for (line, extra) in [
            (format!("reject = '{pattern}'"), EXPECT_A.to_owned()),
            (format!("expect = ['ok', '{pattern}']"), String::new()),
            (
                format!("serial_reject = '{pattern}'"),
                format!("{PROBE}\n{EXPECT_A}"),
            ),
        ] {
            let e = fails(&scenario(&[&line, &extra]));
            has(&e, &["c.toml step 1", "invalid regex in"]);
        }
    }
}

#[test]
fn every_key_still_loads() {
    let text = r#"
examples = ["a", "b"]

[[step]]
say = "banner"
expect = ["one", "two"]
timeout = 10
settle = 0.5
reject = "panic|abort"
arm = false

[[step]]
say = "watch"
duration = 5
reject = "pressed"
optional = true

[[step]]
say = "look"
confirm = "Is it green?"
"#;
    let cfg = ok(text);
    let s = &cfg.scenarios[0];
    let (a, b, c) = (&s.steps[0], &s.steps[1], &s.steps[2]);
    assert_eq!(a.expect, ["one", "two"]);
    assert_eq!((a.timeout, a.settle, a.arm), (10.0, 0.5, false));
    assert_eq!(a.reject.as_deref(), Some("panic|abort"));
    assert_eq!(
        (b.duration, b.optional, b.reject.as_deref()),
        (Some(5.0), true, Some("pressed"))
    );
    assert_eq!(c.confirm.as_deref(), Some("Is it green?"));
    assert_eq!(s.examples, ["a", "b"]);
}

#[test]
fn integers_and_floats_are_both_numbers() {
    let s = step_of(&[EXPECT_A, "timeout = 10"]);
    assert_eq!(s.timeout, 10.0);
    let s = step_of(&[EXPECT_A, "timeout = 2.5"]);
    assert_eq!(s.timeout, 2.5);
}

#[test]
fn attended_parses_and_needs_a_person() {
    let text = format!(
        "{}[[step]]\nsay = \"t\"\nexpect = \"b\"\n",
        scenario(&[EXPECT_A, "attended = true"])
    );
    let cfg = ok(&text);
    let (first, second) = (&cfg.scenarios[0].steps[0], &cfg.scenarios[0].steps[1]);
    assert!(first.attended && first.needs_person());
    assert!(!second.attended && !second.needs_person());
    assert!(step_of(&["confirm = \"ok?\""]).needs_person());
    assert!(!bare().needs_person());
}

// probe

#[test]
fn probe_parses_with_expect_and_with_duration() {
    let s = step_of(&[PROBE, "expect = \"online\""]);
    assert_eq!(s.probe, ["just", "mqtt-watch", "{example}"]);
    assert_eq!(s.expect, ["online"]);
    let s = step_of(&[PROBE, "duration = 5", "reject = \"refused\""]);
    assert_eq!(s.duration, Some(5.0));
    assert!(!s.needs_person());
}

#[test]
fn a_malformed_probe_is_a_config_error() {
    for (value, message) in [
        ("[]", "must not be empty"),
        ("[1, \"x\"]", "expected a string or a list of strings"),
        ("[\"just\", \"{nope}\"]", "unknown placeholder {nope}"),
        ("[\"just\", \"{unclosed\"]", "bad placeholder"),
    ] {
        let e = fails(&scenario(&[&format!("probe = {value}"), EXPECT_A]));
        has(&e, &[message, "step 1: probe"]);
    }
}

#[test]
fn a_probe_step_cannot_also_confirm_or_reset() {
    let e = fails(&scenario(&[PROBE, "confirm = \"ok?\""]));
    has(&e, &["'probe' cannot be combined with 'confirm'"]);
    let e = fails(&scenario(&[PROBE, EXPECT_A, "reset = true"]));
    has(&e, &["'probe' cannot be combined with 'reset'"]);
}

#[test]
fn probe_run_say_and_confirm_accept_each_reserved_placeholder() {
    for name in ["port", "example", "board", "chip", "mac"] {
        let word = format!("{{{name}}}");
        let s = step_of(&[&format!("probe = [\"watch\", \"{word}\"]"), EXPECT_A]);
        assert_eq!(s.probe, ["watch".to_owned(), word.clone()]);
        let s = step_of(&[&format!("run = [\"pub\", \"{word}\"]"), EXPECT_A]);
        assert_eq!(s.run, ["pub".to_owned(), word.clone()]);
        let text = format!("examples = [\"x\"]\n[[step]]\nsay = \"plug {word}\"\nexpect = \"a\"\n");
        assert_eq!(ok(&text).scenarios[0].steps[0].say, format!("plug {word}"));
        let s = step_of(&[&format!("confirm = \"is {word} lit?\"")]);
        assert_eq!(
            s.confirm.as_deref(),
            Some(format!("is {word} lit?").as_str())
        );
    }
}

const CAPTURING: &str = r#"examples = ["x"]
[[step]]
say = "learn the id"
expect = 'client (?P<cid>\w+)'
[[step]]
say = "watch the broker"
probe = ["watch", "{cid}"]
expect = "online"
"#;

#[test]
fn probe_run_and_prompts_accept_a_name_an_earlier_step_captured() {
    assert_eq!(
        ok(CAPTURING).scenarios[0].steps[1].probe,
        ["watch", "{cid}"]
    );
    let run = CAPTURING.replace("probe = ", "run = ");
    assert_eq!(ok(&run).scenarios[0].steps[1].run, ["watch", "{cid}"]);
    let prompting = r#"examples = ["x"]
[[step]]
say = "learn the id"
expect = 'client (?P<cid>\w+)'
[[step]]
say = "look at {cid}"
confirm = "is {cid} lit?"
"#;
    let step = &ok(prompting).scenarios[0].steps[1];
    assert_eq!(step.say, "look at {cid}");
    assert_eq!(step.confirm.as_deref(), Some("is {cid} lit?"));
}

#[test]
fn a_name_only_a_later_or_the_same_step_captures_is_unknown() {
    let later = "examples = [\"x\"]\n[[step]]\nsay = \"watch\"\nprobe = [\"watch\", \"{cid}\"]\nexpect = \"a\"\n\
        [[step]]\nsay = \"learn\"\nexpect = 'client (?P<cid>\\w+)'\n";
    has(&fails(later), &["unknown placeholder {cid}"]);
    for line in [
        "probe = [\"watch\", \"{cid}\"]",
        "run = [\"pub\", \"{cid}\"]",
    ] {
        has(
            &fails(&scenario(&[line, "expect = 'client (?P<cid>\\w+)'"])),
            &["unknown placeholder {cid}"],
        );
    }
    has(
        &fails(&scenario(&[
            "confirm = \"is {cid} lit?\"",
            "expect = 'client (?P<cid>\\w+)'",
        ])),
        &["unknown placeholder {cid}"],
    );
    let say = "examples = [\"x\"]\n[[step]]\nsay = \"{cid}\"\nexpect = 'client (?P<cid>\\w+)'\n";
    has(&fails(say), &["unknown placeholder {cid}"]);
    let later_say = "examples = [\"x\"]\n[[step]]\nsay = \"look at {cid}\"\nexpect = \"a\"\n\
        [[step]]\nsay = \"learn\"\nexpect = 'client (?P<cid>\\w+)'\n";
    has(&fails(later_say), &["unknown placeholder {cid}"]);
}

#[test]
fn a_capture_named_like_a_reserved_field_still_loads() {
    let text = CAPTURING
        .replace("(?P<cid>", "(?P<port>")
        .replace("{cid}", "{port}");
    assert_eq!(ok(&text).scenarios[0].steps[1].probe, ["watch", "{port}"]);
    let text = CAPTURING
        .replace("(?P<cid>", "(?P<mac>")
        .replace("{cid}", "{mac}");
    assert!(ok(&text).scenarios[0].steps.len() == 2);
}

#[test]
fn captures_come_from_expect_only() {
    // a group in `reject` is not a capture
    let text = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = \"a\"\nreject = '(?P<r>x)'\n\
        [[step]]\nsay = \"{r}\"\nexpect = \"b\"\n";
    has(&fails(text), &["unknown placeholder {r}"]);
}

#[test]
fn a_probe_step_with_attended_is_accepted_and_needs_a_person() {
    let s = step_of(&[PROBE, EXPECT_A, "attended = true"]);
    assert!(s.attended && s.needs_person());
}

// serial_reject

#[test]
fn serial_reject_parses_on_a_probe_step() {
    let s = step_of(&[PROBE, EXPECT_A, "serial_reject = 'PANIC|boom'"]);
    assert_eq!(s.serial_reject.as_deref(), Some("PANIC|boom"));
}

#[test]
fn serial_reject_without_probe_is_a_config_error() {
    for kind in [EXPECT_A, "duration = 5", "confirm = \"ok?\""] {
        let e = fails(&scenario(&[kind, "serial_reject = 'PANIC'"]));
        has(&e, &["'serial_reject' needs 'probe'"]);
    }
}

#[test]
fn serial_reject_is_a_string_and_may_refer_to_earlier_captures_only() {
    has(
        &fails(&scenario(&[PROBE, EXPECT_A, "serial_reject = 5"])),
        &["serial_reject"],
    );
    let text = "examples = [\"x\"]\n[[step]]\nsay = \"learn\"\nexpect = 'pole (?P<pole>SOUTH|NORTH)'\n\
        [[step]]\nsay = \"watch\"\nprobe = [\"watch\"]\nexpect = \"a\"\nserial_reject = 'PANIC (?P=pole)'\n";
    assert_eq!(
        ok(text).scenarios[0].steps[1].serial_reject.as_deref(),
        Some("PANIC (?P=pole)")
    );
    let e = fails(&scenario(&[
        PROBE,
        EXPECT_A,
        "serial_reject = 'PANIC (?P=pole)'",
    ]));
    has(&e, &["'serial_reject' refers to (?P=pole)"]);
}

// run

#[test]
fn run_parses_and_defaults_its_timeout() {
    let s = step_of(&[RUN, "expect = \"rx\""]);
    assert_eq!(s.run, ["just", "mqtt-pub", "cmd", "{example}"]);
    assert_eq!(
        (s.run_timeout, s.expect.as_slice()),
        (30.0, ["rx".to_owned()].as_slice())
    );
    let s = step_of(&[RUN, "duration = 5", "run_timeout = 5"]);
    assert_eq!((s.run_timeout, s.duration), (5.0, Some(5.0)));
}

#[test]
fn run_cannot_be_combined_with_confirm_but_may_with_probe_and_reset() {
    let e = fails(&scenario(&[RUN, "confirm = \"ok?\""]));
    has(&e, &["'run' cannot be combined with 'confirm'"]);
    let s = step_of(&[PROBE, RUN, EXPECT_A]);
    assert!(!s.probe.is_empty() && !s.run.is_empty());
    assert!(step_of(&[RUN, EXPECT_A, "reset = true"]).reset);
}

#[test]
fn run_timeout_must_be_a_positive_number_and_needs_run() {
    for value in ["0", "-1", "-0.5", "\"soon\"", "true"] {
        let e = fails(&scenario(&[
            RUN,
            EXPECT_A,
            &format!("run_timeout = {value}"),
        ]));
        has(&e, &["run_timeout"]);
    }
    let e = fails(&scenario(&[EXPECT_A, "run_timeout = 5"]));
    has(&e, &["'run_timeout' needs 'run'"]);
    // a wrong type is reported before the missing `run`
    let e = fails(&scenario(&[EXPECT_A, "run_timeout = \"soon\""]));
    has(&e, &["'run_timeout' must be a finite number"]);
}

#[test]
fn a_malformed_run_is_a_config_error() {
    for (value, message) in [
        ("[]", "must not be empty"),
        ("[1, \"x\"]", "expected a string or a list of strings"),
        ("[\"just\", \"{nope}\"]", "unknown placeholder {nope}"),
    ] {
        let e = fails(&scenario(&[&format!("run = {value}"), EXPECT_A]));
        has(&e, &[message, "step 1: run"]);
    }
}

// Python's check order: the first error is the one named.

#[test]
fn step_errors_are_reported_in_pythons_order() {
    // unknown keys before say
    let text = "examples = [\"x\"]\n[[step]]\nbogus = 1\n";
    has(&fails(text), &["unknown keys ['bogus']"]);
    // say before expect
    let text = "examples = [\"x\"]\n[[step]]\nsay = 5\nexpect = 5\n";
    has(&fails(text), &["'say' must be a non-empty string"]);
    // expect patterns before numbers
    has(
        &fails(&scenario(&["expect = '('", "timeout = 0"])),
        &["invalid regex"],
    );
    // numbers' types before ranges: duration's type error before timeout's range
    has(
        &fails(&scenario(&[EXPECT_A, "timeout = 0", "duration = \"x\""])),
        &["'duration' must be a finite number"],
    );
    // ranges before the prompt placeholder check
    let text = "examples = [\"x\"]\n[[step]]\nsay = \"{nope}\"\nexpect = \"a\"\ntimeout = 0\n";
    has(&fails(text), &["'timeout' must be > 0"]);
    // placeholders before the kind count
    let text = "examples = [\"x\"]\n[[step]]\nsay = \"{nope}\"\n";
    has(&fails(text), &["unknown placeholder {nope}"]);
    // kind count before attended's type
    has(&fails(&scenario(&["attended = 1"])), &["exactly one"]);
    // attended/reset types before probe
    has(
        &fails(&scenario(&[EXPECT_A, "attended = 1", "probe = []"])),
        &["'attended' must be true or false"],
    );
    // probe before serial_reject, serial_reject before run, run before run_timeout
    has(
        &fails(&scenario(&[EXPECT_A, "probe = []", "serial_reject = 5"])),
        &["probe: must not be empty"],
    );
    has(
        &fails(&scenario(&[EXPECT_A, "serial_reject = 5", "run = []"])),
        &["'serial_reject' must be a non-empty string"],
    );
    has(
        &fails(&scenario(&[EXPECT_A, "run = []", "run_timeout = 0"])),
        &["run: must not be empty"],
    );
    // optional/arm are checked last, optional first
    has(
        &fails(&scenario(&[EXPECT_A, "arm = 1", "optional = 1"])),
        &["'optional' must be true or false"],
    );
    has(
        &fails(&scenario(&[EXPECT_A, "arm = 1", "run_timeout = 5"])),
        &["'run_timeout' needs 'run'"],
    );
}

// -- hub keys: `power`, `power_off_s`, `data` ---------------------------------------------------

const AT: &str = "bench/s3/c.toml step 1: ";

fn hub_fails(lines: &[&str]) -> String {
    fails(&scenario(lines))
}

#[test]
fn hub_keys_default_to_nothing() {
    let s = bare();
    assert_eq!((s.power, s.data, s.power_off_s), (None, None, 2.0));
    assert_eq!(s.current, None);
}

#[test]
fn power_data_and_power_off_s_are_stored() {
    use rustyfarian_cli::bench_config::{DataSwitch, Power};
    let s = step_of(&["power = \"cycle\"", "power_off_s = 3", EXPECT_A]);
    assert_eq!((s.power, s.power_off_s), (Some(Power::Cycle), 3.0));
    let s = step_of(&["power = \"on\"", EXPECT_A]);
    assert_eq!(s.power, Some(Power::On));
    let s = step_of(&["power = \"off\"", "duration = 1"]);
    assert_eq!(s.power, Some(Power::Off));
    let s = step_of(&["data = \"on\"", EXPECT_A]);
    assert_eq!(s.data, Some(DataSwitch::On));
    let s = step_of(&["data = \"off\"", "duration = 1", "reset = false"]);
    assert_eq!(s.data, Some(DataSwitch::Off));
}

#[test]
fn power_and_data_take_only_their_own_words() {
    let power = format!("{AT}'power' must be one of \"cycle\", \"off\", \"on\"");
    for v in ["\"toggle\"", "1", "true", "\"cycle \""] {
        assert_eq!(hub_fails(&[&format!("power = {v}"), EXPECT_A]), power);
    }
    let data = format!("{AT}'data' must be one of \"off\", \"on\"");
    for v in ["\"cycle\"", "0", "false"] {
        assert_eq!(hub_fails(&[&format!("data = {v}"), EXPECT_A]), data);
    }
}

#[test]
fn power_combinations_are_refused() {
    assert_eq!(
        hub_fails(&["power = \"on\"", "reset = true", EXPECT_A]),
        format!("{AT}'power' cannot be combined with 'reset'")
    );
    // only a real `true` conflicts here; a non-boolean reset is judged later
    has(
        &hub_fails(&["power = \"on\"", "reset = 1", EXPECT_A]),
        &["'reset' must be true or false"],
    );
    assert_eq!(
        hub_fails(&["power = \"on\"", "data = \"on\"", EXPECT_A]),
        format!("{AT}'power' cannot be combined with 'data'")
    );
}

#[test]
fn power_off_s_needs_power_cycle_and_a_positive_number() {
    let needs = format!("{AT}'power_off_s' needs power = \"cycle\"");
    assert_eq!(hub_fails(&["power_off_s = 1", EXPECT_A]), needs);
    assert_eq!(
        hub_fails(&["power = \"on\"", "power_off_s = 1", EXPECT_A]),
        needs
    );
    // the missing cycle wins over a bad number
    assert_eq!(hub_fails(&["power_off_s = \"x\"", EXPECT_A]), needs);
    let cycle = "power = \"cycle\"";
    assert_eq!(
        hub_fails(&[cycle, "power_off_s = \"x\"", EXPECT_A]),
        format!("{AT}'power_off_s' must be a finite number")
    );
    for v in ["0", "-1", "0.0"] {
        assert_eq!(
            hub_fails(&[cycle, &format!("power_off_s = {v}"), EXPECT_A]),
            format!("{AT}'power_off_s' must be > 0")
        );
    }
}

#[test]
fn an_off_step_needs_a_duration_and_takes_nothing_else() {
    for (key, line) in [("power", "power = \"off\""), ("data", "data = \"off\"")] {
        assert_eq!(
            hub_fails(&[line, EXPECT_A]),
            format!("{AT}'{key} = \"off\"' needs 'duration'")
        );
        for (other, extra) in [
            ("expect", "expect = \"x\""),
            ("confirm", "confirm = \"ok?\""),
            ("reset", "reset = true"),
            ("probe", "probe = [\"tail\"]"),
            ("run", "run = [\"echo\"]"),
            ("reject", "reject = \"PANIC\""),
            ("settle", "settle = 1"),
            ("serial_reject", "probe = [\"tail\"]\nserial_reject = \"P\""),
        ] {
            let want = if other == "serial_reject" {
                "probe"
            } else {
                other
            };
            let e = hub_fails(&[line, "duration = 1", extra]);
            if key == "power" && other == "reset" {
                // a boolean `reset = true` meets the earlier power + reset rule first
                assert_eq!(e, format!("{AT}'power' cannot be combined with 'reset'"));
            } else {
                assert_eq!(
                    e,
                    format!("{AT}'{key} = \"off\"' cannot be combined with '{want}'")
                );
            }
        }
    }
}

#[test]
fn an_off_steps_reset_is_judged_by_python_truthiness() {
    let line = ["power = \"off\"", "duration = 1"];
    assert!(
        step_of(&[line[0], line[1], "reset = false"])
            .power
            .is_some()
    );
    // 0, "" and [] are falsy in Python and pass this check (the bool check then refuses them)
    for falsy in ["0", "0.0", "\"\"", "[]", "{}"] {
        let e = hub_fails(&[line[0], line[1], &format!("reset = {falsy}")]);
        has(&e, &["'reset' must be true or false"]);
    }
    for truthy in ["1", "2.5", "\"x\"", "[1]", "{a = 1}"] {
        assert_eq!(
            hub_fails(&[line[0], line[1], &format!("reset = {truthy}")]),
            format!("{AT}'power = \"off\"' cannot be combined with 'reset'")
        );
    }
}

#[test]
fn hub_errors_come_before_a_bad_expect_and_after_unknown_keys() {
    let bad_expect = "expect = \"(\"";
    assert_eq!(
        hub_fails(&["power = \"toggle\"", bad_expect]),
        format!("{AT}'power' must be one of \"cycle\", \"off\", \"on\"")
    );
    assert_eq!(
        hub_fails(&["power = \"toggle\"", "bogus = 1", EXPECT_A]),
        format!("{AT}unknown keys ['bogus']")
    );
}

// -- `current` ----------------------------------------------------------------------------------

#[test]
fn current_bounds_are_stored() {
    let s = step_of(&["duration = 5", "current = { min_ma = 70, peak_ma = 200.5 }"]);
    let c = s.current.expect("current");
    assert_eq!(
        (c.min_ma, c.max_ma, c.peak_ma),
        (Some(70.0), None, Some(200.5))
    );
    let s = step_of(&[
        "duration = 5",
        "data = \"off\"",
        "current = { max_ma = 30 }",
    ]);
    assert_eq!(s.current.expect("current").max_ma, Some(30.0));
}

#[test]
fn current_must_be_a_table_with_known_keys_and_something_in_it() {
    let here = format!("{AT}current");
    assert_eq!(
        hub_fails(&["duration = 1", "current = 60"]),
        format!("{here} must be a table, e.g. {{ min_ma = 60 }}")
    );
    assert_eq!(
        hub_fails(&["duration = 1", "current = {}"]),
        format!("{here} must set at least one of min_ma, max_ma, peak_ma")
    );
    assert_eq!(
        hub_fails(&["duration = 1", "current = { zz = 1, aa = 2, min_ma = 40 }"]),
        format!("{here} has unknown keys ['aa', 'zz']; allowed: min_ma, max_ma, peak_ma")
    );
}

#[test]
fn current_needs_a_duration() {
    assert_eq!(
        hub_fails(&[EXPECT_A, "current = { min_ma = 60 }"]),
        format!("{AT}current needs 'duration': the current is judged over a watch window")
    );
}

#[test]
fn a_bound_is_a_finite_positive_number() {
    let here = format!("{AT}current");
    for v in ["\"x\"", "true", "nan", "inf"] {
        assert_eq!(
            hub_fails(&["duration = 1", &format!("current = {{ min_ma = {v} }}")]),
            format!("{here}.min_ma: 'min_ma' must be a finite number")
        );
    }
    for v in ["0", "-5"] {
        assert_eq!(
            hub_fails(&["duration = 1", &format!("current = {{ peak_ma = {v} }}")]),
            format!("{here}.peak_ma must be > 0")
        );
    }
}

#[test]
fn bounds_are_checked_against_the_hub_floor_and_each_other() {
    let here = format!("{AT}current");
    let cur = |t: &str| hub_fails(&["duration = 1", &format!("current = {{ {t} }}")]);
    assert_eq!(
        cur("min_ma = 29"),
        format!("{here}.min_ma must be >= 30: the hub reads 0 below 30 mA")
    );
    assert!(
        step_of(&["duration = 1", "current = { min_ma = 30 }"])
            .current
            .is_some()
    );
    assert_eq!(
        cur("min_ma = 80, max_ma = 40"),
        format!("{here}: min_ma must not exceed max_ma")
    );
    assert_eq!(
        cur("max_ma = 80, peak_ma = 40"),
        format!(
            "{here}: max_ma must not exceed peak_ma: a mean cannot pass max_ma and still reach peak_ma, so the peak bound could never trigger"
        )
    );
    assert_eq!(
        cur("min_ma = 80, peak_ma = 40"),
        format!("{here}: min_ma must not exceed peak_ma")
    );
}

#[test]
fn a_run_timeout_error_comes_before_a_bad_current() {
    assert_eq!(
        hub_fails(&["duration = 1", "run_timeout = 5", "current = 1"]),
        format!("{AT}'run_timeout' needs 'run'")
    );
    // and the bool keys are read after current
    assert_eq!(
        hub_fails(&["duration = 1", "optional = 1", "current = 1"]),
        format!("{AT}current must be a table, e.g. {{ min_ma = 60 }}")
    );
}

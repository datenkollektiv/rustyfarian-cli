//! Scenario files: discovery, `examples`, hooks, and the checks that run after the steps.

use super::common::*;

const EXPECT_A: &str = r#"expect = "a""#;

#[test]
fn examples_may_be_a_single_string() {
    let cfg = ok(&scenario_with(&[EXPECT_A], "\"solo\""));
    assert_eq!(cfg.scenarios[0].examples, ["solo"]);
}

#[test]
fn examples_must_be_safe_names() {
    for examples in [
        "\"\"",
        "\"a/b\"",
        "[]",
        "[1]",
        "[\"a/b\"]",
        "[\"../x\"]",
        "[\"\"]",
        "[\"a..b\"]",
        "5",
    ] {
        let e = fails(&scenario_with(&[EXPECT_A], examples));
        has(
            &e,
            &["c.toml: 'examples' must be a non-empty list of names without '/' or '..'"],
        );
    }
}

#[test]
fn a_scenario_needs_examples_and_steps() {
    let e = fails("[[step]]\nsay = \"s\"\nexpect = \"a\"\n");
    assert_eq!(e, "bench/s3/c.toml: missing 'examples'");
    let e = fails("examples = [\"x\"]\n");
    assert_eq!(e, "bench/s3/c.toml: no [[step]] entries");
}

#[test]
fn examples_are_checked_last() {
    // a bad `examples` does not hide the no-steps error
    let e = fails("examples = []\n");
    has(&e, &["no [[step]] entries"]);
    // nor a bad step
    let e = fails("examples = []\n[[step]]\nsay = \"s\"\n");
    has(&e, &["exactly one"]);
}

#[test]
fn hooks_parse_as_lists_of_argv_lists_in_order() {
    let text = hooked(&[
        r#"setup = [["just", "mosquitto", "up"], ["just", "mqtt-status"]]"#,
        r#"teardown = [["just", "mosquitto", "down"]]"#,
    ]);
    let cfg = ok(&text);
    let sc = &cfg.scenarios[0];
    assert_eq!(
        sc.setup,
        [vec!["just", "mosquitto", "up"], vec!["just", "mqtt-status"]]
    );
    assert_eq!(sc.teardown, [vec!["just", "mosquitto", "down"]]);
}

#[test]
fn a_scenario_without_hooks_has_empty_ones_and_a_60_s_timeout() {
    let cfg = ok(&scenario(&[EXPECT_A]));
    let sc = &cfg.scenarios[0];
    assert!(sc.setup.is_empty() && sc.teardown.is_empty());
    assert_eq!(sc.hook_timeout, 60.0);
}

#[test]
fn hook_timeout_is_read_and_must_be_positive() {
    assert_eq!(
        ok(&hooked(&["hook_timeout = 5"])).scenarios[0].hook_timeout,
        5.0
    );
    for value in ["0", "-1", "\"long\"", "true"] {
        let e = fails(&hooked(&[&format!("hook_timeout = {value}")]));
        has(&e, &["hook_timeout"]);
    }
    has(
        &fails(&hooked(&["hook_timeout = 0"])),
        &["'hook_timeout' must be > 0"],
    );
}

#[test]
fn a_hook_that_is_not_a_list_is_a_config_error() {
    for key in ["setup", "teardown"] {
        for value in ["5", "'just up'"] {
            let e = fails(&hooked(&[&format!("{key} = {value}")]));
            has(&e, &[&format!("'{key}' must be a list of argv lists")]);
        }
    }
    has(
        &fails(&hooked(&["setup = 5"])),
        &["e.g. [[\"just\", \"up\"]]"],
    );
}

#[test]
fn a_malformed_hook_command_names_its_index() {
    for key in ["setup", "teardown"] {
        for (value, index) in [
            ("[[]]", 0),
            ("[[\"a\", 1]]", 0),
            ("[5]", 0),
            ("[[\"ok\"], []]", 1),
        ] {
            let e = fails(&hooked(&[&format!("{key} = {value}")]));
            has(&e, &[&format!("{key}[{index}]")]);
        }
    }
}

#[test]
fn setup_accepts_example_and_board_only() {
    let cfg = ok(&hooked(&[r#"setup = [["up", "{example}", "{board}"]]"#]));
    assert_eq!(cfg.scenarios[0].setup, [vec!["up", "{example}", "{board}"]]);
    // `cid` is what an earlier step captures: hooks never see captures
    for name in ["chip", "mac", "nope", "cid", "port"] {
        let text = format!(
            "examples = [\"x\"]\nsetup = [[\"up\", \"{{{name}}}\"]]\n\
             [[step]]\nsay = \"learn\"\nexpect = 'client (?P<cid>\\w+)'\n"
        );
        has(
            &fails(&text),
            &["setup[0]", &format!("unknown placeholder {{{name}}}")],
        );
    }
    let text = hooked(&["setup = [[\"a\"], [\"up\", \"{mac}\"]]"]);
    has(&fails(&text), &["setup[1]", "unknown placeholder {mac}"]);
}

#[test]
fn teardown_accepts_each_reserved_placeholder_but_no_capture() {
    for name in ["port", "example", "board", "chip", "mac"] {
        let word = format!("{{{name}}}");
        let cfg = ok(&hooked(&[&format!("teardown = [[\"down\", \"{word}\"]]")]));
        assert_eq!(cfg.scenarios[0].teardown, [vec!["down".to_owned(), word]]);
    }
    let text = "examples = [\"x\"]\nteardown = [[\"down\", \"{cid}\"]]\n\
        [[step]]\nsay = \"learn\"\nexpect = 'client (?P<cid>\\w+)'\n";
    has(&fails(text), &["teardown[0]", "unknown placeholder {cid}"]);
}

#[test]
fn a_reset_step_on_a_reset_none_board_is_rejected() {
    let bench = format!("{BENCH}reset = \"none\"\n");
    let text = scenario(&[EXPECT_A, "reset = true"]);
    let e = fails_with(&bench, &text);
    assert_eq!(
        e,
        "bench/s3/c.toml: a step sets 'reset', but board s3 has reset = none"
    );
    // no reset step: fine
    load_scenario_with(&scenario(&[EXPECT_A]), &bench).expect("loads");
}

#[test]
fn hook_errors_come_before_the_reset_none_and_no_steps_errors() {
    let bench = format!("{BENCH}reset = \"none\"\n");
    let text =
        "examples = [\"x\"]\nsetup = 5\n[[step]]\nsay = \"s\"\nexpect = \"a\"\nreset = true\n";
    has(&fails_with(&bench, text), &["'setup' must be a list"]);
    let text = "examples = [\"x\"]\nhook_timeout = 0\n";
    has(&fails(text), &["'hook_timeout' must be > 0"]);
}

#[test]
fn scenario_errors_name_the_path_relative_to_the_repo() {
    let repo = Repo::new(&[("bench.toml", BENCH), ("s3/c.toml", "examples = [\"x\"]\n")]);
    let e = repo.load().unwrap_err().to_string();
    assert_eq!(e, "bench/s3/c.toml: no [[step]] entries");
}

#[test]
fn read_errors_name_the_full_path() {
    let repo = Repo::new(&[("bench.toml", BENCH), ("s3/c.toml", "examples = [\n")]);
    let e = repo.load().unwrap_err().to_string();
    let full = repo.path().join("bench/s3/c.toml");
    assert!(e.starts_with(&format!("{}: ", full.display())), "{e}");
    repo.put_bytes("s3/c.toml", b"\xff\xfe");
    let e = repo.load().unwrap_err().to_string();
    assert!(e.starts_with(&format!("{}: ", full.display())), "{e}");
}

#[test]
fn only_toml_files_are_scenarios_and_dotfiles_and_directories_count() {
    let text = scenario(&[EXPECT_A]);
    let repo = Repo::new(&[
        ("bench.toml", BENCH),
        ("s3/b.toml", &text),
        ("s3/a.toml", &text),
        ("s3/notes.md", "not a scenario"),
        ("s3/results.jsonl", "{}"),
        ("s3/c.toml.bak", "not a scenario"),
        ("s3/logs/run.log", "x"),
    ]);
    let cfg = repo.load().expect("loads");
    let names: Vec<_> = cfg.scenarios.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["a", "b"]);

    // a dotfile ending in .toml is read as a scenario (and fails like any bad one)
    repo.put("s3/.hidden.toml", "examples = [\"x\"]\n");
    let e = repo.load().unwrap_err().to_string();
    assert_eq!(e, "bench/s3/.hidden.toml: no [[step]] entries");

    // a directory named *.toml is read too, and its read error is a ConfigError
    let repo = Repo::new(&[("bench.toml", BENCH), ("s3/dir.toml/x", "x")]);
    let e = repo.load().unwrap_err().to_string();
    assert!(e.contains("dir.toml"), "{e}");
}

#[test]
fn a_missing_board_directory_means_no_scenarios() {
    let repo = Repo::new(&[("bench.toml", BENCH)]);
    assert!(repo.load().expect("loads").scenarios.is_empty());
}

#[test]
fn scenarios_follow_boards_sorted_by_key_not_document_order() {
    let bench = "[commands]\nbuild = \"b\"\nflash = \"f\"\n\
        [boards.zeta]\nchip = \"x\"\n[boards.alpha]\nchip = \"x\"\n";
    let text = scenario(&[EXPECT_A]);
    let repo = Repo::new(&[
        ("bench.toml", bench),
        ("zeta/z.toml", &text),
        ("alpha/a.toml", &text),
    ]);
    let cfg = repo.load().expect("loads");
    let order: Vec<_> = cfg
        .scenarios
        .iter()
        .map(|s| (s.board.key.as_str(), s.name.as_str()))
        .collect();
    assert_eq!(order, [("alpha", "a"), ("zeta", "z")]);
    // while the boards map keeps the document order
    assert_eq!(cfg.boards.keys().collect::<Vec<_>>(), ["zeta", "alpha"]);
}

#[test]
fn a_scenario_carries_its_board_and_path() {
    let cfg = ok(&scenario(&[EXPECT_A]));
    let sc = &cfg.scenarios[0];
    assert_eq!(sc.board.key, "s3");
    assert!(sc.path.ends_with("bench/s3/c.toml"));
}

// -- `_check_outage`: no `expect` and no `{port}` while the board is cut ------------------------

const BOOT: &str = "[[step]]\nsay = \"boot\"\nexpect = \"boot:\"\n";
const OFF_POWER: &str = "[[step]]\nsay = \"cut\"\npower = \"off\"\nduration = 1\n";
const OFF_DATA: &str = "[[step]]\nsay = \"cut\"\ndata = \"off\"\nduration = 1\n";
const BACK_POWER: &str = "[[step]]\nsay = \"back\"\npower = \"on\"\nexpect = \"boot:\"\n";
const BACK_POWER_QUIET: &str = "[[step]]\nsay = \"back\"\npower = \"on\"\nduration = 1\n";
const BACK_DATA: &str = "[[step]]\nsay = \"back\"\ndata = \"on\"\nexpect = \"boot:\"\n";
const CYCLE: &str = "[[step]]\nsay = \"cold\"\npower = \"cycle\"\nexpect = \"boot:\"\n";
const WATCH: &str = "[[step]]\nsay = \"watch\"\nduration = 1\nreject = \"PANIC\"\n";
const ATTENDED_BACK: &str =
    "[[step]]\nsay = \"back\"\npower = \"on\"\nexpect = \"boot:\"\nattended = true\n";
const ATTENDED_OFF: &str =
    "[[step]]\nsay = \"cut\"\npower = \"off\"\nduration = 1\nattended = true\n";
const ATTENDED_BOOT: &str = "[[step]]\nsay = \"boot\"\nexpect = \"boot:\"\nattended = true\n";
const HOOK_PORT: &str = "[[step]]\nsay = \"hook\"\nrun = [\"hook\", \"{port}\"]\nduration = 1\n";
const PROBE_PORT: &str =
    "[[step]]\nsay = \"probe\"\nprobe = [\"tail\", \"{port}\"]\nduration = 1\n";
const HOOK_ESCAPED: &str =
    "[[step]]\nsay = \"hook\"\nrun = [\"hook\", \"{{port}}\"]\nduration = 1\n";
const HOOK_PLAIN: &str = "[[step]]\nsay = \"hook\"\nrun = [\"hook\", \"now\"]\nduration = 1\n";

fn outage(steps: &[&str]) -> Result<(), String> {
    let text = format!("examples = [\"x\"]\n{}", steps.join(""));
    load_scenario(&text).map(|_| ()).map_err(|e| e.to_string())
}

const W: &str = "bench/s3/c.toml";

#[test]
fn an_expect_after_the_matching_on_loads() {
    for steps in [
        vec![OFF_POWER, BACK_POWER, BOOT],
        vec![OFF_POWER, CYCLE, BOOT],
        vec![OFF_DATA, BACK_DATA, BOOT],
        vec![OFF_POWER, WATCH, BACK_POWER],
        vec![OFF_POWER, OFF_POWER, BACK_POWER, BOOT],
        vec![OFF_POWER, OFF_DATA, BACK_POWER_QUIET, BACK_DATA, BOOT],
        vec![BOOT, OFF_POWER, BACK_POWER, BOOT, OFF_DATA, BACK_DATA, BOOT],
        vec![BOOT, OFF_POWER],
    ] {
        assert_eq!(outage(&steps), Ok(()), "{steps:?}");
    }
}

#[test]
fn an_expect_while_off_is_a_load_error() {
    let cases: [(Vec<&str>, usize, &str); 6] = [
        (vec![OFF_POWER, BOOT], 2, "power"),
        (vec![OFF_DATA, BOOT], 2, "data"),
        (vec![OFF_POWER, BACK_DATA, BOOT], 2, "power"),
        (vec![OFF_DATA, BACK_POWER, BOOT], 2, "data"),
        (vec![OFF_POWER, WATCH, BOOT], 3, "power"),
        (
            vec![OFF_POWER, OFF_DATA, BACK_POWER, BACK_DATA, BOOT],
            3,
            "data",
        ),
    ];
    for (steps, n, key) in cases {
        assert_eq!(
            outage(&steps),
            Err(format!(
                "{W} step {n}: 'expect' after {key} = \"off\" and before its \"on\" step"
            )),
            "{steps:?}"
        );
    }
}

#[test]
fn the_unattended_run_that_drops_the_on_partner_is_a_load_error() {
    // the plain run loads; the unattended run drops the attended "on" step and keeps the expect
    assert_eq!(outage(&[OFF_POWER, ATTENDED_BACK, ATTENDED_BOOT]), Ok(()));
    assert_eq!(
        outage(&[OFF_POWER, ATTENDED_BACK, BOOT]),
        Err(format!(
            "{W} step 3: 'expect' after power = \"off\" and before its \"on\" step (unattended run)"
        ))
    );
    // the attended run drops the unattended "on" step and keeps the attended expect
    assert_eq!(
        outage(&[ATTENDED_OFF, BACK_POWER, ATTENDED_BOOT]),
        Err(format!(
            "{W} step 3: 'expect' after power = \"off\" and before its \"on\" step (attended run)"
        ))
    );
}

#[test]
fn a_port_placeholder_while_the_board_is_cut_is_a_load_error() {
    for (action, key, steps) in [
        (HOOK_PORT, "power", vec![OFF_POWER, "A", BACK_POWER_QUIET]),
        (PROBE_PORT, "power", vec![OFF_POWER, "A", BACK_POWER_QUIET]),
        (HOOK_PORT, "data", vec![OFF_DATA, "A", BACK_DATA]),
        (
            PROBE_PORT,
            "power",
            vec![OFF_POWER, WATCH, "A", BACK_POWER_QUIET],
        ),
    ] {
        let n = steps.iter().position(|s| *s == "A").expect("action") + 1;
        let steps: Vec<&str> = steps
            .iter()
            .map(|s| if *s == "A" { action } else { s })
            .collect();
        assert_eq!(
            outage(&steps),
            Err(format!(
                "{W} step {n}: `{{port}}` while the board's {key} is cut; the board has no port then"
            ))
        );
    }
}

#[test]
fn a_port_placeholder_in_one_mode_only_names_the_mode() {
    assert_eq!(
        outage(&[OFF_POWER, ATTENDED_BACK, HOOK_PORT]),
        Err(format!(
            "{W} step 3: `{{port}}` while the board's power is cut; the board has no port then (unattended run)"
        ))
    );
}

#[test]
fn commands_without_a_port_field_or_outside_the_cut_load() {
    assert_eq!(outage(&[OFF_POWER, HOOK_PLAIN, BACK_POWER_QUIET]), Ok(()));
    assert_eq!(outage(&[OFF_POWER, HOOK_ESCAPED, BACK_POWER_QUIET]), Ok(()));
    for steps in [
        [OFF_POWER, BACK_POWER_QUIET, HOOK_PORT],
        [HOOK_PORT, OFF_POWER, BACK_POWER_QUIET],
        [OFF_POWER, CYCLE, PROBE_PORT],
    ] {
        assert_eq!(outage(&steps), Ok(()), "{steps:?}");
    }
}

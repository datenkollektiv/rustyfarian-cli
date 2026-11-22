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

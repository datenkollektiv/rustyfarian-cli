//! `[commands]` in bench.toml, file-level failures, and the per-board command accessors.

use super::common::*;

fn bench_with(build: &str, flash: &str) -> String {
    BENCH
        .replace(
            r#"build = ["just", "build-example", "{example}"]"#,
            &format!("build = {build}"),
        )
        .replace(
            r#"flash = ["just", "flash", "{example}", "{port}"]"#,
            &format!("flash = {flash}"),
        )
}

#[test]
fn loads_commands_boards_and_scenarios() {
    let repo = Repo::new(&[("bench.toml", BENCH), ("s3/b3f.toml", B3F)]);
    let cfg = repo.load().expect("loads");
    assert_eq!(cfg.build, ["just", "build-example", "{example}"]);
    assert_eq!(cfg.flash, ["just", "flash", "{example}", "{port}"]);
    assert_eq!(cfg.scenarios.len(), 1);
    let s = &cfg.scenarios[0];
    assert_eq!(s.name, "b3f");
    assert_eq!(s.board.chip, "esp32s3");
    assert_eq!(s.examples, ["hal_s3_b3f", "idf_s3_b3f"]);
    assert_eq!(s.steps[0].expect, ["ready"]);
}

#[test]
fn a_missing_bench_toml_names_the_path() {
    let repo = Repo::new(&[]);
    let e = repo.load().unwrap_err().to_string();
    has(&e, &["bench.toml", "not found"]);
}

#[test]
fn malformed_toml_is_a_config_error_naming_the_file() {
    let repo = Repo::new(&[("bench.toml", "[commands\n")]);
    has(&repo.load().unwrap_err().to_string(), &["bench.toml"]);
    let e = fails("examples = [\n");
    has(&e, &["c.toml"]);
}

#[test]
fn unreadable_toml_is_a_config_error() {
    let repo = Repo::new(&[
        ("bench.toml", BENCH),
        ("s3/c.toml", &scenario(&[r#"expect = "a""#])),
    ]);
    repo.put_bytes("s3/c.toml", b"\xff\xfe\x00bad");
    let e = repo.load().unwrap_err().to_string();
    has(&e, &["c.toml"]);
}

#[test]
fn a_missing_command_names_the_file_and_the_key() {
    let repo = Repo::new(&[("bench.toml", "[commands]\nflash = [\"f\"]\n")]);
    has(
        &repo.load().unwrap_err().to_string(),
        &["bench.toml", "missing commands.build"],
    );
    let repo = Repo::new(&[("bench.toml", "[commands]\nbuild = [\"b\"]\n")]);
    has(
        &repo.load().unwrap_err().to_string(),
        &["missing commands.flash"],
    );
    let repo = Repo::new(&[("bench.toml", "")]);
    has(
        &repo.load().unwrap_err().to_string(),
        &["missing commands.build"],
    );
}

#[test]
fn commands_must_be_a_table() {
    let repo = Repo::new(&[("bench.toml", "commands = 5\n")]);
    has(
        &repo.load().unwrap_err().to_string(),
        &["'commands' must be a table"],
    );
}

#[test]
fn command_placeholders_are_validated_at_load() {
    let cases = [
        (
            r#"["just", "{board}"]"#,
            r#"["f", "{example}"]"#,
            "commands.build",
        ),
        (
            r#"["just", "{port}"]"#,
            r#"["f", "{example}"]"#,
            "commands.build",
        ),
        (r#"["just", "{example"]"#, r#"["f"]"#, "commands.build"),
        (r#"["just", "{0}"]"#, r#"["f"]"#, "commands.build"),
        ("[]", r#"["f"]"#, "commands.build"),
        (r#"["b"]"#, r#"["f", "{chip}"]"#, "commands.flash"),
        (r#"["b"]"#, "[]", "commands.flash"),
    ];
    for (build, flash, field) in cases {
        let e = fails_with(&bench_with(build, flash), &scenario(&[r#"expect = "a""#]));
        has(&e, &[field]);
    }
}

#[test]
fn a_command_must_be_a_string_or_a_list_of_strings() {
    let e = fails_with(
        &bench_with("[1]", r#"["f"]"#),
        &scenario(&[r#"expect = "a""#]),
    );
    has(
        &e,
        &["commands.build: expected a string or a list of strings"],
    );
    // a bare string is one word
    let cfg = load_scenario_with(
        &scenario(&[r#"expect = "a""#]),
        &bench_with(r#""b""#, r#"["f"]"#),
    )
    .expect("loads");
    assert_eq!(cfg.build, ["b"]);
}

#[test]
fn an_image_command_is_optional_and_defaults_to_empty() {
    let cfg = ok(&scenario(&[r#"expect = "a""#]));
    let board = &cfg.boards["s3"];
    assert!(cfg.image.is_empty());
    assert!(board.image.is_empty());
    assert!(cfg.image_for(board).is_empty());
}

#[test]
fn the_global_image_command_is_read_and_a_board_one_overrides_it() {
    let glob = BENCH.replace(
        "[boards.s3]",
        "image = [\"just\", \"image\", \"{example}\", \"{image}\"]\n\n[boards.s3]",
    );
    let text = scenario(&[r#"expect = "a""#]);
    let cfg = load_scenario_with(&text, &glob).expect("loads");
    assert_eq!(cfg.image, ["just", "image", "{example}", "{image}"]);
    assert_eq!(cfg.image_for(&cfg.boards["s3"]), cfg.image.as_slice());

    let over = format!("{glob}image = [\"just\", \"image-s3\", \"{{image}}\"]\n");
    let cfg = load_scenario_with(&text, &over).expect("loads");
    assert_eq!(cfg.boards["s3"].image, ["just", "image-s3", "{image}"]);
    assert_eq!(
        cfg.image_for(&cfg.boards["s3"]),
        ["just", "image-s3", "{image}"]
    );
}

#[test]
fn global_image_placeholders_are_validated_at_load() {
    for line in [
        r#"image = ["just", "{port}"]"#,
        r#"image = ["just", "{chip}"]"#,
        r#"image = ["just", "{image"]"#,
        "image = []",
    ] {
        let bench = BENCH.replace("[boards.s3]", &format!("{line}\n\n[boards.s3]"));
        let e = fails_with(&bench, &scenario(&[r#"expect = "a""#]));
        has(&e, &["commands.image"]);
    }
}

#[test]
fn board_commands_override_the_global_ones() {
    let bench =
        format!("{BENCH}build = [\"just\", \"build-avr-bin\", \"{{example}}\"]\ndetect = false\n");
    let repo = Repo::new(&[("bench.toml", &bench), ("s3/b3f.toml", B3F)]);
    let cfg = repo.load().expect("loads");
    let board = &cfg.boards["s3"];
    assert_eq!(board.build, ["just", "build-avr-bin", "{example}"]);
    assert!(board.flash.is_empty());
    assert!(!board.detect);
    assert_eq!(cfg.build_for(board), ["just", "build-avr-bin", "{example}"]);
    assert_eq!(cfg.flash_for(board), cfg.flash.as_slice());
    assert_eq!(cfg.board_dir(board), cfg.root.join("s3"));
}

#[test]
fn crlf_and_lone_cr_line_endings_are_normalised_like_python() {
    let text = "examples = [\"x\"]\r\n[[step]]\r\nsay = \"\"\"a\r\nb\"\"\"\r\nexpect = \"\"\"c\r\nd\"\"\"\r\n";
    let cfg = ok(text);
    let step = &cfg.scenarios[0].steps[0];
    assert_eq!(step.say, "a\nb");
    assert_eq!(step.expect, ["c\nd"]);
    let lone = "examples = [\"x\"]\r[[step]]\rsay = \"s\"\rexpect = \"a\"\r";
    ok(lone);
}

#[test]
fn a_utf8_bom_is_rejected_naming_the_file() {
    let repo = Repo::new(&[("bench.toml", BENCH), ("s3/c.toml", "")]);
    let mut bytes = b"\xef\xbb\xbf".to_vec();
    bytes.extend(scenario(&["expect = \"a\""]).as_bytes());
    repo.put_bytes("s3/c.toml", &bytes);
    let e = repo.load().unwrap_err().to_string();
    has(&e, &["c.toml: ", "UTF-8 BOM"]);
}

#[test]
fn a_dot_repo_reads_bench_relative_to_the_working_directory() {
    // the crate root has no bench/ directory
    let e = rustyfarian_cli::bench_config::load(std::path::Path::new("."))
        .unwrap_err()
        .to_string();
    assert_eq!(e, "bench/bench.toml not found");
    let e = rustyfarian_cli::bench_config::load(std::path::Path::new("./"))
        .unwrap_err()
        .to_string();
    assert_eq!(e, "bench/bench.toml not found");
}

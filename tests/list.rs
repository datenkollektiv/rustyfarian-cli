//! `list` against the built binary: stdout and exit codes match the Python client.

use std::fs;
use std::path::PathBuf;

use assert_cmd::cargo_bin_cmd;

fn manifest_dir() -> PathBuf {
    fs::canonicalize(env!("CARGO_MANIFEST_DIR")).expect("manifest dir")
}

fn golden() -> Vec<u8> {
    fs::read(manifest_dir().join("tests/fixtures/power/list.expected")).expect("golden")
}

fn no_escape(bytes: &[u8]) {
    assert!(!bytes.contains(&0x1b), "ANSI escape in piped output");
}

#[test]
fn power_fixture_matches_the_python_golden() {
    let out = cargo_bin_cmd!("rustyfarian-cli")
        .current_dir(manifest_dir())
        .args(["--repo", "tests/fixtures/power", "list"])
        .assert()
        .success()
        .stderr("")
        .get_output()
        .clone();
    assert_eq!(out.stdout, golden());
    no_escape(&out.stdout);
}

#[test]
fn repo_defaults_to_the_current_directory() {
    cargo_bin_cmd!("rustyfarian-cli")
        .current_dir(manifest_dir().join("tests/fixtures/power"))
        .arg("list")
        .assert()
        .success()
        .stderr("")
        .stdout(golden());
}

#[test]
fn missing_bench_toml_is_a_bang_message_on_stdout_exit_2() {
    let expected = format!(
        "! {}/tests/fixtures/nonexistent/bench/bench.toml not found\n",
        manifest_dir().display()
    );
    let out = cargo_bin_cmd!("rustyfarian-cli")
        .current_dir(manifest_dir())
        .args(["--repo", "tests/fixtures/nonexistent", "list"])
        .assert()
        .code(2)
        .stderr("")
        .get_output()
        .clone();
    assert_eq!(String::from_utf8(out.stdout.clone()).unwrap(), expected);
    no_escape(&out.stdout);
}

#[test]
fn invalid_config_shows_the_canonical_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("bench")).expect("mkdir");
    fs::write(
        dir.path().join("bench/bench.toml"),
        "[commands]\nflash = [\"f\"]\n",
    )
    .expect("write");
    let expected = format!(
        "! {}/bench/bench.toml: missing commands.build\n",
        fs::canonicalize(dir.path())
            .expect("canonicalize")
            .display()
    );
    let out = cargo_bin_cmd!("rustyfarian-cli")
        .arg("--repo")
        .arg(dir.path())
        .arg("list")
        .assert()
        .code(2)
        .stderr("")
        .get_output()
        .clone();
    assert_eq!(String::from_utf8(out.stdout.clone()).unwrap(), expected);
    no_escape(&out.stdout);
}

#[test]
fn list_takes_no_arguments_and_repo_goes_before_it() {
    for args in [
        &["list", "extra"][..],
        &["list", "--repo", "x"],
        &["list", "--json"],
    ] {
        cargo_bin_cmd!("rustyfarian-cli")
            .args(args)
            .assert()
            .code(2)
            .stderr(predicates::str::contains("error:"));
    }
}

#[test]
fn hub_steps_in_a_scenario_do_not_stop_list() {
    cargo_bin_cmd!("rustyfarian-cli")
        .current_dir(manifest_dir())
        .args(["--repo", "tests/fixtures/network-hub", "list"])
        .assert()
        .success()
        .stderr("")
        .stdout(predicates::str::contains("c6/hub-current"));
}

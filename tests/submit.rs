//! `submit` up to the upload: flags, the order of the checks and the exit codes. The contract is
//! the Python client's `submit` (`cli.py`, `client.py`); a failed check is `! <message>` on stdout
//! and exit 2, a usage error is exit 2 from the parser.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

mod support;
use support::tls_fake::{Options, Reply, TlsFake};

const BENCH: &str = r#"
[commands]
build = ["sh", "-c", "touch built.marker"]
flash = ["just", "flash", "{example}", "{port}"]
image = ["sh", "-c", "touch image.marker"]

[boards.s3]
chip = "esp32s3"
name = "CrowPanel"
"#;

const BENCH_NO_IMAGE: &str = r#"
[commands]
build = ["sh", "-c", "touch built.marker"]
flash = ["just", "flash", "{example}", "{port}"]

[boards.s3]
chip = "esp32s3"
name = "CrowPanel"
"#;

const PLAIN: &str = "examples = [\"x\"]\n[[step]]\nsay = \"s\"\nexpect = \"ok\"\n";

fn repo(bench: &str, scenarios: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("bench");
    std::fs::create_dir_all(root.join("s3")).expect("mkdir");
    std::fs::write(root.join("bench.toml"), bench).expect("bench.toml");
    for (name, text) in scenarios {
        std::fs::write(root.join("s3").join(format!("{name}.toml")), text).expect("scenario");
    }
    dir
}

/// `submit` in `dir` with no bench variables set; tests add what they need.
fn submit(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("rustyfarian-cli").expect("binary");
    cmd.env_remove("RUSTYFARIAN_BENCH_URL")
        .env_remove("RUSTYFARIAN_BENCH_TOKEN")
        .env_remove("RUSTYFARIAN_BENCH_CA")
        .arg("--repo")
        .arg(dir)
        .arg("submit");
    cmd
}

fn image(dir: &Path) -> PathBuf {
    let path = dir.join("image.bin");
    std::fs::write(&path, b"\x01\x02").expect("image");
    path
}

#[test]
fn no_bench_url_is_a_usage_error() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .args(["s3", "x"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "--bench URL is required, or set $RUSTYFARIAN_BENCH_URL",
        ));
}

#[test]
fn an_empty_url_variable_counts_as_unset() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .env("RUSTYFARIAN_BENCH_URL", "")
        .args(["s3", "x"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--bench URL is required"));
}

#[test]
fn an_empty_bench_flag_is_a_bad_url_not_unset() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .env("RUSTYFARIAN_BENCH_URL", "http://127.0.0.1:1")
        .args(["s3", "x", "--bench", ""])
        .assert()
        .code(2)
        .stdout("! --bench '': expected an http:// or https:// URL\n");
}

#[test]
fn the_flag_wins_over_the_variable() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .env("RUSTYFARIAN_BENCH_URL", "http://127.0.0.1:1")
        .args(["s3", "x", "--bench", "ftp://flag.example"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("--bench 'ftp://flag.example'"));
}

#[test]
fn the_url_variable_alone_is_enough() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .env("RUSTYFARIAN_BENCH_URL", "bench.lan")
        .args(["s3", "x"])
        .assert()
        .code(2)
        .stdout("! --bench 'bench.lan': expected an http:// or https:// URL\n");
}

#[test]
fn a_token_with_a_newline_is_refused_without_echoing_it() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .env("RUSTYFARIAN_BENCH_TOKEN", "sekrit-value\r\n")
        .args(["s3", "x", "--bench", "http://127.0.0.1:1"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains(
            "$RUSTYFARIAN_BENCH_TOKEN: expected printable ASCII",
        ))
        .stdout(predicate::str::contains("sekrit-value").not());
}

#[test]
fn a_token_never_goes_over_plain_http_off_loopback() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .env("RUSTYFARIAN_BENCH_TOKEN", "sekrit-value")
        .args(["s3", "x", "--bench", "http://bench.lan:8000"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains(
            "a token travels only over https://",
        ))
        .stdout(predicate::str::contains("sekrit-value").not());
}

#[test]
fn the_url_is_checked_before_the_config_is_read() {
    // No bench/ tree at all: the URL error must still come first.
    let d = tempfile::tempdir().expect("temp dir");
    submit(d.path())
        .args(["s3", "x", "--bench", "nope"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains(
            "expected an http:// or https:// URL",
        ));
}

#[test]
fn a_missing_bench_tree_is_exit_2() {
    let d = tempfile::tempdir().expect("temp dir");
    submit(d.path())
        .args(["s3", "x", "--bench", "http://127.0.0.1:1"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("bench.toml not found"));
}

#[test]
fn an_unknown_example_names_what_was_asked() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .args(["s3", "nope", "--bench", "http://127.0.0.1:1"])
        .assert()
        .code(2)
        .stdout("! no bench scenario for example 'nope' on board 's3'\n");
}

#[test]
fn several_checks_need_check_to_pick_one() {
    let d = repo(BENCH, &[("a", PLAIN), ("b", PLAIN)]);
    submit(d.path())
        .args(["s3", "x", "--bench", "http://127.0.0.1:1"])
        .assert()
        .code(2)
        .stdout("! several checks list example 'x' on board 's3': a, b; pick one with --check\n");
    // --check picks one, so the run goes on to the image source.
    submit(d.path())
        .args(["s3", "x", "--check", "b", "--bench", "http://127.0.0.1:1"])
        .assert()
        .stdout(predicate::str::contains("several checks").not());
}

#[test]
fn a_refused_scenario_exits_2_before_any_build() {
    let hooked = format!("setup = [[\"up\"]]\n{PLAIN}");
    let d = repo(BENCH, &[("c", &hooked)]);
    submit(d.path())
        .args(["s3", "x", "--bench", "http://127.0.0.1:1"])
        .assert()
        .code(2)
        .stdout("! s3/c cannot run remotely: it has setup commands\n");
    assert!(!d.path().join("built.marker").exists(), "the build ran");
    assert!(
        !d.path().join("image.marker").exists(),
        "the image command ran"
    );
}

#[test]
fn every_reason_is_listed_in_one_line() {
    let text = "setup = [[\"up\"]]\nteardown = [[\"down\"]]\nexamples = [\"x\"]\n\
        [[step]]\nsay = \"s\"\nexpect = \"ok\"\nrun = [\"ls\"]\n";
    let d = repo(BENCH, &[("c", text)]);
    submit(d.path())
        .args(["s3", "x", "--bench", "http://127.0.0.1:1"])
        .assert()
        .code(2)
        .stdout(
            "! s3/c cannot run remotely: it has setup commands; it has teardown commands; \
             step 1 runs a host command (run)\n",
        );
}

#[test]
fn a_refusal_comes_before_the_ca_and_the_image_checks() {
    let hooked = format!("setup = [[\"up\"]]\n{PLAIN}");
    let d = repo(BENCH, &[("c", &hooked)]);
    submit(d.path())
        .args([
            "s3",
            "x",
            "--bench",
            "https://bench.lan",
            "--image",
            "/no/such/file",
        ])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("cannot run remotely"));
}

#[test]
fn https_without_a_ca_is_refused_before_the_image_is_read() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .args([
            "s3",
            "x",
            "--bench",
            "https://bench.lan",
            "--image",
            "/no/such/file",
        ])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("$RUSTYFARIAN_BENCH_CA is not set"))
        .stdout(predicate::str::contains("/no/such/file").not());
    assert!(!d.path().join("built.marker").exists());
}

#[test]
fn a_bad_ca_is_ignored_for_plain_http() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .env("RUSTYFARIAN_BENCH_CA", "/no/such/ca.crt")
        .args([
            "s3",
            "x",
            "--bench",
            "http://127.0.0.1:1",
            "--image",
            "/no/such/file",
        ])
        .assert()
        .code(2)
        .stdout(predicate::str::contains(
            "--image /no/such/file: No such file or directory",
        ));
}

#[test]
fn a_missing_image_file_is_exit_2_and_skips_the_build() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    submit(d.path())
        .args([
            "s3",
            "x",
            "--bench",
            "http://127.0.0.1:1",
            "--image",
            "/no/such/file",
        ])
        .assert()
        .code(2)
        .stdout("! --image /no/such/file: No such file or directory\n");
    assert!(!d.path().join("built.marker").exists());
}

#[test]
fn no_image_source_names_both_options() {
    let d = repo(BENCH_NO_IMAGE, &[("c", PLAIN)]);
    submit(d.path())
        .args(["s3", "x", "--bench", "http://127.0.0.1:1"])
        .assert()
        .code(2)
        .stdout(
            "! board s3 has no image: pass --image PATH or define an `image` command in bench.toml\n",
        );
}

#[test]
fn a_valid_request_reaches_the_upload() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let img = image(d.path());
    submit(d.path())
        .args(["s3", "x", "--bench", "http://127.0.0.1:1", "--image"])
        .arg(&img)
        .assert()
        .code(2)
        .stdout(predicate::str::contains(UNREACHABLE));
}

#[test]
fn board_and_example_are_required_and_the_help_corrects_no_build() {
    Command::cargo_bin("rustyfarian-cli")
        .expect("binary")
        .args(["submit", "s3"])
        .assert()
        .code(2);
    Command::cargo_bin("rustyfarian-cli")
        .expect("binary")
        .args(["submit", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("<BOARD>"))
        .stdout(predicate::str::contains("<EXAMPLE>"))
        .stdout(predicate::str::contains("--bench <URL>"))
        .stdout(predicate::str::contains("--check <CHECK>"))
        .stdout(predicate::str::contains("--image <PATH>"))
        .stdout(predicate::str::contains("--wait"))
        .stdout(predicate::str::contains(
            "Skip the build; the `image` command still runs",
        ));
}

// ---- building the image: `build`, then `image` to a temp path ----

/// A config whose `build` and `image` are the given TOML arrays (literal strings, so no escapes).
fn bench_cmds(build: &str, image: &str) -> String {
    format!(
        "[commands]\nbuild = {build}\nflash = [\"just\", \"flash\", \"{{example}}\", \"{{port}}\"]\n\
         image = {image}\n\n[boards.s3]\nchip = \"esp32s3\"\nname = \"CrowPanel\"\n"
    )
}

/// An image command that writes two bytes to `{image}`.
const WRITES_IMAGE: &str = r#"['sh', '-c', 'printf img > "$0"', '{image}']"#;
const TOUCH_BUILD: &str = r#"['sh', '-c', 'touch built.marker']"#;

/// `submit s3 x` against a loopback URL that nothing listens on: it never gets past the build.
fn build_run(dir: &Path) -> Command {
    let mut cmd = submit(dir);
    cmd.args(["s3", "x", "--bench", "http://127.0.0.1:1"]);
    cmd
}

/// Port 1 refuses the connection: the run got as far as the upload.
const UNREACHABLE: &str = "http://127.0.0.1:1/jobs: ";

#[test]
fn build_then_image_run_in_the_repo_and_reach_the_upload() {
    let d = repo(&bench_cmds(TOUCH_BUILD, WRITES_IMAGE), &[("c", PLAIN)]);
    build_run(d.path())
        .assert()
        .code(2)
        .stdout(predicate::str::contains(
            "\u{2022} $ sh -c touch built.marker",
        ))
        .stdout(predicate::str::contains(
            "\u{2022} $ sh -c printf img > \"$0\" ",
        ))
        .stdout(predicate::str::contains(UNREACHABLE));
    assert!(
        d.path().join("built.marker").exists(),
        "build ran in the repo"
    );
}

#[test]
fn placeholders_are_filled_and_the_temp_dir_is_removed() {
    let build = r#"['sh', '-c', 'printf %s "$0" > example.seen', '{example}']"#;
    let image = r#"['sh', '-c', 'printf %s "$0" > image.path; printf img > "$0"', '{image}']"#;
    let d = repo(&bench_cmds(build, image), &[("c", PLAIN)]);
    build_run(d.path())
        .assert()
        .code(2)
        .stdout(predicate::str::contains(UNREACHABLE));
    assert_eq!(
        std::fs::read_to_string(d.path().join("example.seen")).expect("seen"),
        "x"
    );
    let path = std::fs::read_to_string(d.path().join("image.path")).expect("path");
    assert!(path.contains("rustyfarian-bench-"), "{path}");
    assert!(path.ends_with("/image.bin"), "{path}");
    assert!(
        !Path::new(&path).exists(),
        "the temp file is deleted: {path}"
    );
    assert!(
        !Path::new(&path).parent().expect("dir").exists(),
        "the temp dir is deleted: {path}"
    );
}

#[test]
fn a_failed_build_is_exit_1_and_the_image_command_never_runs() {
    let build = r#"['sh', '-c', 'exit 3']"#;
    let image = r#"['sh', '-c', 'touch image.marker']"#;
    let d = repo(&bench_cmds(build, image), &[("c", PLAIN)]);
    build_run(d.path())
        .assert()
        .code(1)
        .stdout(predicate::str::ends_with("! build failed\n"));
    assert!(!d.path().join("image.marker").exists());
}

#[test]
fn a_failed_image_command_is_exit_1() {
    let d = repo(
        &bench_cmds(TOUCH_BUILD, r#"['sh', '-c', 'exit 4']"#),
        &[("c", PLAIN)],
    );
    build_run(d.path())
        .assert()
        .code(1)
        .stdout(predicate::str::ends_with("! the image command failed\n"));
}

#[test]
fn an_image_command_that_writes_nothing_is_exit_1() {
    let d = repo(
        &bench_cmds(TOUCH_BUILD, r#"['sh', '-c', 'true']"#),
        &[("c", PLAIN)],
    );
    build_run(d.path())
        .assert()
        .code(1)
        .stdout(predicate::str::contains(
            "! the image command wrote no file at ",
        ));
}

#[test]
fn a_tool_that_cannot_start_is_exit_2() {
    let d = repo(
        &bench_cmds("['no-such-tool-for-this-test']", WRITES_IMAGE),
        &[("c", PLAIN)],
    );
    build_run(d.path())
        .assert()
        .code(2)
        .stdout(predicate::str::ends_with(
            "! cannot run 'no-such-tool-for-this-test' (No such file or directory)\n",
        ));
}

#[test]
fn a_missing_espflash_gets_the_install_hint() {
    let d = repo(
        &bench_cmds("['/usr/bin/true']", "['espflash', 'save-image']"),
        &[("c", PLAIN)],
    );
    build_run(d.path())
        .env("PATH", "/nonexistent-dir-for-this-test")
        .assert()
        .code(2)
        .stdout(predicate::str::contains(
            "; install it with `cargo install espflash`",
        ));
}

#[test]
fn a_child_killed_by_sigint_is_an_abort_not_a_failed_build() {
    let d = repo(
        &bench_cmds(r#"['sh', '-c', 'kill -INT $$']"#, WRITES_IMAGE),
        &[("c", PLAIN)],
    );
    build_run(d.path())
        .assert()
        .code(130)
        .stdout(predicate::str::ends_with("! aborted\n"));
}

#[test]
fn no_build_skips_only_the_build() {
    let image = r#"['sh', '-c', 'touch image.marker; printf img > "$0"', '{image}']"#;
    let d = repo(&bench_cmds(TOUCH_BUILD, image), &[("c", PLAIN)]);
    build_run(d.path())
        .arg("--no-build")
        .assert()
        .code(2)
        .stdout(predicate::str::contains(UNREACHABLE));
    assert!(!d.path().join("built.marker").exists(), "no build");
    assert!(
        d.path().join("image.marker").exists(),
        "the image command ran"
    );
}

#[test]
fn image_skips_both_steps() {
    let d = repo(
        &bench_cmds(TOUCH_BUILD, r#"['sh', '-c', 'touch image.marker']"#),
        &[("c", PLAIN)],
    );
    let img = image(d.path());
    build_run(d.path())
        .arg("--image")
        .arg(&img)
        .assert()
        .code(2)
        .stdout(predicate::str::contains(UNREACHABLE));
    assert!(!d.path().join("built.marker").exists());
    assert!(!d.path().join("image.marker").exists());
}

#[test]
fn the_children_do_not_see_the_bench_token() {
    let build = r#"['sh', '-c', 'env | grep -c RUSTYFARIAN_BENCH_TOKEN > token.seen; true']"#;
    let d = repo(&bench_cmds(build, WRITES_IMAGE), &[("c", PLAIN)]);
    build_run(d.path())
        .env("RUSTYFARIAN_BENCH_TOKEN", "tok-for-this-test")
        .assert()
        .code(2)
        .stdout(predicate::str::contains("tok-for-this-test").not())
        .stderr(predicate::str::contains("tok-for-this-test").not());
    assert_eq!(
        std::fs::read_to_string(d.path().join("token.seen")).expect("seen"),
        "0\n"
    );
}

// ---- upload, wait, verdicts and Ctrl-C, against the in-process fake `serve` ----

const TOKEN: &str = "tok-0123456789-abcdefghijklmnopqrstuvwxyz";

fn plain() -> Options {
    Options {
        plain_http: true,
        ..Options::default()
    }
}

fn poll(log: &str, offset: u64, status: &str, verdict: &str, detail: &str) -> String {
    // `verdict` is raw JSON (`"pass"` or `null`); the text fields are escaped as JSON, not Rust.
    let verdict: serde_json::Value = serde_json::from_str(verdict).expect("verdict json");
    serde_json::json!({
        "log": log,
        "offset": offset,
        "job": {"status": status, "verdict": verdict, "detail": detail},
    })
    .to_string()
}

fn done(verdict: &str) -> String {
    poll("hello\n", 6, "done", verdict, "why")
}

/// A fake `serve`: `POST /jobs` answers `post`; the n-th `GET` answers `polls[n]` (the last one
/// from then on).
fn jobs_fake(options: Options, post: &'static str, polls: Vec<String>) -> TlsFake {
    let n = AtomicUsize::new(0);
    TlsFake::with(options, move |req| {
        if req.method == "POST" {
            return Reply::ok(post);
        }
        let i = n.fetch_add(1, Ordering::SeqCst).min(polls.len() - 1);
        Reply::ok(&polls[i])
    })
}

const JOB: &str = r#"{"id":"job-1"}"#;

/// `submit s3 x --wait --image <img>` against `fake`, with its CA for https.
fn wait_cmd(dir: &Path, fake: &TlsFake) -> Command {
    let img = image(dir);
    let mut c = submit(dir);
    c.args(["s3", "x", "--bench", &fake.url(), "--wait", "--image"])
        .arg(&img)
        .env("RUSTYFARIAN_BENCH_CA", fake.root_cert_path());
    c
}

fn targets(fake: &TlsFake) -> Vec<String> {
    fake.requests()
        .iter()
        .map(|r| format!("{} {}", r.method, r.target))
        .collect()
}

#[test]
fn each_verdict_maps_to_its_exit_code_and_prints_its_line() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    for (verdict, code, line) in [
        (r#""pass""#, 0, "\u{2022} pass: why\n"),
        (r#""unverified""#, 3, "\u{2022} unverified: why\n"),
        (r#""incomplete""#, 3, "\u{2022} incomplete: why\n"),
        (r#""fail""#, 1, "\u{2022} fail: why\n"),
        (r#""error""#, 1, "\u{2022} error: why\n"),
        ("null", 1, "\u{2022} None: why\n"),
    ] {
        let fake = jobs_fake(plain(), JOB, vec![done(verdict)]);
        wait_cmd(d.path(), &fake)
            .assert()
            .code(code)
            .stdout(format!("\u{2022} submitted job job-1\nhello\n\n{line}"));
        assert_eq!(targets(&fake).len(), 2, "one POST and one GET: {verdict}");
    }
}

#[test]
fn an_empty_detail_prints_the_bare_verdict() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = jobs_fake(plain(), JOB, vec![poll("", 0, "done", r#""pass""#, "")]);
    wait_cmd(d.path(), &fake)
        .assert()
        .success()
        .stdout("\u{2022} submitted job job-1\n\n\u{2022} pass\n");
}

#[test]
fn the_offset_advances_and_the_log_is_streamed_without_colour_and_with_other_escapes_as_question_marks()
 {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = jobs_fake(
        plain(),
        JOB,
        vec![
            poll("ab\x1b[0mc\x1bX\x1b[3", 3, "running", "null", ""),
            poll("2mdef\n", 7, "done", r#""pass""#, ""),
        ],
    );
    wait_cmd(d.path(), &fake)
        .assert()
        .success()
        .stdout("\u{2022} submitted job job-1\nabc?Xdef\n\n\u{2022} pass\n");
    assert_eq!(
        targets(&fake),
        [
            "POST /jobs",
            "GET /jobs/job-1?offset=0",
            "GET /jobs/job-1?offset=3"
        ]
    );
}

#[test]
fn the_job_id_is_percent_encoded_and_a_number_is_accepted() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = jobs_fake(plain(), r#"{"id":"a b/c?d"}"#, vec![done(r#""pass""#)]);
    wait_cmd(d.path(), &fake).assert().success();
    assert_eq!(targets(&fake)[1], "GET /jobs/a%20b%2Fc%3Fd?offset=0");

    let fake = jobs_fake(plain(), r#"{"id":7}"#, vec![done(r#""pass""#)]);
    wait_cmd(d.path(), &fake)
        .assert()
        .success()
        .stdout(predicate::str::starts_with("\u{2022} submitted job 7\n"));
    assert_eq!(targets(&fake)[1], "GET /jobs/7?offset=0");
}

#[test]
fn without_wait_one_request_is_sent_and_the_exit_is_0() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = jobs_fake(plain(), JOB, vec![done(r#""fail""#)]);
    let img = image(d.path());
    submit(d.path())
        .args(["s3", "x", "--bench", &fake.url(), "--image"])
        .arg(&img)
        .assert()
        .success()
        .stdout("\u{2022} submitted job job-1\n");
    assert_eq!(targets(&fake), ["POST /jobs"]);
}

#[test]
fn a_server_that_dies_mid_wait_is_exit_2_naming_the_url() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = TlsFake::with(plain(), |req| {
        if req.method == "POST" {
            Reply::ok(JOB)
        } else {
            Reply::Drop
        }
    });
    wait_cmd(d.path(), &fake)
        .assert()
        .code(2)
        .stdout(predicate::str::contains(format!(
            "! {}/jobs/job-1?offset=0: ",
            fake.url()
        )));
}

#[test]
fn a_4xx_on_the_post_is_exit_2_with_the_server_detail() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = TlsFake::with(plain(), |_| Reply::status(401, r#"{"detail":"no way"}"#));
    wait_cmd(d.path(), &fake).assert().code(2).stdout(format!(
        "! {}/jobs: 401 no way; set $RUSTYFARIAN_BENCH_TOKEN to a token the bench knows\n",
        fake.url()
    ));
    assert_eq!(targets(&fake), ["POST /jobs"]);
}

#[test]
fn a_reply_missing_a_key_is_an_unexpected_reply_exit_2() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = jobs_fake(plain(), r#"{"nope":1}"#, vec![done(r#""pass""#)]);
    wait_cmd(d.path(), &fake)
        .assert()
        .code(2)
        .stdout(format!("! {}/jobs: unexpected reply\n", fake.url()));

    let fake = jobs_fake(plain(), JOB, vec![r#"{"log":"x"}"#.to_string()]);
    wait_cmd(d.path(), &fake)
        .assert()
        .code(2)
        .stdout(predicate::str::ends_with(format!(
            "! {}/jobs/job-1?offset=0: unexpected reply\n",
            fake.url()
        )));
}

#[test]
fn an_unreachable_host_is_exit_2() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let img = image(d.path());
    submit(d.path())
        .args([
            "s3",
            "x",
            "--bench",
            "http://127.0.0.1:1",
            "--wait",
            "--image",
        ])
        .arg(&img)
        .assert()
        .code(2)
        .stdout(predicate::str::starts_with("! http://127.0.0.1:1/jobs: "));
}

#[test]
fn a_full_https_run_with_a_token_and_a_ca() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = jobs_fake(
        Options::default(),
        JOB,
        vec![
            poll("one\n", 4, "running", "null", ""),
            poll("two\n", 8, "done", r#""pass""#, ""),
        ],
    );
    wait_cmd(d.path(), &fake)
        .env("RUSTYFARIAN_BENCH_TOKEN", TOKEN)
        .assert()
        .success()
        .stdout("\u{2022} submitted job job-1\none\ntwo\n\n\u{2022} pass\n")
        .stdout(predicate::str::contains(TOKEN).not())
        .stderr(predicate::str::contains(TOKEN).not());
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    for r in &reqs {
        assert_eq!(
            r.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    for h in fake.handshakes() {
        assert_eq!(h.version, Some(rustls::ProtocolVersion::TLSv1_3));
    }
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).expect("json body");
    assert_eq!(body["check"], "c");
    assert_eq!(body["example"], "x");
    assert_eq!(body["board"]["key"], "s3");
    assert_eq!(body["image"], "AQI=");
}

#[test]
fn https_with_the_wrong_ca_is_exit_2_with_the_ca_hint() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let server = jobs_fake(Options::default(), JOB, vec![done(r#""pass""#)]);
    let other = jobs_fake(Options::default(), JOB, vec![done(r#""pass""#)]);
    let img = image(d.path());
    submit(d.path())
        .args(["s3", "x", "--bench", &server.url(), "--image"])
        .arg(&img)
        .env("RUSTYFARIAN_BENCH_CA", other.root_cert_path())
        .assert()
        .code(2)
        .stdout(predicate::str::contains(
            "point $RUSTYFARIAN_BENCH_CA at the CA that signed the bench's certificate",
        ));
    assert!(server.requests().is_empty(), "no request without trust");
}

// ---- Ctrl-C: spawned processes signalled for real ----

fn spawn(mut cmd: std::process::Command) -> std::process::Child {
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn")
}

/// A std command for the binary with no bench variables, in the same shape as `submit()`.
fn raw_submit(dir: &Path, args: &[&str]) -> std::process::Command {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_rustyfarian-cli"));
    c.env_remove("RUSTYFARIAN_BENCH_URL")
        .env_remove("RUSTYFARIAN_BENCH_TOKEN")
        .env_remove("RUSTYFARIAN_BENCH_CA")
        .arg("--repo")
        .arg(dir)
        .arg("submit")
        .args(args);
    c
}

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !ready() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// `kill -INT` to a process, or with `group` to its whole process group.
fn interrupt(pid: u32, group: bool) {
    let target = if group {
        format!("-{pid}")
    } else {
        pid.to_string()
    };
    let status = std::process::Command::new("kill")
        .args(["-INT", "--", &target])
        .status()
        .expect("kill");
    assert!(status.success());
}

/// Wait for `child`; a watchdog kills it if the signal was swallowed, so a bug fails, not hangs.
fn finish(child: std::process::Child) -> (std::process::ExitStatus, String, String) {
    let pid = child.id();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(20));
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status();
    });
    let out = child.wait_with_output().expect("wait");
    drop(watchdog);
    (
        out.status,
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn ctrl_c_during_the_wait_stops_waiting_and_leaves_the_job_running() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let running = poll("tick\n", 5, "running", "null", "");
    let fake = jobs_fake(plain(), JOB, vec![running]);
    let img = image(d.path());
    let mut cmd = raw_submit(
        d.path(),
        &["s3", "x", "--bench", &fake.url(), "--wait", "--image"],
    );
    cmd.arg(&img);
    let child = spawn(cmd);
    until("the first poll", || fake.requests().len() >= 2);
    interrupt(child.id(), false);
    let (status, stdout, _) = finish(child);
    assert_eq!(status.code(), Some(130), "{stdout}");
    assert!(
        stdout.ends_with("\n! stopped waiting; job job-1 keeps running on the bench host\n"),
        "{stdout}"
    );
    // The job is never cancelled and nothing more is asked of the host.
    let seen = fake.requests().len();
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(fake.requests().len(), seen);
    assert!(fake.requests().iter().all(|r| r.method != "DELETE"));
}

#[test]
fn ctrl_c_during_the_upload_aborts() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let fake = TlsFake::with(plain(), |_| {
        std::thread::sleep(std::time::Duration::from_secs(2));
        Reply::ok(JOB)
    });
    let img = image(d.path());
    let mut cmd = raw_submit(d.path(), &["s3", "x", "--bench", &fake.url(), "--image"]);
    cmd.arg(&img);
    let child = spawn(cmd);
    until("the upload", || !fake.requests().is_empty());
    interrupt(child.id(), false);
    let (status, stdout, _) = finish(child);
    assert_eq!(status.code(), Some(130), "{stdout}");
    assert_eq!(
        stdout,
        "\n! aborted; the upload may already have reached the bench host\n"
    );
}

#[test]
fn ctrl_c_in_the_process_group_during_the_build_aborts() {
    use std::os::unix::process::CommandExt as _;
    let build = r#"['sh', '-c', 'touch started.marker; sleep 30']"#;
    let d = repo(&bench_cmds(build, WRITES_IMAGE), &[("c", PLAIN)]);
    let mut cmd = raw_submit(d.path(), &["s3", "x", "--bench", "http://127.0.0.1:1"]);
    // Its own group, so the signal reaches the binary and its child as a terminal's Ctrl-C does.
    let child = spawn({
        cmd.process_group(0);
        cmd
    });
    until("the build to start", || {
        d.path().join("started.marker").exists()
    });
    interrupt(child.id(), true);
    let (status, stdout, _) = finish(child);
    assert_eq!(status.code(), Some(130), "{stdout}");
    assert!(stdout.ends_with("\n! aborted\n"), "{stdout}");
}

#[test]
fn another_command_still_dies_of_sigint() {
    use std::os::unix::process::ExitStatusExt as _;
    let server = TlsFake::with(Options::default(), |_| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        Reply::ok("")
    });
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_rustyfarian-cli"));
    cmd.args(["fleet", "devices", "--mgmt-url", &server.url()])
        .env("FLEET_MGMT_USER", "tester")
        .env("FLEET_MGMT_PASSWORD", "pw-secret-0123456789")
        .env("FLEET_ROOT_CERT", server.root_cert_path());
    let child = spawn(cmd);
    until("the request", || !server.requests().is_empty());
    interrupt(child.id(), false);
    let (status, _, _) = finish(child);
    assert_eq!(status.signal(), Some(2), "{status:?}");
}

#[test]
fn a_reader_that_leaves_ends_the_log_quietly() {
    let d = repo(BENCH, &[("c", PLAIN)]);
    let big = "x".repeat(1 << 20);
    let fake = jobs_fake(
        plain(),
        JOB,
        vec![poll(&big, 1 << 20, "done", r#""pass""#, "")],
    );
    let img = image(d.path());
    let mut cmd = raw_submit(
        d.path(),
        &["s3", "x", "--bench", &fake.url(), "--wait", "--image"],
    );
    cmd.arg(&img);
    let mut child = spawn(cmd);
    // Close the read end without reading the log.
    drop(child.stdout.take());
    let (status, _, stderr) = finish(child);
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert_eq!(stderr, "");
}

#[test]
fn the_help_lists_the_exit_codes() {
    Command::cargo_bin("rustyfarian-cli")
        .expect("binary")
        .args(["submit", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Exit codes:"))
        .stdout(predicate::str::contains("130  stopped with Ctrl-C"));
}

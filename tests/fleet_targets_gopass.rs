//! `fleet targets create|rotate --gopass <path>` through the real binary: a TLS fake backend and
//! a `#!/bin/sh` fake `gopass` in a tempdir (never the real one), driven by marker files.
//!
//! The fake logs its argv, its environment and its stdin into its own directory, so a test can
//! prove the exact argv, that the token arrived on stdin, and that no credential of this tool
//! reached the child. Stdout is always a pipe here: the flag is what lets a token command run
//! without a terminal.
#![cfg(unix)]
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::process::{Command, Output, Stdio};

mod support;
use support::tls_fake::{Options, Recorded, Reply, TlsFake, shared_root_cert_path};

const BIN: &str = env!("CARGO_BIN_EXE_rustyfarian-cli");
const PASSWORD: &str = "pw-secret-0123456789";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const GP: &str = "fleet/devices/dev-a1";
const RECOVER: &str = "fleet targets rotate dev-a1 --confirm dev-a1 --gopass fleet/devices/dev-a1";

/// The fake gopass: `ls --flat` prints `entries`; `insert -f PATH` stores stdin and env.
const FAKE_GOPASS: &str = r#"#!/bin/sh
d="$(dirname "$0")"
case "$1" in
ls)
  printf '%s\n' "$0" "$@" > "$d/ls-argv.log"
  [ -f "$d/entries" ] && cat "$d/entries"
  [ -f "$d/ls-fails" ] && exit 2
  exit 0
  ;;
insert)
  printf '%s\n' "$0" "$@" > "$d/insert-argv.log"
  cat > "$d/stdin.log"
  env > "$d/env.log"
  echo "gopass-says-hello"
  [ -f "$d/echo-stdin" ] && cat "$d/stdin.log" >&2
  [ -f "$d/sigint" ] && kill -INT "$PPID"
  [ -f "$d/insert-fails" ] && exit 1
  exit 0
  ;;
esac
exit 64
"#;

struct Lab {
    dir: tempfile::TempDir,
}

impl Lab {
    fn new() -> Lab {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("gopass");
        fs::write(&script, FAKE_GOPASS).expect("write fake gopass");
        // Explicit: a tempdir's mode depends on the umask.
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");
        Lab { dir }
    }
    fn script(&self) -> String {
        self.dir.path().join("gopass").display().to_string()
    }
    fn path_var(&self) -> String {
        format!("{}:/bin:/usr/bin", self.dir.path().display())
    }
    fn mark(&self, name: &str, content: &str) {
        fs::write(self.dir.path().join(name), content).expect("marker");
    }
    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.dir.path().join(name)).ok()
    }
    fn lines(&self, name: &str) -> Vec<String> {
        self.read(name)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }
}

fn json(status: u16, body: &str) -> Reply {
    Reply::Answer {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.to_string(),
    }
}

/// No target `dev-a1`; the create answers 201 with `TOKEN`.
fn create_backend() -> TlsFake {
    TlsFake::with(
        Options {
            shared_root: true,
            ..Options::default()
        },
        |rec: &Recorded| match rec.method.as_str() {
            "GET" => Reply::status(404, ""),
            "POST" => json(
                201,
                &format!(r#"[{{"controllerId":"dev-a1","securityToken":"{TOKEN}"}}]"#),
            ),
            _ => Reply::status(405, ""),
        },
    )
}

/// Target `dev-a1` exists in sync; the PUT answers 200.
fn rotate_backend() -> TlsFake {
    TlsFake::with(
        Options {
            shared_root: true,
            ..Options::default()
        },
        |rec: &Recorded| match rec.method.as_str() {
            "GET" => json(200, r#"{"controllerId":"dev-a1","updateStatus":"in_sync"}"#),
            "PUT" => json(200, "{}"),
            _ => Reply::status(405, ""),
        },
    )
}

/// The binary with a full environment: credentials of this tool, other secrets that gopass
/// must never see, and `PATH` set to `path_var`.
fn run(fake: &TlsFake, path_var: &str, args: &[&str]) -> Output {
    let mut c = Command::new(BIN);
    for var in [
        "FLEET_MGMT_URL",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        c.env_remove(var);
    }
    c.env("FLEET_MGMT_USER", "tester")
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .env("FLEET_ROOT_CERT", shared_root_cert_path())
        .env("RUSTYFARIAN_BENCH_TOKEN", "leak-bench-sentinel")
        .env("PORTAL_PSK", "leak-psk-sentinel")
        .env("SOPS_AGE_KEY", "leak-age-sentinel")
        .env("AWS_SECRET_ACCESS_KEY", "leak-aws-sentinel")
        .env("HOME", "/home/gopass-test")
        .env("PATH", path_var)
        .args(["fleet", "targets"])
        .args(args)
        .args(["--mgmt-url", &fake.url()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c.output().expect("run rustyfarian-cli")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn ok_line() -> String {
    format!("ok dev-a1: token in gopass {GP}\n")
}

fn create_args() -> [&'static str; 4] {
    ["create", "dev-a1", "--gopass", GP]
}

#[test]
fn create_stores_the_token_in_gopass_only_and_prints_one_ok_line() {
    let lab = Lab::new();
    let fake = create_backend();
    let out = run(&fake, &lab.path_var(), &create_args());
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), ok_line());
    assert!(!stderr(&out).contains(TOKEN), "{}", stderr(&out));
    assert!(!stderr(&out).contains("shown once"), "{}", stderr(&out));

    // The exact argv: the absolute path, then the fixed words, the path last.
    assert_eq!(
        lab.lines("ls-argv.log"),
        [lab.script().as_str(), "ls", "--flat"]
    );
    assert_eq!(
        lab.lines("insert-argv.log"),
        [lab.script().as_str(), "insert", "-f", GP]
    );
    // The token went to stdin, exactly, and not into the argv.
    assert_eq!(lab.read("stdin.log").as_deref(), Some(TOKEN));
    assert!(
        !lab.read("insert-argv.log")
            .unwrap_or_default()
            .contains(TOKEN)
    );

    // The child's environment is the allow-list: no credential of this tool, no other secret.
    let env = lab.read("env.log").expect("env log");
    for forbidden in [
        "FLEET_",
        "RUSTYFARIAN_",
        "PORTAL_",
        "SOPS_",
        "AWS_",
        "HTTP_PROXY",
    ] {
        assert!(
            !env.lines().any(|l| l.starts_with(forbidden)),
            "{forbidden} reached gopass:\n{env}"
        );
    }
    assert!(
        !env.contains("sentinel") && !env.contains(PASSWORD),
        "{env}"
    );
    assert!(env.lines().any(|l| l.starts_with("PATH=")), "{env}");
    assert!(env.lines().any(|l| l == "HOME=/home/gopass-test"), "{env}");

    let seen = fake.requests();
    assert_eq!(seen.len(), 2, "one GET, one POST");
}

#[test]
fn rotate_stores_the_token_it_sent() {
    let lab = Lab::new();
    lab.mark("entries", &format!("{GP}\n"));
    let fake = rotate_backend();
    let out = run(
        &fake,
        &lab.path_var(),
        &["rotate", "dev-a1", "--confirm", "dev-a1", "--gopass", GP],
    );
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), ok_line());
    let sent: serde_json::Value =
        serde_json::from_slice(&fake.requests()[1].body).expect("put body");
    let tok = sent["securityToken"].as_str().expect("token");
    assert_eq!(lab.read("stdin.log").as_deref(), Some(tok));
    assert!(!stderr(&out).contains(tok), "{}", stderr(&out));
    assert!(!stdout(&out).contains(tok));
}

#[test]
fn a_missing_gopass_is_exit_2_with_no_connection() {
    let empty = tempfile::tempdir().expect("tempdir");
    let fake = create_backend();
    let out = run(&fake, &empty.path().display().to_string(), &create_args());
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("gopass"), "{}", stderr(&out));
    assert!(out.stdout.is_empty());
    assert!(fake.requests().is_empty(), "the command connected");
}

#[test]
fn an_existing_entry_on_create_is_exit_2_with_no_connection() {
    let lab = Lab::new();
    // gopass on some platforms ends its lines with CRLF.
    lab.mark("entries", &format!("fleet/devices/other\r\n{GP}\r\n"));
    let fake = create_backend();
    let out = run(&fake, &lab.path_var(), &create_args());
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains(GP), "{}", stderr(&out));
    assert!(out.stdout.is_empty());
    assert!(fake.requests().is_empty(), "the command connected");
    assert!(
        lab.read("insert-argv.log").is_none(),
        "gopass was asked to insert"
    );
}

#[test]
fn a_failing_gopass_ls_is_exit_2_with_no_connection() {
    let lab = Lab::new();
    lab.mark("ls-fails", "");
    let fake = create_backend();
    let out = run(&fake, &lab.path_var(), &create_args());
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(fake.requests().is_empty(), "the command connected");
}

#[test]
fn a_path_that_does_not_end_in_the_id_is_exit_2_before_gopass_is_asked() {
    let lab = Lab::new();
    let fake = create_backend();
    let out = run(
        &fake,
        &lab.path_var(),
        &["create", "dev-a1", "--gopass", "fleet/devices/dev-a2"],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(fake.requests().is_empty(), "the command connected");
    assert!(lab.read("ls-argv.log").is_none(), "gopass was asked");
}

#[test]
fn a_failed_insert_after_the_server_issued_the_token_is_exit_5_with_the_recovery() {
    let lab = Lab::new();
    lab.mark("insert-fails", "");
    let fake = create_backend();
    let out = run(&fake, &lab.path_var(), &create_args());
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
    assert!(stderr(&out).contains(RECOVER), "{}", stderr(&out));
    assert!(!stderr(&out).contains(TOKEN), "{}", stderr(&out));
    assert!(out.stdout.is_empty(), "{}", stdout(&out));
    assert_eq!(
        fake.requests()
            .iter()
            .filter(|r| r.method == "POST")
            .count(),
        1
    );
}

#[test]
fn what_gopass_echoes_of_the_token_never_reaches_our_stderr() {
    let lab = Lab::new();
    lab.mark("echo-stdin", "");
    let fake = create_backend();
    let out = run(&fake, &lab.path_var(), &create_args());
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(!stderr(&out).contains(TOKEN), "{}", stderr(&out));
    assert!(!stdout(&out).contains(TOKEN));
    // The rest of what gopass says is forwarded, to stderr and not to stdout.
    assert!(
        stderr(&out).contains("gopass-says-hello"),
        "{}",
        stderr(&out)
    );
    assert_eq!(stdout(&out), ok_line());
}

#[test]
fn a_ctrl_c_that_gopass_survives_is_still_a_success() {
    let lab = Lab::new();
    lab.mark("sigint", "");
    let fake = create_backend();
    let out = run(&fake, &lab.path_var(), &create_args());
    assert_eq!(
        out.status.code(),
        Some(0),
        "killed by a signal? {:?} {}",
        out.status,
        stderr(&out)
    );
    assert_eq!(stdout(&out), ok_line());
}

#[test]
fn without_the_flag_a_pipe_is_still_refused_and_gopass_is_never_run() {
    let lab = Lab::new();
    let fake = create_backend();
    let out = run(&fake, &lab.path_var(), &["create", "dev-a1"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("terminal"), "{}", stderr(&out));
    assert!(out.stdout.is_empty());
    assert!(fake.requests().is_empty(), "the command connected");
    assert!(lab.read("ls-argv.log").is_none());
}

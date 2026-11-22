//! The real binary with stdout piped: a token command is refused before it opens a connection,
//! so a pipe or a redirect can never receive a token (binding contract 5).
//!
//! The environment is complete (URL, credentials, a loadable root), so the only thing that can
//! keep the command from connecting is the terminal check itself.
#![cfg(unix)]
#![allow(dead_code)]

use std::net::TcpListener;
use std::process::{Command, Stdio};

mod support;
use support::tls_fake::shared_root_cert_path;

const BIN: &str = env!("CARGO_BIN_EXE_rustyfarian-cli");
const PASSWORD: &str = "pw-secret-0123456789";

fn base() -> Command {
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
        .stdin(Stdio::null());
    c
}

fn refused_without_a_connection(args: &[&str]) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let url = format!("https://{}", listener.local_addr().expect("address"));
    let out = base()
        .args(["fleet", "targets"])
        .args(args)
        .args(["--mgmt-url", &url])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run rustyfarian-cli");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{args:?}: {stderr}");
    assert!(out.stdout.is_empty(), "{args:?}");
    assert!(stderr.contains("terminal"), "{args:?}: {stderr}");
    assert!(!stderr.contains(PASSWORD), "{args:?}: {stderr}");
    // A connection waits in the listener's backlog even if nobody accepts it.
    let accepted = listener.accept();
    assert!(
        matches!(&accepted, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "{args:?}: the command connected"
    );
}

#[test]
fn create_with_piped_stdout_is_refused_with_no_connection() {
    refused_without_a_connection(&["create", "dev-a1"]);
}

#[test]
fn rotate_with_piped_stdout_is_refused_with_no_connection() {
    refused_without_a_connection(&["rotate", "dev-a1", "--confirm", "dev-a1"]);
    refused_without_a_connection(&["rotate", "dev-a1", "--confirm", "dev-a1", "--open-action"]);
}

#[test]
fn a_bad_confirm_is_refused_before_the_terminal_check_and_any_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let url = format!("https://{}", listener.local_addr().expect("address"));
    let out = base()
        .args([
            "fleet",
            "targets",
            "rotate",
            "dev-a1",
            "--confirm",
            "dev-a2",
        ])
        .args(["--mgmt-url", &url])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run rustyfarian-cli");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("--confirm does not repeat the device id"),
        "{stderr}"
    );
    assert!(listener.accept().is_err());
}

#[test]
fn an_invalid_id_is_a_usage_error_that_does_not_echo_it() {
    let sentinel = "Bad-Sentinel-Value";
    for args in [
        vec!["create", sentinel],
        vec!["rotate", sentinel, "--confirm", sentinel],
    ] {
        let out = base()
            .args(["fleet", "targets"])
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run rustyfarian-cli");
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let all = [out.stdout, out.stderr].concat();
        assert!(
            !String::from_utf8_lossy(&all).contains("Sentinel"),
            "{args:?}"
        );
    }
}

#[test]
fn a_token_option_is_a_usage_error_that_does_not_echo_it() {
    let sentinel = "s3cret-sentinel-value";
    let out = base()
        .args(["fleet", "targets", "create", "dev-a1", "--token", sentinel])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run rustyfarian-cli");
    assert_eq!(out.status.code(), Some(2));
    let all = [out.stdout, out.stderr].concat();
    assert!(!String::from_utf8_lossy(&all).contains("sentinel"));
}

//! `fleet cancel` against a fake backend (TLS 1.3 on 127.0.0.1): the read-first rule, the two
//! meanings of a 405, exit codes, and the route guard (one DELETE, no query).
#![cfg(unix)]

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::{Value, json};
use std::net::TcpListener;
use std::sync::{Mutex, MutexGuard};

mod support;
use support::tls_fake::{Options, Recorded, Reply, TlsFake, shared_root_cert_path};

/// base64("tester:pw-secret-0123456789")
const AUTH: &str = "Basic dGVzdGVyOnB3LXNlY3JldC0wMTIzNDU2Nzg5";
const USER: &str = "tester";
const PASSWORD: &str = "pw-secret-0123456789";
const ACTION: &str = "/rest/v1/targets/dev-a1/actions/5";

/// Listeners are bound under this lock, and `closed_url` keeps it for the whole test.
static PORTS: Mutex<()> = Mutex::new(());

fn serve(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> TlsFake {
    let _creation = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    TlsFake::with(
        Options {
            shared_root: true,
            ..Options::default()
        },
        move |rec| {
            if rec.header("authorization") != Some(AUTH) {
                return Reply::status(401, "");
            }
            handler(rec)
        },
    )
}

fn closed_url() -> (String, MutexGuard<'static, ()>) {
    let guard = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    (format!("https://127.0.0.1:{port}"), guard)
}

fn fleet(args: &[&str]) -> Command {
    let mut c = cargo_bin_cmd!("rustyfarian-cli");
    for var in [
        "FLEET_MGMT_URL",
        "FLEET_MGMT_USER",
        "FLEET_MGMT_PASSWORD",
        "FLEET_ROOT_CERT",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        c.env_remove(var);
    }
    c.arg("fleet").args(args);
    c
}

fn with_creds(c: &mut Command) {
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .env("FLEET_ROOT_CERT", shared_root_cert_path());
}

fn json_reply(status: u16, body: &Value) -> Reply {
    Reply::Answer {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.to_string(),
    }
}

/// GET answers come from `views` in turn (the last repeats); every DELETE answers `delete_status`.
fn world(views: Vec<Value>, delete_status: u16) -> TlsFake {
    let reads = Mutex::new(0usize);
    serve(
        move |rec| match (rec.method.as_str(), rec.target.as_str()) {
            ("GET", ACTION) => {
                let mut n = reads.lock().unwrap_or_else(|e| e.into_inner());
                let view = &views[(*n).min(views.len() - 1)];
                *n += 1;
                json_reply(200, view)
            }
            ("DELETE", ACTION) => Reply::status(delete_status, ""),
            _ => Reply::status(404, ""),
        },
    )
}

/// `fleet cancel dev-a1 5 --confirm <confirm> --mgmt-url <fake>` with credentials.
fn cancel(fake: &TlsFake, confirm: &str) -> Command {
    let url = fake.url();
    let mut c = fleet(&[
        "cancel",
        "dev-a1",
        "5",
        "--confirm",
        confirm,
        "--mgmt-url",
        &url,
    ]);
    with_creds(&mut c);
    c
}

fn seen(fake: &TlsFake) -> Vec<(String, String)> {
    fake.requests()
        .into_iter()
        .map(|r| (r.method, r.target))
        .collect()
}

fn deletes(fake: &TlsFake) -> usize {
    fake.requests()
        .iter()
        .filter(|r| r.method == "DELETE")
        .count()
}

#[test]
fn an_open_action_is_cancelled_with_one_query_free_delete() {
    let fake = world(
        vec![json!({"id": 5, "status": "running", "active": true})],
        204,
    );
    cancel(&fake, "dev-a1:5")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "cancel requested for action 5 of dev-a1",
        ));
    assert_eq!(
        seen(&fake),
        [
            ("GET".to_string(), ACTION.to_string()),
            ("DELETE".to_string(), ACTION.to_string())
        ]
    );
}

#[test]
fn an_action_already_cancelling_is_exit_0_without_a_delete() {
    let fake = world(vec![json!({"status": "canceling"})], 204);
    cancel(&fake, "dev-a1:5")
        .assert()
        .success()
        .stdout("action 5 of dev-a1 is already cancelling\n");
    assert_eq!(deletes(&fake), 0);
}

#[test]
fn a_finished_action_is_exit_1_with_a_distinct_line() {
    let fake = world(vec![json!({"status": "finished"})], 204);
    cancel(&fake, "dev-a1:5")
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(
            "already finished (state finished): nothing to cancel",
        ));
    assert_eq!(deletes(&fake), 0);
}

#[test]
fn a_405_is_read_again_cancelling_is_0_finished_is_1_and_unexplained_is_1() {
    let open = json!({"status": "running", "active": true});
    let fake = world(vec![open.clone(), json!({"status": "canceling"})], 405);
    cancel(&fake, "dev-a1:5")
        .assert()
        .success()
        .stdout(predicate::str::contains("already cancelling"));
    let fake = world(vec![open.clone(), json!({"status": "error"})], 405);
    cancel(&fake, "dev-a1:5")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("already finished (state error)"));
    let fake = world(vec![open.clone(), open], 405);
    cancel(&fake, "dev-a1:5")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "(HTTP 405) and the action state does not say why",
        ));
    assert_eq!(deletes(&fake), 1, "never retried");
}

#[test]
fn a_confirm_mismatch_is_exit_1_with_zero_connections() {
    let fake = world(vec![json!({"status": "running"})], 204);
    for bad in ["dev-a1:6", "dev-a2:5", "dev-a1", "5"] {
        cancel(&fake, bad)
            .assert()
            .code(1)
            .stderr(predicate::str::contains("--confirm does not match"))
            .stderr(predicate::str::contains("needs dev-a1:5"));
    }
    assert!(fake.requests().is_empty());
    cancel(&fake, "dev-a1:005").assert().success();
}

#[test]
fn an_unknown_action_is_one_message_exit_1() {
    let fake = serve(|_| Reply::status(404, ""));
    cancel(&fake, "dev-a1:5")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "does not know action 5 of device \"dev-a1\"",
        ));
}

#[test]
fn usage_errors_exit_2_before_any_connection() {
    let fake = world(vec![json!({"status": "running"})], 204);
    for args in [
        vec!["cancel", "dev-a1", "x", "--confirm", "dev-a1:x"],
        vec!["cancel", "a b", "5", "--confirm", "x"],
        vec!["cancel", "dev-a1", "5"],
        vec!["cancel", "dev-a1", "--confirm", "dev-a1:5"],
        vec!["cancel", "--confirm", "x"],
    ] {
        let url = fake.url();
        let mut all = args.clone();
        all.extend(["--mgmt-url", &url]);
        fleet(&all).assert().code(2).stdout("");
    }
    assert!(fake.requests().is_empty());
}

#[test]
fn credentials_and_connection_failures_have_their_exit_codes() {
    let fake = serve(|_| Reply::status(401, ""));
    cancel(&fake, "dev-a1:5").assert().code(4);
    assert_eq!(fake.requests().len(), 1, "stops on the first 401");
    let (url, _guard) = closed_url();
    let mut c = fleet(&[
        "cancel",
        "dev-a1",
        "5",
        "--confirm",
        "dev-a1:5",
        "--mgmt-url",
        &url,
    ]);
    with_creds(&mut c);
    c.assert().code(3);
}

#[test]
fn a_lost_delete_exits_1_with_the_hint_and_is_sent_once() {
    let fake = serve(|rec| {
        if rec.method == "DELETE" {
            Reply::Drop
        } else {
            json_reply(200, &json!({"status": "running"}))
        }
    });
    cancel(&fake, "dev-a1:5")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("fleet actions dev-a1 --action 5"));
    assert_eq!(deletes(&fake), 1);
}

#[test]
fn only_the_action_route_is_used_nothing_is_forced_and_the_secret_stays_out() {
    let fake = world(
        vec![json!({"status": "running"}), json!({"status": "canceling"})],
        405,
    );
    let out = cancel(&fake, "dev-a1:5").output().expect("run");
    assert!(out.status.success());
    assert!(!fake.requests().is_empty());
    for r in fake.requests() {
        assert_eq!(r.target, ACTION, "no query, no other route");
        assert!(r.method == "GET" || r.method == "DELETE");
    }
    let all = [out.stdout, out.stderr].concat();
    assert!(!String::from_utf8_lossy(&all).contains(PASSWORD));
}

#[test]
fn help_states_the_confirm_format_and_the_exit_meaning() {
    fleet(&["cancel", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("<device>:<action>"))
        .stdout(predicate::str::contains("already cancelling"))
        .stdout(predicate::str::contains("never forced"));
}

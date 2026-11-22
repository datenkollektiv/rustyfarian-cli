//! `fleet devices --json` and `fleet bundles` against a fake backend (TLS 1.3 on 127.0.0.1, see
//! `support/tls_fake.rs`): the fleet backend's own read routes, ported from the behaviour of the
//! backend's operator CLI. Credentials always come from the environment, so nothing prompts.
//!
//! Contract 1 (one exit-code case per class) holds for both commands here: 0, 1, 3 (unreachable
//! and a TLS failure), 4.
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
const DEVICES: &str = "/rest/v1/fleet/devices";
const BUNDLES: &str = "/rest/v1/fleet/bundles";

/// Listeners of this file are bound under this lock, and `closed_url` keeps it for the whole
/// test, so the free port it hands out cannot be taken by another test meanwhile.
static PORTS: Mutex<()> = Mutex::new(());

fn serve(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> TlsFake {
    let _creation = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    TlsFake::with(
        Options {
            shared_root: true,
            ..Options::default()
        },
        handler,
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

/// Credentials and the shared root of the fakes of this process.
fn with_creds(c: &mut Command) {
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .env("FLEET_ROOT_CERT", shared_root_cert_path());
}

fn json_reply(status: u16, body: &str) -> Reply {
    Reply::Answer {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.to_string(),
    }
}

fn stdout_of(c: &mut Command) -> String {
    let out = c.assert().success().get_output().stdout.clone();
    String::from_utf8(out).expect("utf8")
}

fn targets(fake: &TlsFake) -> Vec<String> {
    fake.requests().into_iter().map(|r| r.target).collect()
}

// ---- devices --json -------------------------------------------------------------------------

fn device_view() -> Value {
    json!({
        "now": 1_795_342_530_000u64,
        "intervalMs": 30_000,
        "devices": [
            {
                "controllerId": "dev-a1", "chip": "esp32c6",
                "installed": {"id": 1, "name": "clock-1.2", "version": "1.2.0"},
                "versionMismatch": false, "health": "ok",
                "healthReason": "action 3 finished",
                "lastPollAt": 1_795_342_500_000u64, "lastFeedbackAt": 1_795_342_400_000u64,
                "lastAction": {"id": 3, "status": "finished"},
                "someFutureField": {"kept": [1, 2]}
            },
            {
                "controllerId": "dev-c3", "versionMismatch": false,
                "health": "never_polled", "healthReason": "no poll yet"
            }
        ]
    })
}

fn devices_backend(body: String) -> TlsFake {
    serve(
        move |rec| match (rec.method.as_str(), rec.header("authorization")) {
            (_, auth) if auth != Some(AUTH) => Reply::status(401, ""),
            ("GET", _) => json_reply(200, &body),
            _ => Reply::status(405, ""),
        },
    )
}

fn devices_json(fake: &TlsFake) -> Command {
    let mut c = fleet(&["devices", "--json", "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c
}

#[test]
fn devices_json_prints_the_backends_view_unchanged_in_meaning() {
    let view = device_view();
    let fake = devices_backend(view.to_string());
    let out = stdout_of(&mut devices_json(&fake));
    assert!(out.ends_with("}\n"), "one document and a final newline");
    let printed: Value = serde_json::from_str(&out).expect("JSON on stdout");
    assert_eq!(printed, view, "every field is kept, unknown ones included");
    assert_eq!(
        targets(&fake),
        vec![DEVICES],
        "one request, the backend route"
    );
    assert_eq!(
        fake.requests()[0].header("authorization"),
        Some(AUTH),
        "Basic auth"
    );
}

#[test]
fn devices_json_logs_nothing_on_stderr_and_never_the_password() {
    let fake = devices_backend(device_view().to_string());
    devices_json(&fake)
        .assert()
        .success()
        .stderr("")
        .stdout(predicate::str::contains(PASSWORD).not());
}

#[test]
fn devices_json_a_health_outside_the_closed_set_is_an_error_that_does_not_echo_it() {
    let mut degraded = device_view();
    degraded["devices"][1]["health"] = json!("degraded-secret-word");
    for body in [
        degraded.to_string(),
        r#""""#.to_string(),
        "[]".to_string(),
        "{}".to_string(),
        r#"{"now":1}"#.to_string(),
        "<html>hostile-secret-word</html>".to_string(),
    ] {
        let fake = devices_backend(body.clone());
        devices_json(&fake)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("did not send a fleet device view"))
            .stderr(predicate::str::contains("secret-word").not());
    }
}

#[test]
fn devices_json_a_closed_set_health_name_is_accepted_for_every_member() {
    for health in [
        "never_polled",
        "stale",
        "silent",
        "rolled_back",
        "failed",
        "offered_not_retrieved",
        "pending",
        "ok",
    ] {
        let mut view = device_view();
        view["devices"][0]["health"] = json!(health);
        let fake = devices_backend(view.to_string());
        let out = stdout_of(&mut devices_json(&fake));
        assert!(out.contains(health), "{health}");
    }
}

#[test]
fn devices_json_escapes_terminal_controls_and_stays_equal() {
    let mut view = device_view();
    view["devices"][0]["healthReason"] = json!("a\u{9b}31m\u{7f}b\u{202e}c\u{200b}d\u{1b}[2J");
    view["someFutureField"] = json!(["\u{e0041}", "\u{feff}"]);
    let fake = devices_backend(view.to_string());
    let out = stdout_of(&mut devices_json(&fake));
    for raw in [
        '\u{9b}',
        '\u{7f}',
        '\u{202e}',
        '\u{200b}',
        '\u{1b}',
        '\u{feff}',
        '\u{e0041}',
    ] {
        assert!(!out.contains(raw), "{raw:?} reached the terminal raw");
    }
    let back: Value = serde_json::from_str(&out).expect("still JSON");
    assert_eq!(back, view);
}

#[test]
fn devices_json_conflicts_with_watch_and_details() {
    for extra in [["--watch", "10"], ["--details", ""]] {
        let mut args = vec!["devices", "--json", extra[0]];
        if !extra[1].is_empty() {
            args.push(extra[1]);
        }
        fleet(&args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains("cannot be used with"));
    }
}

#[test]
fn devices_json_exit_codes_one_per_class() {
    // 4: credentials rejected, 1: a refusal with the server's text, 1: a bare 500.
    let fake = serve(|_| Reply::status(401, ""));
    devices_json(&fake)
        .assert()
        .code(4)
        .stderr(predicate::str::contains("rejected the credentials"))
        .stderr(predicate::str::contains(PASSWORD).not());
    let fake = serve(|_| json_reply(400, r#"{"message":"nope\u001b[2J"}"#));
    devices_json(&fake)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("HTTP 400: nope\\u{1b}[2J"));
    let fake = serve(|_| Reply::status(500, ""));
    devices_json(&fake)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("answered HTTP 500"));
    // 3: unreachable.
    let (url, _guard) = closed_url();
    let mut c = fleet(&["devices", "--json", "--mgmt-url", &url]);
    with_creds(&mut c);
    c.assert()
        .code(3)
        .stderr(predicate::str::contains("not reachable"));
}

#[test]
fn devices_json_a_tls_failure_is_exit_3_and_sends_no_request() {
    let fake = TlsFake::with(
        Options {
            wrong_name: true,
            ..Options::default()
        },
        |_| Reply::ok("{}"),
    );
    let mut c = fleet(&["devices", "--json", "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c.env("FLEET_ROOT_CERT", fake.root_cert_path())
        .assert()
        .code(3)
        .stderr(predicate::str::contains("TLS to the fleet backend"));
    assert!(fake.requests().is_empty());
}

#[test]
fn devices_table_stays_on_the_standard_routes() {
    let fake = serve(|rec| {
        if rec.target.starts_with("/rest/v1/targets") {
            json_reply(
                200,
                r#"{"size":1,"total":1,"content":[{"controllerId":"dev-a1","fleetHealth":"made-up"}]}"#,
            )
        } else {
            Reply::status(404, "")
        }
    });
    let mut c = fleet(&["devices", "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    // Tolerant: an unknown health is fine in the table; and no backend route is used.
    c.assert().success();
    assert!(
        targets(&fake)
            .iter()
            .all(|t| t.starts_with("/rest/v1/targets")),
        "{:?}",
        targets(&fake)
    );
}

#[test]
fn devices_help_names_json_and_its_strictness() {
    fleet(&["devices", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--json"))
        .stdout(predicate::str::contains("offered_not_retrieved"));
}

// ---- bundles --------------------------------------------------------------------------------

fn row(id: u64, name: &str, version: &str) -> Value {
    json!({
        "id": id, "name": name, "version": version, "chip": null, "artifacts": 1,
        "sizeBytes": null, "sha256": null, "createdAt": 1_795_342_500_000u64,
        "boundTarget": null, "deletedAt": null, "assignedTo": 0, "installedOn": 0,
        "openActions": 0, "rollouts": 0, "downgrade": false, "deletable": true,
        "blockedBy": []
    })
}

fn bundle_view(rows: Vec<Value>, next_after: Option<u64>) -> Value {
    json!({
        "now": 1_795_342_530_000u64, "usedBytes": 1_500_000, "maxBytes": 104_857_600,
        "count": 3, "maxCount": 64, "total": 3, "nextAfter": next_after, "bundles": rows
    })
}

fn bundles_backend(body: String) -> TlsFake {
    serve(move |rec| {
        if rec.header("authorization") != Some(AUTH) {
            return Reply::status(401, "");
        }
        json_reply(200, &body)
    })
}

fn bundles(fake: &TlsFake, args: &[&str]) -> Command {
    let mut all = vec!["bundles", "--mgmt-url"];
    let url = fake.url();
    all.push(&url);
    all.extend_from_slice(args);
    let mut c = fleet(&all);
    with_creds(&mut c);
    c
}

/// The page of a chain over `ids` (newest first), `per_page` rows to a page, chosen by the
/// `after` query parameter.
fn chained(ids: Vec<u64>, per_page: usize) -> TlsFake {
    serve(move |rec| {
        let after = rec
            .target
            .split(['?', '&'])
            .find_map(|kv| kv.strip_prefix("after="))
            .and_then(|v| v.parse::<u64>().ok());
        let rest: Vec<u64> = match after {
            None => ids.clone(),
            Some(a) => ids
                .iter()
                .copied()
                .skip_while(|i| *i != a)
                .skip(1)
                .collect(),
        };
        let page: Vec<u64> = rest.iter().copied().take(per_page).collect();
        let next = (rest.len() > per_page)
            .then(|| page.last().copied())
            .flatten();
        let rows = page.iter().map(|i| row(*i, "n", "1")).collect();
        json_reply(200, &bundle_view(rows, next).to_string())
    })
}

const GOLDEN_BUNDLES: &str = "\
server now: 2026-11-22T10:15:30Z   used: 1500000/104857600 bytes   count: 3/64   total: 3
ID  NAME       VERSION  CHIP     SIZE     SHA256        CREATED               TARGET  STATE    REFS         DELETABLE
12  clock-1.2  1.2.0    esp32c6  1048576  0123456789ab  2026-11-22T10:15:00Z  dev-a1  live     2a 1i 0o 0r  assigned,last_installed
10  gen-1      1.0.0    -        -        -             2026-11-22T10:15:00Z  -       live     0a 0i 0o 0r  yes
9   old-0.9    0.9.0    -        -        -             2026-11-22T10:15:00Z  -       deleted  0a 0i 0o 0r  -
";

fn golden_rows() -> Vec<Value> {
    let mut live = row(12, "clock-1.2", "1.2.0");
    live["chip"] = json!("esp32c6");
    live["sizeBytes"] = json!(1_048_576);
    live["sha256"] = json!("0123456789abcdef".repeat(4));
    live["boundTarget"] = json!("dev-a1");
    live["assignedTo"] = json!(2);
    live["installedOn"] = json!(1);
    live["deletable"] = json!(false);
    live["blockedBy"] = json!(["assigned", "last_installed"]);
    let mut gone = row(9, "old-0.9", "0.9.0");
    gone["deletedAt"] = json!(1_795_342_520_000u64);
    gone["deletable"] = json!(false);
    gone["artifacts"] = json!(0);
    vec![live, row(10, "gen-1", "1.0.0"), gone]
}

#[test]
fn bundles_prints_the_table_and_reads_one_page() {
    let fake = bundles_backend(bundle_view(golden_rows(), None).to_string());
    let out = stdout_of(&mut bundles(&fake, &[]));
    assert_eq!(out, GOLDEN_BUNDLES);
    assert_eq!(targets(&fake), vec![format!("{BUNDLES}?limit=1000")]);
}

#[test]
fn bundles_json_is_the_servers_view_with_next_after_null() {
    let view = bundle_view(golden_rows(), None);
    let fake = bundles_backend(view.to_string());
    let out = stdout_of(&mut bundles(&fake, &["--json"]));
    let printed: Value = serde_json::from_str(&out).expect("JSON");
    assert_eq!(printed, view);
    assert!(out.ends_with("}\n"));
}

#[test]
fn bundles_deleted_asks_for_deleted_rows() {
    let fake = bundles_backend(bundle_view(vec![], None).to_string());
    stdout_of(&mut bundles(&fake, &["--deleted"]));
    assert_eq!(
        targets(&fake),
        vec![format!("{BUNDLES}?limit=1000&deleted=true")]
    );
}

#[test]
fn bundles_follow_next_after_and_merge_every_page() {
    // Pages: 30,20 then 10,7 then 1; the cursors asked are none, 20 and 7.
    let fake = chained(vec![30, 20, 10, 7, 1], 2);
    let out = stdout_of(&mut bundles(&fake, &["--json", "--deleted"]));
    let printed: Value = serde_json::from_str(&out).expect("JSON");
    let ids: Vec<u64> = printed["bundles"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|b| b["id"].as_u64().expect("id"))
        .collect();
    assert_eq!(ids, vec![30, 20, 10, 7, 1]);
    assert_eq!(printed["nextAfter"], Value::Null);
    assert_eq!(
        targets(&fake),
        vec![
            format!("{BUNDLES}?limit=1000&deleted=true"),
            format!("{BUNDLES}?limit=1000&deleted=true&after=20"),
            format!("{BUNDLES}?limit=1000&deleted=true&after=7"),
        ]
    );
}

#[test]
fn bundles_refuse_a_listing_past_twenty_pages_instead_of_showing_it_cut() {
    // 25 pages of one row each: the cap is 20.
    let fake = chained((1..=25).rev().collect(), 1);
    bundles(&fake, &[])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("not shown cut"));
    assert_eq!(fake.requests().len(), 20, "exactly the page cap");
}

#[test]
fn bundles_a_server_that_repeats_its_cursor_is_refused() {
    let fake = bundles_backend(bundle_view(vec![row(5, "n", "1")], Some(5)).to_string());
    bundles(&fake, &[])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("repeats nextAfter 5"));
    assert!(fake.requests().len() <= 2);
}

#[test]
fn bundles_hostile_strings_cannot_reach_the_terminal_raw() {
    let mut b = row(1, "n\u{1b}[2Jame", "\u{202e}1.0");
    b["chip"] = json!("c\u{9b}2J");
    b["sha256"] = json!(format!("\u{7}{}", "f".repeat(100)));
    b["boundTarget"] = json!("t\nx");
    let fake =
        bundles_backend(bundle_view(vec![b, row(2, &"n".repeat(300), "1")], None).to_string());
    let out = stdout_of(&mut bundles(&fake, &[]));
    for raw in ['\u{1b}', '\u{9b}', '\u{202e}', '\u{7}'] {
        assert!(!out.contains(raw), "{raw:?} reached the terminal raw");
    }
    assert_eq!(out.lines().count(), 4, "no cell may add a line");
    assert!(out.contains("n\\u{1b}[2Jame"));
    assert!(out.lines().all(|l| l.chars().count() < 320));
}

#[test]
fn bundles_json_escapes_terminal_controls_and_stays_equal() {
    let mut b = row(1, "n\u{1b}[2Jame", "\u{202e}1.0");
    b["chip"] = json!("c\u{9b}2J\u{7f}");
    let view = bundle_view(vec![b], None);
    let fake = bundles_backend(view.to_string());
    let out = stdout_of(&mut bundles(&fake, &["--json"]));
    for raw in ['\u{1b}', '\u{9b}', '\u{202e}', '\u{7f}'] {
        assert!(!out.contains(raw), "{raw:?} reached the terminal raw");
    }
    assert_eq!(serde_json::from_str::<Value>(&out).expect("JSON"), view);
}

#[test]
fn bundles_an_unknown_blocked_by_reason_is_an_error_that_does_not_echo_it() {
    let mut b = row(1, "a", "1");
    b["blockedBy"] = json!(["assigned", "mystery-secret-word"]);
    let fake = bundles_backend(bundle_view(vec![b], None).to_string());
    for args in [&[][..], &["--json"][..]] {
        bundles(&fake, args)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("did not send a fleet bundle view"))
            .stderr(predicate::str::contains("secret-word").not());
    }
}

#[test]
fn bundles_an_answer_that_is_not_a_view_is_an_error() {
    for body in ["<html>x</html>", "[]", "{}", r#"{"now":1,"bundles":"no"}"#] {
        let fake = bundles_backend(body.to_string());
        bundles(&fake, &[])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("did not send a fleet bundle view"));
    }
}

#[test]
fn bundles_exit_codes_one_per_class() {
    let fake = serve(|_| Reply::status(403, ""));
    bundles(&fake, &[])
        .assert()
        .code(4)
        .stderr(predicate::str::contains(
            "rejected the credentials (HTTP 403)",
        ))
        .stderr(predicate::str::contains(PASSWORD).not());
    let fake = serve(|_| Reply::status(500, ""));
    bundles(&fake, &[])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("answered HTTP 500"));
    let (url, _guard) = closed_url();
    let mut c = fleet(&["bundles", "--mgmt-url", &url]);
    with_creds(&mut c);
    c.assert().code(3);
    // A TLS failure is exit 3, and nothing is sent.
    let tls = TlsFake::with(
        Options {
            expired_leaf: true,
            ..Options::default()
        },
        |_| Reply::ok("{}"),
    );
    let mut c = fleet(&["bundles", "--mgmt-url", &tls.url()]);
    with_creds(&mut c);
    c.env("FLEET_ROOT_CERT", tls.root_cert_path())
        .assert()
        .code(3)
        .stderr(predicate::str::contains("expired"));
    assert!(tls.requests().is_empty());
}

#[test]
fn bundles_without_a_root_fails_before_any_request() {
    let fake = bundles_backend(bundle_view(vec![], None).to_string());
    let mut c = fleet(&["bundles", "--mgmt-url", &fake.url()]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("FLEET_ROOT_CERT is not set"));
    assert!(fake.requests().is_empty());
}

#[test]
fn bundles_only_use_the_backend_listing_route() {
    let fake = chained(vec![3, 2, 1], 2);
    stdout_of(&mut bundles(&fake, &[]));
    assert!(
        targets(&fake)
            .iter()
            .all(|t| t.starts_with(&format!("{BUNDLES}?limit=1000"))),
        "{:?}",
        targets(&fake)
    );
}

#[test]
fn the_help_of_bundle_and_bundles_name_each_other() {
    fleet(&["bundle", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("`fleet bundles`"));
    fleet(&["bundles", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("`fleet bundle`"))
        .stdout(predicate::str::contains("--deleted"))
        .stdout(predicate::str::contains("--json"));
}

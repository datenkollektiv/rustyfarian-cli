//! `fleet actions` against a fake backend (TLS 1.3 on 127.0.0.1, see `support/tls_fake.rs`):
//! both forms, the paging rules, every refusal and its exit code, and the two-routes guard.
//! Credentials always come from the environment, so nothing prompts.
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
const LIST: &str = "/rest/v1/targets/dev-a1/actions";
const STATUS: &str = "/rest/v1/targets/dev-a1/actions/5/status";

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

fn with_creds(c: &mut Command) {
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .env("FLEET_ROOT_CERT", shared_root_cert_path());
}

/// `fleet actions <args> --mgmt-url <fake>` with credentials.
fn actions(fake: &TlsFake, args: &[&str]) -> Command {
    let url = fake.url();
    let mut all = vec!["actions"];
    all.extend_from_slice(args);
    all.extend(["--mgmt-url", &url]);
    let mut c = fleet(&all);
    with_creds(&mut c);
    c
}

fn json_reply(status: u16, body: &Value) -> Reply {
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

fn param(target: &str, name: &str) -> usize {
    target
        .split(['?', '&'])
        .find_map(|kv| kv.strip_prefix(&format!("{name}=")))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// A backend that pages `all` by `offset` and `limit` and sends `total`; any other method is 405.
fn paged_backend(all: Vec<Value>) -> TlsFake {
    serve(move |rec| {
        if rec.header("authorization") != Some(AUTH) {
            return Reply::status(401, "");
        }
        if rec.method != "GET" {
            return Reply::status(405, "");
        }
        let (offset, limit) = (param(&rec.target, "offset"), param(&rec.target, "limit"));
        let page: Vec<Value> = all.iter().skip(offset).take(limit).cloned().collect();
        json_reply(
            200,
            &json!({"size": page.len(), "total": all.len(), "content": page}),
        )
    })
}

fn action(id: u64) -> Value {
    json!({
        "id": id, "status": "finished", "lastStatusCode": 200,
        "createdAt": 1_795_342_500_000u64, "lastModifiedAt": 1_795_342_520_000u64
    })
}

fn entry(id: u64, kind: &str, messages: Value) -> Value {
    json!({"id": id, "type": kind, "messages": messages, "reportedAt": 1_795_342_500_000u64})
}

// ---- the two forms --------------------------------------------------------------------------

#[test]
fn the_action_list_is_a_table_sorted_by_id_highest_first() {
    let fake = paged_backend(vec![action(3), action(9), action(5)]);
    let out = stdout_of(&mut actions(&fake, &["dev-a1"]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["ID", "STATUS", "CODE", "CREATED", "MODIFIED"]
    );
    let ids: Vec<&str> = lines[1..]
        .iter()
        .map(|l| l.split_whitespace().next().unwrap_or_default())
        .collect();
    assert_eq!(ids, ["9", "5", "3"]);
    assert!(lines[1].contains("2026-11-22T10:15:00Z"), "{out}");
    assert_eq!(targets(&fake), vec![format!("{LIST}?offset=0&limit=100")]);
    assert_eq!(fake.requests()[0].header("authorization"), Some(AUTH));
}

#[test]
fn the_status_history_is_a_table_in_server_order() {
    let fake = paged_backend(vec![
        entry(12, "download", json!(["Target downloads app.bin"])),
        entry(11, "retrieved", json!([])),
        json!({"id": 13, "type": "error", "code": 1004, "messages": ["a", "b"]}),
    ]);
    let out = stdout_of(&mut actions(&fake, &["dev-a1", "--action", "5"]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["ID", "TYPE", "CODE", "REPORTED", "MESSAGES"]
    );
    let ids: Vec<&str> = lines[1..]
        .iter()
        .map(|l| l.split_whitespace().next().unwrap_or_default())
        .collect();
    assert_eq!(ids, ["12", "11", "13"], "server order");
    assert!(lines[1].ends_with("Target downloads app.bin"), "{out}");
    assert!(
        lines[3].contains("1004") && lines[3].ends_with("a; b"),
        "{out}"
    );
    assert_eq!(targets(&fake), vec![format!("{STATUS}?offset=0&limit=100")]);
}

#[test]
fn leading_zeros_in_the_action_id_are_normalised() {
    let fake = paged_backend(vec![]);
    actions(&fake, &["dev-a1", "--action", "0005"])
        .assert()
        .success();
    assert_eq!(targets(&fake), vec![format!("{STATUS}?offset=0&limit=100")]);
}

#[test]
fn the_device_id_is_encoded_as_one_path_segment() {
    let fake = paged_backend(vec![]);
    actions(&fake, &["urn:x@y"]).assert().success();
    assert_eq!(
        targets(&fake),
        vec!["/rest/v1/targets/urn%3Ax%40y/actions?offset=0&limit=100"]
    );
}

// ---- paging ---------------------------------------------------------------------------------

#[test]
fn paging_runs_to_the_end_and_the_table_is_complete() {
    let fake = paged_backend((1..=250).map(action).collect());
    let out = stdout_of(&mut actions(&fake, &["dev-a1"]));
    let ids: Vec<u64> = out
        .lines()
        .skip(1)
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect();
    assert_eq!(ids.len(), 250);
    assert_eq!((ids[0], ids[249]), (250, 1), "highest first");
    assert_eq!(
        targets(&fake),
        vec![
            format!("{LIST}?offset=0&limit=100"),
            format!("{LIST}?offset=100&limit=100"),
            format!("{LIST}?offset=200&limit=100"),
        ]
    );
}

#[test]
fn a_list_without_an_end_is_refused_after_exactly_20_pages_with_nothing_on_stdout() {
    // Distinct entries on every page, no `total`, never an empty page.
    let fake = serve(|rec| {
        let offset = param(&rec.target, "offset");
        let page: Vec<Value> = (offset..offset + 100).map(|i| action(i as u64)).collect();
        json_reply(200, &json!({"content": page}))
    });
    actions(&fake, &["dev-a1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("20 pages"));
    assert_eq!(fake.requests().len(), 20);
}

#[test]
fn a_server_that_ignores_offset_is_an_error_not_a_loop() {
    let fake = serve(|_| json_reply(200, &json!({"content": [action(1), action(2)]})));
    actions(&fake, &["dev-a1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("ignores \"offset\""));
    assert_eq!(fake.requests().len(), 2);
}

// ---- unknown device or action, 204 ----------------------------------------------------------

#[test]
fn an_unknown_device_exits_1_and_names_it() {
    let fake = serve(|_| Reply::status(404, ""));
    actions(&fake, &["dev-a1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("does not know device \"dev-a1\""));
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn an_unknown_action_exits_1_naming_device_and_action_without_a_probe() {
    let fake = serve(|_| Reply::status(404, ""));
    actions(&fake, &["dev-a1", "--action", "9"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("action 9"))
        .stderr(predicate::str::contains("\"dev-a1\""));
    assert_eq!(
        targets(&fake),
        vec!["/rest/v1/targets/dev-a1/actions/9/status?offset=0&limit=100"]
    );
}

#[test]
fn a_404_on_page_2_is_the_same_error_and_nothing_is_printed() {
    let fake = serve(|rec| {
        if param(&rec.target, "offset") == 0 {
            let page: Vec<Value> = (1..=100).map(action).collect();
            json_reply(200, &json!({"total": 150, "content": page}))
        } else {
            Reply::status(404, "")
        }
    });
    actions(&fake, &["dev-a1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("does not know device"));
    assert_eq!(fake.requests().len(), 2);
}

#[test]
fn a_204_is_an_empty_list_in_both_forms() {
    let fake = serve(|_| Reply::status(204, ""));
    for args in [&["dev-a1"][..], &["dev-a1", "--action", "5"][..]] {
        let out = stdout_of(&mut actions(&fake, args));
        assert_eq!(out.lines().count(), 1, "header row only: {out:?}");
    }
    let json = stdout_of(&mut actions(&fake, &["dev-a1", "--json"]));
    let doc: Value = serde_json::from_str(&json).expect("json");
    assert_eq!(doc, json!({"content": [], "size": 0, "total": 0}));
}

#[test]
fn a_204_on_page_2_is_an_error_not_a_complete_list() {
    let fake = serve(|rec| {
        if param(&rec.target, "offset") == 0 {
            let page: Vec<Value> = (1..=100).map(action).collect();
            json_reply(200, &json!({"total": 150, "content": page}))
        } else {
            Reply::status(204, "")
        }
    });
    actions(&fake, &["dev-a1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("204"));
    assert_eq!(fake.requests().len(), 2);
}

// ---- exit codes -----------------------------------------------------------------------------

#[test]
fn rejected_credentials_exit_4() {
    for status in [401, 403] {
        let fake = serve(move |_| Reply::status(status, ""));
        actions(&fake, &["dev-a1"])
            .assert()
            .code(4)
            .stdout("")
            .stderr(predicate::str::contains("rejected the credentials"));
    }
}

#[test]
fn an_unreachable_backend_and_a_tls_failure_exit_3() {
    let (url, _guard) = closed_url();
    let mut c = fleet(&["actions", "dev-a1", "--mgmt-url", &url]);
    with_creds(&mut c);
    c.assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains("not reachable"));

    let fake = TlsFake::with(
        Options {
            wrong_name: true,
            ..Options::default()
        },
        |_| Reply::ok("{}"),
    );
    let mut c = fleet(&["actions", "dev-a1", "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c.env("FLEET_ROOT_CERT", fake.root_cert_path())
        .assert()
        .code(3)
        .stderr(predicate::str::contains("TLS to the fleet backend"));
    assert!(fake.requests().is_empty());
}

#[test]
fn a_server_error_and_a_body_over_1_mib_exit_1() {
    let fake = serve(|_| Reply::status(500, ""));
    actions(&fake, &["dev-a1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("answered HTTP 500"));

    let fake = serve(|_| Reply::ok(&" ".repeat(1024 * 1024 + 16)));
    actions(&fake, &["dev-a1"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("reading the answer failed"));
}

#[test]
fn an_answer_without_content_exits_1() {
    for (body, want) in [
        ("not json", "not valid JSON"),
        ("[]", "content"),
        ("{}", "content"),
        (r#"{"content":{}}"#, "content"),
    ] {
        let fake = serve(move |_| Reply::ok(body));
        actions(&fake, &["dev-a1"])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(want));
    }
}

#[test]
fn bad_ids_are_usage_errors_before_any_connection_or_prompt() {
    let fake = serve(|_| Reply::status(500, ""));
    for args in [
        vec!["a b"],
        vec!["a/b"],
        vec!["-x"],
        vec!["dev-a1", "--action", "x"],
        vec!["dev-a1", "--action", "-1"],
        vec!["dev-a1", "--action", "1.5"],
        vec!["dev-a1", "--action", "99999999999999999999"],
        vec!["dev-a1", "--action", ""],
        vec![],
    ] {
        let url = fake.url();
        let mut all = vec!["actions"];
        all.extend(args.iter().copied());
        all.extend(["--mgmt-url", &url]);
        // No credentials and no root certificate: a prompt or a connection would show.
        fleet(&all).assert().code(2).stdout("");
    }
    assert!(fake.requests().is_empty());
}

// ---- messages and --json --------------------------------------------------------------------

#[test]
fn long_and_hostile_messages_are_escaped_then_cut_in_the_table_only() {
    let long = "m".repeat(300);
    let hostile = "a\u{1b}[2Jb\u{202e}c\nd";
    let doc = vec![entry(1, "download", json!([long, hostile, 7, null]))];
    let fake = paged_backend(doc);
    let table = stdout_of(&mut actions(&fake, &["dev-a1", "--action", "5"]));
    assert!(
        !table.contains('\u{1b}') && !table.contains('\u{202e}'),
        "{table:?}"
    );
    assert_eq!(table.lines().count(), 2, "one row: {table:?}");
    let messages = table
        .lines()
        .nth(1)
        .and_then(|l| l.rsplit("  ").next())
        .expect("cell");
    let (first, rest) = messages.split_once("; ").expect("joined by `; `");
    assert_eq!(first.chars().count(), 200);
    assert!(first.ends_with('…'));
    assert_eq!(rest, "a\\u{1b}[2Jb\\u{202e}c\\u{a}d");

    let json = stdout_of(&mut actions(&fake, &["dev-a1", "--action", "5", "--json"]));
    assert!(
        !json.contains('\u{1b}') && !json.contains('\u{202e}'),
        "terminal-safe"
    );
    let back: Value = serde_json::from_str(&json).expect("json");
    assert_eq!(
        back["content"][0]["messages"][0],
        json!("m".repeat(300)),
        "never cut"
    );
    assert_eq!(back["content"][0]["messages"][1], json!(hostile));
}

#[test]
fn json_of_a_single_page_is_the_servers_document_in_server_order() {
    let doc = json!({
        "size": 3, "total": 3, "future": {"kept": [1]},
        "content": [action(3), action(9), action(5)]
    });
    let served = doc.clone();
    let fake = serve(move |_| json_reply(200, &served));
    let out = stdout_of(&mut actions(&fake, &["dev-a1", "--json"]));
    assert!(out.ends_with("}\n"));
    let printed: Value = serde_json::from_str(&out).expect("json");
    assert_eq!(printed, doc, "unsorted, every field kept");
}

#[test]
fn json_over_pages_is_one_document_with_content_joined_and_size_recounted() {
    let all: Vec<Value> = (1..=250).map(action).collect();
    let fake = paged_backend(all.clone());
    let out = stdout_of(&mut actions(&fake, &["dev-a1", "--json"]));
    let doc: Value = serde_json::from_str(&out).expect("json");
    assert_eq!(doc["size"], json!(250), "recounted, not the last page's 50");
    assert_eq!(doc["total"], json!(250));
    assert_eq!(doc["content"], Value::Array(all), "joined, server order");
    assert_eq!(fake.requests().len(), 3);
}

// ---- contract guards ------------------------------------------------------------------------

#[test]
fn it_sends_gets_to_exactly_the_two_standard_routes() {
    let fake = paged_backend((1..=120).map(action).collect());
    for args in [&["dev-a1"][..], &["dev-a1", "--action", "5", "--json"][..]] {
        actions(&fake, args).assert().success();
    }
    let seen = fake.requests();
    assert!(!seen.is_empty());
    for r in seen {
        let path = r.target.split('?').next().unwrap_or_default().to_string();
        assert_eq!(r.method, "GET");
        assert!(path == LIST || path == STATUS, "{}", r.target);
        // Only offset and limit are sent.
        let query = r.target.split_once('?').map_or("", |(_, q)| q);
        assert!(
            query
                .split('&')
                .all(|kv| kv.starts_with("offset=") || kv.starts_with("limit=")),
            "{}",
            r.target
        );
    }
}

#[test]
fn the_password_never_reaches_stdout_or_stderr() {
    let fake = paged_backend(vec![action(1)]);
    actions(&fake, &["dev-a1", "--json"])
        .assert()
        .success()
        .stderr("")
        .stdout(predicate::str::contains(PASSWORD).not());
}

#[test]
fn help_states_the_order_the_cut_the_cap_and_the_json_shape() {
    fleet(&["actions", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("highest first"))
        .stdout(predicate::str::contains("server order"))
        .stdout(predicate::str::contains("200 characters"))
        .stdout(predicate::str::contains("never in --json"))
        .stdout(predicate::str::contains("after 20 pages"))
        .stdout(predicate::str::contains("\"content\""))
        .stdout(predicate::str::contains("recounted"))
        .stdout(predicate::str::contains("FLEET_ROOT_CERT"))
        .stdout(predicate::str::contains("as for `fleet devices`"));
}

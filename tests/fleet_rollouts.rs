//! `fleet rollouts list|show|start|pause|resume` against a fake backend (TLS 1.3 on 127.0.0.1,
//! see `support/tls_fake.rs`): the happy paths, refusals and exit codes, no write after a
//! refusal, and the route allow-list. Credentials always come from the environment.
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

/// `fleet <args> --mgmt-url <fake>` with credentials.
fn run(fake: &TlsFake, args: &[&str]) -> Command {
    let url = fake.url();
    let mut all = args.to_vec();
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
    String::from_utf8(c.assert().success().get_output().stdout.clone()).expect("utf8")
}

fn seen(fake: &TlsFake) -> Vec<(String, String)> {
    fake.requests()
        .into_iter()
        .map(|r| (r.method, r.target))
        .collect()
}

fn page(all: &[Value]) -> Reply {
    json_reply(
        200,
        &json!({"size": all.len(), "total": all.len(), "content": all}),
    )
}

fn group(id: u64, name: &str, state: &str) -> Value {
    let per = if state == "finished" {
        json!({"finished": 2})
    } else {
        json!({"running": 1, "notstarted": 1, "finished": 0})
    };
    json!({
        "id": id, "name": name, "status": state, "totalTargets": 2,
        "totalTargetsPerStatus": per,
        "successCondition": {"condition": "THRESHOLD", "expression": "100"},
        "errorCondition": {"condition": "THRESHOLD", "expression": "0"},
        "successAction": {"action": "PAUSE"}
    })
}

/// Rollout 5, `wave-a`, in `state`, with these groups; every POST answers `post_status`.
fn world(state: &'static str, groups: Vec<Value>, post_status: u16) -> TlsFake {
    serve(move |rec| {
        let path = rec.target.split('?').next().unwrap_or_default();
        match (rec.method.as_str(), path) {
            ("GET", "/rest/v1/rollouts") => page(&[
                json!({"id": 5, "name": "wave-a", "status": state, "distributionSetId": 7}),
                json!({"id": 9, "name": "wave-b", "status": "ready"}),
            ]),
            ("GET", "/rest/v1/rollouts/5") => json_reply(
                200,
                &json!({"id": 5, "name": "wave-a", "status": state, "distributionSetId": 7,
                        "type": "forced", "totalGroups": groups.len(), "totalTargets": 4,
                        "createdAt": 1_795_342_500_000u64}),
            ),
            ("GET", "/rest/v1/rollouts/5/deploygroups") => page(&groups),
            (
                "POST",
                "/rest/v1/rollouts/5/start"
                | "/rest/v1/rollouts/5/pause"
                | "/rest/v1/rollouts/5/resume",
            ) => Reply::status(post_status, ""),
            _ => Reply::status(404, ""),
        }
    })
}

fn posts(fake: &TlsFake) -> Vec<String> {
    seen(fake)
        .into_iter()
        .filter(|(m, _)| m == "POST")
        .map(|(_, t)| t)
        .collect()
}

// ---- reads ----------------------------------------------------------------------------------

#[test]
fn list_is_a_table_newest_first_and_json_keeps_server_order() {
    let fake = world("running", vec![], 204);
    let out = stdout_of(&mut run(&fake, &["rollouts", "list"]));
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["ID", "NAME", "STATE", "SET", "CREATED"]
    );
    assert!(
        lines[1].starts_with("9 ") && lines[2].starts_with("5 "),
        "{out}"
    );
    let doc: Value =
        serde_json::from_str(&stdout_of(&mut run(&fake, &["rollouts", "list", "--json"])))
            .expect("json");
    assert_eq!(doc["content"][0]["id"], json!(5), "server order");
    assert_eq!(doc["size"], json!(2));
}

#[test]
fn list_pages_and_a_204_is_an_empty_list() {
    let all: Vec<Value> = (1..=150u64)
        .map(|i| json!({"id": i, "name": format!("r{i}"), "status": "ready"}))
        .collect();
    let fake = serve(move |rec| {
        let offset = rec
            .target
            .split(['?', '&'])
            .find_map(|kv| kv.strip_prefix("offset="))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let part: Vec<Value> = all.iter().skip(offset).take(100).cloned().collect();
        json_reply(
            200,
            &json!({"size": part.len(), "total": 150, "content": part}),
        )
    });
    let out = stdout_of(&mut run(&fake, &["rollouts", "list"]));
    assert_eq!(out.lines().count(), 151);
    assert_eq!(fake.requests().len(), 2);

    let fake = serve(|_| Reply::status(204, ""));
    let out = stdout_of(&mut run(&fake, &["rollouts", "list"]));
    assert_eq!(out.lines().count(), 1, "header only: {out}");
}

#[test]
fn show_prints_the_header_the_groups_and_the_halted_line() {
    let mut bad = group(2, "rest", "running");
    bad["totalTargetsPerStatus"] = json!({"error": 1, "running": 1});
    let fake = world("paused", vec![bad, group(1, "canary", "finished")], 204);
    let out = stdout_of(&mut run(&fake, &["rollouts", "show", "5"]));
    assert!(
        out.starts_with(
            "rollout 5: wave-a (paused)\nset: 7  type: forced  groups: 2  targets: 4  created: 2026-11-22T10:15:00Z\n"
        ),
        "{out}"
    );
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[3].starts_with("canary"), "id order: {out}");
    assert!(lines[4].starts_with("rest"), "{out}");
    assert_eq!(
        lines[5],
        "halted: group rest has 1 of 2 devices in error, more than its limit of 0%"
    );
}

#[test]
fn an_unknown_rollout_and_an_unknown_state_exit_1_without_echo() {
    let fake = world("running", vec![], 204);
    run(&fake, &["rollouts", "show", "77"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("does not know rollout 77"));

    let fake = serve(|_| page(&[json!({"id": 1, "name": "n", "status": "SECRET-STATE"})]));
    run(&fake, &["rollouts", "list"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("SECRET-STATE").not())
        .stderr(predicate::str::contains("not one of the known values"));

    // A bad group status leaves stdout empty: no half-printed header.
    let fake = world("running", vec![group(1, "g", "SECRET-STATE")], 204);
    run(&fake, &["rollouts", "show", "5"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("SECRET-STATE").not());
}

// ---- writes ---------------------------------------------------------------------------------

#[test]
fn start_pause_and_resume_post_once_each() {
    let fake = world("ready", vec![], 204);
    run(&fake, &["rollouts", "start", "5", "--confirm", "wave-a"])
        .assert()
        .success()
        .stdout("started rollout 5 (wave-a)\n");
    assert_eq!(posts(&fake), ["/rest/v1/rollouts/5/start"]);

    let fake = world("running", vec![], 200);
    run(&fake, &["rollouts", "pause", "5"])
        .assert()
        .success()
        .stdout("paused rollout 5 (wave-a)\n");
    assert_eq!(posts(&fake), ["/rest/v1/rollouts/5/pause"]);

    let fake = world(
        "paused",
        vec![group(1, "canary", "finished"), group(2, "rest", "ready")],
        202,
    );
    run(
        &fake,
        &["rollouts", "resume", "5", "--confirm", "wave-a:rest"],
    )
    .assert()
    .success()
    .stdout("resumed rollout 5 (wave-a): releases group rest\n");
    assert_eq!(posts(&fake), ["/rest/v1/rollouts/5/resume"]);
}

#[test]
fn pausing_a_paused_rollout_is_exit_0_without_a_post() {
    let fake = world("paused", vec![], 204);
    run(&fake, &["rollouts", "pause", "5"])
        .assert()
        .success()
        .stdout("rollout 5 (wave-a) is already paused: nothing to do\n");
    assert!(posts(&fake).is_empty());
}

#[test]
fn refusals_exit_1_and_send_no_post() {
    type Case = (&'static str, Vec<&'static str>, Vec<Value>, &'static str);
    let cases: Vec<Case> = vec![
        (
            "running",
            vec!["start", "5", "--confirm", "wave-a"],
            vec![],
            "only a ready rollout",
        ),
        (
            "ready",
            vec!["start", "5", "--confirm", "wave-x"],
            vec![],
            "--confirm does not match",
        ),
        (
            "ready",
            vec!["pause", "5"],
            vec![],
            "only a running rollout",
        ),
        (
            "running",
            vec!["resume", "5", "--confirm", "wave-a:g"],
            vec![],
            "only a paused rollout",
        ),
        (
            "paused",
            vec!["resume", "5", "--confirm", "wave-a:g"],
            vec![group(1, "a", "finished")],
            "but no group is scheduled",
        ),
        (
            "paused",
            vec!["resume", "5", "--confirm", "wave-a:g"],
            vec![group(1, "a", "ready")],
            "no group has started",
        ),
        (
            "paused",
            vec!["resume", "5", "--confirm", "wave-a:g"],
            vec![group(1, "a", "running"), group(2, "b", "running")],
            "needs wave-a:b",
        ),
        (
            "paused",
            vec!["resume", "5", "--confirm", "wave-a:g"],
            vec![group(1, "c", "finished"), group(2, "g2", "ready")],
            "needs wave-a:g2",
        ),
    ];
    for (state, args, groups, needle) in cases {
        let fake = world(state, groups, 204);
        let mut all = vec!["rollouts"];
        all.extend(args.iter().copied());
        run(&fake, &all)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(needle));
        assert!(posts(&fake).is_empty(), "{args:?}");
    }
}

#[test]
fn several_running_groups_resume_without_a_new_release() {
    let fake = world(
        "paused",
        vec![
            group(1, "a", "running"),
            group(2, "b", "running"),
            group(3, "c", "scheduled"),
        ],
        204,
    );
    run(&fake, &["rollouts", "resume", "5", "--confirm", "wave-a:b"])
        .assert()
        .success()
        .stdout(
            "resumed rollout 5 (wave-a): no new group is released; continues running groups a, b\n",
        );
    assert_eq!(posts(&fake), ["/rest/v1/rollouts/5/resume"]);
}

/// Rollout 5 reads `running` until the pause POST, which answers 400; then it reads `after`.
fn pause_race(after: &'static str, empty_body: bool) -> TlsFake {
    let posted = std::sync::atomic::AtomicBool::new(false);
    serve(move |rec| {
        use std::sync::atomic::Ordering::SeqCst;
        if rec.method == "POST" {
            posted.store(true, SeqCst);
            let body = if empty_body {
                ""
            } else {
                r#"{"message":"only a running rollout can be paused"}"#
            };
            return Reply::status(400, body);
        }
        let state = if posted.load(SeqCst) {
            after
        } else {
            "running"
        };
        json_reply(200, &json!({"id": 5, "name": "wave-a", "status": state}))
    })
}

#[test]
fn a_pause_that_races_a_halt_exits_0_and_any_other_400_exits_1() {
    for empty_body in [false, true] {
        let fake = pause_race("paused", empty_body);
        run(&fake, &["rollouts", "pause", "5"])
            .assert()
            .success()
            .stdout("rollout 5 (wave-a) is already paused: nothing to do\n");
        assert_eq!(posts(&fake), ["/rest/v1/rollouts/5/pause"]);
    }

    for (after, empty_body) in [
        ("running", false),
        ("finished", false),
        ("running", true),
        ("finished", true),
    ] {
        let fake = pause_race(after, empty_body);
        run(&fake, &["rollouts", "pause", "5"])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(format!(
                "rollout 5 is {after}, not paused"
            )))
            .stderr(predicate::str::contains("HTTP 400"));
        assert_eq!(posts(&fake), ["/rest/v1/rollouts/5/pause"], "{after}");
    }
}

#[test]
fn a_lost_start_answer_is_sent_once_and_exits_1_with_the_hint() {
    let fake = serve(|rec| {
        if rec.method == "POST" {
            Reply::Drop
        } else {
            json_reply(200, &json!({"id": 5, "name": "wave-a", "status": "ready"}))
        }
    });
    run(&fake, &["rollouts", "start", "5", "--confirm", "wave-a"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("fleet rollouts show 5"));
    assert_eq!(posts(&fake).len(), 1);
}

// ---- usage, credentials, connection ---------------------------------------------------------

#[test]
fn usage_errors_exit_2_before_any_connection() {
    let fake = world("ready", vec![], 204);
    for args in [
        vec!["rollouts", "show", "x"],
        vec!["rollouts", "show", "-1"],
        vec!["rollouts", "show", "99999999999999999999"],
        vec!["rollouts", "show"],
        vec!["rollouts", "start", "5"],
        vec!["rollouts", "resume", "5"],
        vec!["rollouts", "pause", ""],
        vec!["rollouts", "bogus"],
    ] {
        let url = fake.url();
        let mut all = args.clone();
        all.extend(["--mgmt-url", &url]);
        fleet(&all).assert().code(2).stdout("");
    }
    assert!(fake.requests().is_empty());
}

#[test]
fn rejected_credentials_exit_4_on_the_first_401() {
    let fake = serve(|_| Reply::status(401, ""));
    run(&fake, &["rollouts", "start", "5", "--confirm", "wave-a"])
        .assert()
        .code(4);
    assert_eq!(fake.requests().len(), 1);
}

#[test]
fn an_unreachable_backend_exits_3() {
    let (url, _guard) = closed_url();
    let mut c = fleet(&["rollouts", "list", "--mgmt-url", &url]);
    with_creds(&mut c);
    c.assert().code(3).stdout("");
}

#[test]
fn the_secret_never_reaches_stdout_or_stderr() {
    let fake = world("ready", vec![], 204);
    for args in [
        vec!["rollouts", "list"],
        vec!["rollouts", "show", "5"],
        vec!["rollouts", "start", "5", "--confirm", "wave-a"],
    ] {
        run(&fake, &args)
            .assert()
            .success()
            .stdout(predicate::str::contains(PASSWORD).not())
            .stderr(predicate::str::contains(PASSWORD).not());
    }
}

// ---- contract guards ------------------------------------------------------------------------

#[test]
fn each_command_hits_only_its_standard_rollout_routes_with_the_expected_methods() {
    type Case = (
        &'static str,
        Vec<&'static str>,
        Vec<(&'static str, &'static str)>,
    );
    let cases: Vec<Case> = vec![
        (
            "running",
            vec!["rollouts", "list"],
            vec![("GET", "/rest/v1/rollouts")],
        ),
        (
            "running",
            vec!["rollouts", "show", "5"],
            vec![
                ("GET", "/rest/v1/rollouts/5"),
                ("GET", "/rest/v1/rollouts/5/deploygroups"),
            ],
        ),
        (
            "ready",
            vec!["rollouts", "start", "5", "--confirm", "wave-a"],
            vec![
                ("GET", "/rest/v1/rollouts/5"),
                ("POST", "/rest/v1/rollouts/5/start"),
            ],
        ),
        (
            "running",
            vec!["rollouts", "pause", "5"],
            vec![
                ("GET", "/rest/v1/rollouts/5"),
                ("POST", "/rest/v1/rollouts/5/pause"),
            ],
        ),
        (
            "paused",
            vec!["rollouts", "resume", "5", "--confirm", "wave-a:g"],
            vec![
                ("GET", "/rest/v1/rollouts/5"),
                ("GET", "/rest/v1/rollouts/5/deploygroups"),
                ("POST", "/rest/v1/rollouts/5/resume"),
            ],
        ),
    ];
    for (state, args, want) in cases {
        let fake = world(
            state,
            vec![group(1, "c", "finished"), group(2, "g", "ready")],
            204,
        );
        run(&fake, &args).assert().success();
        let got: Vec<(String, String)> = seen(&fake)
            .into_iter()
            .map(|(m, t)| (m, t.split('?').next().unwrap_or_default().to_string()))
            .collect();
        let want: Vec<(String, String)> = want
            .into_iter()
            .map(|(m, t)| (m.to_string(), t.to_string()))
            .collect();
        assert_eq!(got, want, "{args:?}");
        for r in fake.requests() {
            let query_ok = r.target.split_once('?').is_none_or(|(_, q)| {
                q.split('&')
                    .all(|kv| kv.starts_with("offset=") || kv.starts_with("limit="))
            });
            assert!(query_ok, "{}", r.target);
            assert!(!r.target.contains("force"), "{}", r.target);
        }
    }
}

#[test]
fn help_names_the_confirm_formats_and_the_halt_rule() {
    fleet(&["rollouts", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("show"))
        .stdout(predicate::str::contains("resume"));
    fleet(&["rollouts", "show", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("errors * 100 > limit * targets"));
    fleet(&["rollouts", "start", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ROLLOUT-NAME"));
    fleet(&["rollouts", "resume", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("<rollout-name>:<group-name>"))
        .stdout(predicate::str::contains("id order"));
}

// ---- create ---------------------------------------------------------------------------------

const CREATE: [&str; 18] = [
    "rollouts",
    "create",
    "--name",
    "wave-1",
    "--bundle",
    "clock-1.2@1.2.0",
    "--group",
    "canary:dev-a1",
    "--group",
    "rest:dev-a2,dev-a3",
    "--success-threshold",
    "100",
    "--error-threshold",
    "20",
    "--success-action",
    "nextgroup",
    "--confirm",
    "wave-1:clock-1.2@1.2.0",
];

fn create_args(replace: &[(&str, &str)]) -> Vec<String> {
    let mut a: Vec<String> = CREATE.iter().map(|s| s.to_string()).collect();
    for (flag, value) in replace {
        let i = a.iter().position(|x| x == flag).expect("flag");
        a[i + 1] = value.to_string();
    }
    a
}

fn bundle_row(chip: Option<&str>, bound: Option<&str>) -> Value {
    json!({
        "id": 7, "name": "clock-1.2", "version": "1.2.0", "chip": chip, "artifacts": 1,
        "sizeBytes": null, "sha256": null, "createdAt": 1_795_342_500_000u64,
        "boundTarget": bound, "deletedAt": null, "assignedTo": 0, "installedOn": 0,
        "openActions": 0, "rollouts": 0, "downgrade": false, "deletable": true, "blockedBy": []
    })
}

/// What the backend holds for a create; a test changes one thing and the rest stays healthy.
#[derive(Clone)]
struct Backend {
    rows: Vec<Value>,
    devices: Vec<(&'static str, Option<&'static str>)>,
    sets: Vec<Value>,
    rollouts: Vec<Value>,
    /// Devices whose target view shows an open action.
    pending: Vec<&'static str>,
    created: (u16, Value),
}

fn backend() -> Backend {
    Backend {
        rows: vec![bundle_row(Some("esp32c6"), None)],
        devices: vec![
            ("dev-a1", Some("esp32c6")),
            ("dev-a2", Some("esp32c6")),
            ("dev-a3", Some("esp32c6")),
        ],
        sets: vec![],
        rollouts: vec![json!({"id": 3, "name": "older", "status": "finished"})],
        pending: vec![],
        created: (
            201,
            json!({"id": 12, "name": "wave-1", "status": "ready", "distributionSetId": 31}),
        ),
    }
}

fn answer(b: &Backend, rec: &Recorded) -> Reply {
    let path = rec.target.split('?').next().unwrap_or_default();
    match (rec.method.as_str(), path) {
        ("GET", "/rest/v1/fleet/bundles") => json_reply(
            200,
            &json!({"now": 1_795_342_530_000u64, "usedBytes": 1, "maxBytes": 100, "count": 1,
                    "maxCount": 64, "total": b.rows.len(), "nextAfter": null, "bundles": b.rows}),
        ),
        ("GET", "/rest/v1/rollouts") => page(&b.rollouts),
        ("GET", "/rest/v1/distributionsets") => json_reply(
            200,
            &json!({"content": b.sets, "total": b.sets.len(), "size": b.sets.len()}),
        ),
        ("POST", "/rest/v1/distributionsets") => json_reply(
            201,
            &json!([{"id": 31, "name": "clock-1.2", "version": "1.2.0"}]),
        ),
        ("POST", "/rest/v1/rollouts") => json_reply(b.created.0, &b.created.1),
        ("GET", p) => {
            let rest = p.strip_prefix("/rest/v1/targets/").unwrap_or_default();
            let (id, attributes) = match rest.strip_suffix("/attributes") {
                Some(id) => (id, true),
                None => (rest, false),
            };
            match b.devices.iter().find(|(d, _)| *d == id) {
                None => Reply::status(404, ""),
                Some((_, chip)) if attributes => {
                    json_reply(200, &chip.map_or(json!({}), |c| json!({"chip": c})))
                }
                Some(_) => {
                    let status = if b.pending.contains(&id) {
                        "pending"
                    } else {
                        "in_sync"
                    };
                    json_reply(200, &json!({"controllerId": id, "updateStatus": status}))
                }
            }
        }
        _ => Reply::status(404, ""),
    }
}

fn create_backend(b: Backend) -> TlsFake {
    serve(move |rec| answer(&b, rec))
}

fn writes(fake: &TlsFake) -> Vec<(String, String)> {
    seen(fake).into_iter().filter(|(m, _)| m != "GET").collect()
}

fn run_create(fake: &TlsFake, replace: &[(&str, &str)]) -> Command {
    let args = create_args(replace);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run(fake, &refs)
}

#[test]
fn create_reads_everything_then_writes_the_set_and_the_rollout_in_that_order() {
    let fake = create_backend(backend());
    let assert = run_create(&fake, &[]).assert().success();
    let out = assert.get_output();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "created rollout 12 (wave-1) from bundle clock-1.2@1.2.0 as set 31: state ready, not \
         started; start it with `fleet rollouts start 12 --confirm wave-1`\n"
    );
    let advice = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        advice.contains(
            "group canary (1 device): halts when more than 20% fail, i.e. at 1 failed device(s); \
             goes on when at least 100% finish, i.e. 1 device(s); then nextgroup"
        ),
        "{advice}"
    );
    assert!(
        advice.contains("group rest (2 devices): halts when more than 20% fail, i.e. at 1 failed"),
        "{advice}"
    );
    let order: Vec<(String, String)> = seen(&fake)
        .into_iter()
        .map(|(m, t)| (m, t.split('?').next().unwrap_or_default().to_string()))
        .collect();
    let tail: Vec<(&str, &str)> = order[order.len() - 3..]
        .iter()
        .map(|(m, p)| (m.as_str(), p.as_str()))
        .collect();
    assert_eq!(
        tail,
        [
            ("GET", "/rest/v1/distributionsets"),
            ("POST", "/rest/v1/distributionsets"),
            ("POST", "/rest/v1/rollouts"),
        ]
    );
    let reqs = fake.requests();
    let set_post = reqs
        .iter()
        .find(|r| r.method == "POST" && r.target == "/rest/v1/distributionsets")
        .expect("set create");
    let body: Value = serde_json::from_slice(&set_post.body).expect("json");
    assert_eq!(
        body,
        json!([{"name": "clock-1.2", "version": "1.2.0", "type": "os", "modules": [{"id": 7}]}])
    );
    let rollout_post = reqs.last().expect("last");
    assert_eq!(
        (rollout_post.method.as_str(), rollout_post.target.as_str()),
        ("POST", "/rest/v1/rollouts")
    );
    assert_eq!(
        rollout_post.header("content-type"),
        Some("application/json")
    );
    let body: Value = serde_json::from_slice(&rollout_post.body).expect("json");
    assert_eq!(body["distributionSetId"], 31);
    assert_eq!(body["type"], "forced");
    assert_eq!(
        body["targetFilterQuery"],
        "controllerId==dev-a1,controllerId==dev-a2,controllerId==dev-a3"
    );
    assert_eq!(
        body["groups"][0]["name"], "canary",
        "the first group is the canary"
    );
    assert_eq!(
        body["groups"][1]["targetFilterQuery"],
        "controllerId==dev-a2,controllerId==dev-a3"
    );
    assert_eq!(body["errorCondition"]["expression"], "20");
    assert_eq!(body["successAction"]["action"], "NEXTGROUP");
}

#[test]
fn a_canary_pause_is_sent_on_the_first_group_only_and_shown_in_the_plan() {
    let fake = create_backend(backend());
    let mut args = create_args(&[]);
    args.extend(["--canary-success-action".to_string(), "pause".to_string()]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let assert = run(&fake, &refs).assert().success();
    let advice = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();
    assert!(
        advice.contains("group canary (1 device)") && advice.contains("1 device(s); then pause"),
        "{advice}"
    );
    assert!(advice.contains("2 device(s); then nextgroup"), "{advice}");
    let reqs = fake.requests();
    let post = reqs.last().expect("last");
    let body: Value = serde_json::from_slice(&post.body).expect("json");
    assert_eq!(body["groups"][0]["successAction"]["action"], "PAUSE");
    assert_eq!(body["groups"][1]["successAction"]["action"], "NEXTGROUP");
    assert_eq!(body["successAction"]["action"], "NEXTGROUP");
}

#[test]
fn a_pause_on_the_last_group_exits_2_before_any_connection() {
    let fake = create_backend(backend());
    let url = fake.url();
    let one_group = |replace: &[(&str, &str)], extra: &[(&str, &str)]| {
        let mut a = create_args(&[("--group", "only:dev-a1")]);
        for (flag, value) in replace {
            let i = a.iter().position(|x| x == flag).expect("flag");
            a[i + 1] = value.to_string();
        }
        let rest = a
            .iter()
            .rposition(|x| x == "rest:dev-a2,dev-a3")
            .expect("rest");
        // Drop the second `--group <spec>` pair.
        a.drain(rest - 1..=rest);
        for (f, v) in extra {
            a.extend([f.to_string(), v.to_string()]);
        }
        a
    };
    let bad: Vec<(Vec<String>, &str)> = vec![
        (create_args(&[("--success-action", "pause")]), "rest"),
        (
            one_group(&[], &[("--canary-success-action", "pause")]),
            "only",
        ),
        // A wrong --confirm too: the pause refusal comes before the --confirm check.
        (
            one_group(
                &[("--success-action", "pause"), ("--confirm", "wrong")],
                &[],
            ),
            "only",
        ),
    ];
    for (mut args, group) in bad {
        args.extend(["--mgmt-url".to_string(), url.clone()]);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        fleet(&refs)
            .assert()
            .code(2)
            .stdout("")
            .stderr(predicate::str::contains(format!(
                "the last group {group} cannot end in a pause"
            )));
    }
    assert!(fake.requests().is_empty(), "no connection, no request");
}

#[test]
fn create_reuses_an_existing_set_and_writes_only_the_rollout() {
    let mut b = backend();
    b.sets =
        vec![json!({"id": 31, "name": "clock-1.2", "version": "1.2.0", "modules": [{"id": 7}]})];
    let fake = create_backend(b);
    run_create(&fake, &[]).assert().success();
    assert_eq!(
        writes(&fake),
        [("POST".to_string(), "/rest/v1/rollouts".to_string())]
    );
}

#[test]
fn every_create_refusal_exits_1_with_zero_writes() {
    type Tweak = fn(&mut Backend);
    let cases: Vec<(&str, Tweak, &str)> = vec![
        (
            "unknown bundle",
            |b| b.rows = vec![],
            "no live bundle clock-1.2@1.2.0",
        ),
        (
            "several bundles",
            |b| {
                b.rows = vec![bundle_row(Some("esp32c6"), None), {
                    let mut r = bundle_row(Some("esp32c6"), None);
                    r["id"] = json!(8);
                    r
                }]
            },
            "2 live bundles",
        ),
        (
            "bundle without chip",
            |b| b.rows = vec![bundle_row(None, None)],
            "has no chip",
        ),
        (
            "device has not reported a chip",
            |b| b.devices[0].1 = None,
            "dev-a1 has not reported its chip yet",
        ),
        (
            "wrong chip on the second device",
            |b| b.devices[1].1 = Some("esp32s3"),
            "dev-a2 reports chip esp32s3, the bundle is for esp32c6",
        ),
        (
            "unknown device",
            |b| b.devices.retain(|(d, _)| *d != "dev-a3"),
            "no target dev-a3 (group rest)",
        ),
        (
            "open action on a device",
            |b| b.pending = vec!["dev-a2"],
            "target dev-a2 has an open action",
        ),
        (
            "bound bundle, several devices",
            |b| b.rows = vec![bundle_row(Some("esp32c6"), Some("dev-a1"))],
            "a rollout of several devices cannot use it",
        ),
        (
            "name taken",
            |b| b.rollouts = vec![json!({"id": 3, "name": "wave-1", "status": "paused"})],
            "a rollout named wave-1 already exists",
        ),
    ];
    for (what, tweak, needle) in cases {
        let mut b = backend();
        tweak(&mut b);
        let fake = create_backend(b);
        run_create(&fake, &[])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(needle))
            .stderr(predicate::str::contains("halts when").not());
        assert!(writes(&fake).is_empty(), "{what}: {:?}", writes(&fake));
    }
}

#[test]
fn a_confirm_mismatch_makes_zero_connections_and_exits_1() {
    let fake = create_backend(backend());
    for wrong in [
        "wave-1:clock-1.2@1.2.1",
        "wave-2:clock-1.2@1.2.0",
        "wave-1",
        "",
    ] {
        run_create(&fake, &[("--confirm", wrong)])
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("needs wave-1:clock-1.2@1.2.0"));
    }
    assert!(fake.requests().is_empty());
}

#[test]
fn create_usage_errors_exit_2_before_any_connection_and_never_echo_the_value() {
    let fake = create_backend(backend());
    let url = fake.url();
    let bad: Vec<Vec<String>> = vec![
        create_args(&[("--bundle", "no-version")]),
        create_args(&[("--bundle", "a;b@1")]),
        create_args(&[("--name", "has space")]),
        create_args(&[("--name", &"n".repeat(65))]),
        create_args(&[("--success-threshold", "101")]),
        create_args(&[("--success-action", "force")]),
        // duplicate group name, duplicate device across groups
        create_args(&[("--group", "rest:dev-a2")])
            .into_iter()
            .chain(["--group".into(), "rest:dev-a9".into()])
            .collect(),
        create_args(&[])
            .into_iter()
            .chain(["--group".into(), "x:dev-a1".into()])
            .collect(),
        create_args(&[("--group", "canary:")]),
        create_args(&[("--group", "canary:Dev-A1")]),
        create_args(&[("--group", "canary")]),
        // missing required options
        CREATE[..CREATE.len() - 2]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    ];
    for mut args in bad {
        args.extend(["--mgmt-url".to_string(), url.clone()]);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        fleet(&refs).assert().code(2).stdout("");
    }
    // The cross-argument errors come from our own text and do not echo the value.
    let mut dup = create_args(&[]);
    dup.extend([
        "--group".into(),
        "x:dev-a1".into(),
        "--mgmt-url".into(),
        url.clone(),
    ]);
    let refs: Vec<&str> = dup.iter().map(String::as_str).collect();
    fleet(&refs)
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--group lists a device twice"))
        .stderr(predicate::str::contains("dev-a1").not());
    assert!(fake.requests().is_empty());
}

#[test]
fn a_filter_over_the_backends_1024_bytes_exits_2_before_any_connection() {
    let fake = create_backend(backend());
    let url = fake.url();
    // 42 ids of 11 bytes: a filter of 42 * 25 - 1 = 1049 bytes, over the 1024 limit.
    let devices: Vec<String> = (0..42).map(|i| format!("dev-{i:07}")).collect();
    let group = format!("big:{}", devices.join(","));
    let mut args = create_args(&[("--group", &group)]);
    // The second group shrinks to one device so only the first group is over the limit.
    let rest = args
        .iter()
        .rposition(|a| a == "rest:dev-a2,dev-a3")
        .expect("rest");
    args[rest] = "rest:dev-a2".to_string();
    args.extend(["--mgmt-url".to_string(), url]);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    fleet(&refs)
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains("1024-byte limit"))
        .stderr(predicate::str::contains("needs fewer devices"))
        .stderr(predicate::str::contains("dev-0000000").not());
    assert!(fake.requests().is_empty());
}

#[test]
fn a_lost_rollout_answer_exits_1_with_the_hint_and_is_sent_once() {
    let b = backend();
    let fake = serve(move |rec| {
        if rec.method == "POST" && rec.target == "/rest/v1/rollouts" {
            Reply::Drop
        } else {
            answer(&b, rec)
        }
    });
    run_create(&fake, &[])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("check `fleet rollouts list`"));
    let rollout_posts = writes(&fake)
        .into_iter()
        .filter(|(_, t)| t == "/rest/v1/rollouts")
        .count();
    assert_eq!(rollout_posts, 1);
}

#[test]
fn a_lost_set_create_answer_exits_1_sends_no_rollout_and_asks_once() {
    let b = backend();
    let fake = serve(move |rec| {
        if rec.method == "POST" && rec.target == "/rest/v1/distributionsets" {
            Reply::Drop
        } else {
            answer(&b, rec)
        }
    });
    run_create(&fake, &[])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("reuses an existing set"));
    assert_eq!(
        writes(&fake),
        [("POST".to_string(), "/rest/v1/distributionsets".to_string())]
    );
}

#[test]
fn create_credentials_and_connection_failures_use_the_fleet_exit_codes() {
    let fake = serve(|_| Reply::status(401, ""));
    run_create(&fake, &[]).assert().code(4);
    assert_eq!(fake.requests().len(), 1, "stops at the first 401");

    let (url, _guard) = closed_url();
    let args = create_args(&[]);
    let mut all: Vec<&str> = args.iter().map(String::as_str).collect();
    all.extend(["--mgmt-url", &url]);
    let mut c = fleet(&all);
    with_creds(&mut c);
    c.assert().code(3).stdout("");
}

#[test]
fn create_never_prints_the_password() {
    let fake = create_backend(backend());
    run_create(&fake, &[])
        .assert()
        .success()
        .stdout(predicate::str::contains(PASSWORD).not())
        .stderr(predicate::str::contains(PASSWORD).not());
}

#[test]
fn create_hits_only_its_routes_with_the_expected_methods_and_nothing_else_under_fleet() {
    for existing in [false, true] {
        let mut b = backend();
        if existing {
            b.sets = vec![
                json!({"id": 31, "name": "clock-1.2", "version": "1.2.0", "modules": [{"id": 7}]}),
            ];
        }
        let fake = create_backend(b);
        run_create(&fake, &[]).assert().success();
        let mut expected_posts = vec!["/rest/v1/rollouts"];
        if !existing {
            expected_posts.insert(0, "/rest/v1/distributionsets");
        }
        let mut posts = Vec::new();
        for (method, target) in seen(&fake) {
            let path = target.split('?').next().unwrap_or_default().to_string();
            assert!(!target.contains("force"), "{target}");
            match method.as_str() {
                "GET" => {
                    let allowed = matches!(
                        path.as_str(),
                        "/rest/v1/fleet/bundles"
                            | "/rest/v1/rollouts"
                            | "/rest/v1/distributionsets"
                            | "/rest/v1/targets/dev-a1"
                            | "/rest/v1/targets/dev-a1/attributes"
                            | "/rest/v1/targets/dev-a2"
                            | "/rest/v1/targets/dev-a2/attributes"
                            | "/rest/v1/targets/dev-a3"
                            | "/rest/v1/targets/dev-a3/attributes"
                    );
                    assert!(allowed, "GET {path}");
                }
                "POST" => posts.push(path),
                other => panic!("{other} {path}"),
            }
        }
        assert_eq!(
            posts, expected_posts,
            "exactly the standard writes, in order"
        );
        // Nothing under /rest/v1/fleet/ except the bundle listing, and that is a read.
        assert!(
            seen(&fake)
                .iter()
                .filter(|(_, t)| t.starts_with("/rest/v1/fleet/"))
                .all(|(m, t)| m == "GET" && t.starts_with("/rest/v1/fleet/bundles?")),
            "{:?}",
            seen(&fake)
        );
        // Each device is read once, a target and then its attributes.
        for d in ["dev-a1", "dev-a2", "dev-a3"] {
            let n = seen(&fake)
                .iter()
                .filter(|(_, t)| t.starts_with(&format!("/rest/v1/targets/{d}")))
                .count();
            assert_eq!(n, 2, "{d}");
        }
    }
}

#[test]
fn create_help_names_the_confirm_format_and_the_halt_rule() {
    fleet(&["rollouts", "create", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "<rollout-name>:<bundle-name>@<version>",
        ))
        .stdout(predicate::str::contains("MORE THAN --error-threshold"))
        .stdout(predicate::str::contains("AT LEAST --success-threshold"))
        .stdout(predicate::str::contains("--bundle <NAME@VERSION>"))
        .stdout(predicate::str::contains("the first is the canary"));
}

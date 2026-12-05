//! `fleet assign` through the real binary against a recording fake backend (TLS 1.3 on
//! 127.0.0.1), and the per-command route allow-list (ADR-008): the older commands stay on the
//! standard hawkBit routes, only the new ones may use `/rest/v1/fleet/*`.
//!
//! Contract 1: one exit code per class. Contract 4: every refusal comes before the first write,
//! shown by the recorded request list.
#![cfg(unix)]

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::{Value, json};
use std::net::TcpListener;
use std::sync::{Mutex, MutexGuard};

mod support;
use support::tls_fake::{Options, Recorded, Reply, TlsFake, shared_root_cert_path};

const USER: &str = "tester";
const PASSWORD: &str = "pw-secret-0123456789";
const CONF: &str = "dev-a1:clock-1.2@1.2.0";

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

fn json_reply(status: u16, body: &Value) -> Reply {
    Reply::Answer {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.to_string(),
    }
}

fn row(id: u64, chip: Option<&str>) -> Value {
    json!({
        "id": id, "name": "clock-1.2", "version": "1.2.0", "chip": chip, "artifacts": 1,
        "sizeBytes": null, "sha256": null, "createdAt": 1_795_342_500_000u64,
        "boundTarget": null, "deletedAt": null, "assignedTo": 0, "installedOn": 0,
        "openActions": 0, "rollouts": 0, "downgrade": false, "deletable": true,
        "blockedBy": []
    })
}

/// A backend that holds bundle 7 (chip `bundle_chip`) and the device `dev-a1`.
fn backend(bundle_chip: Option<&'static str>, update_status: &'static str) -> TlsFake {
    serve(move |rec| {
        let path = rec.target.split('?').next().unwrap_or_default();
        match (rec.method.as_str(), path) {
            ("GET", "/rest/v1/fleet/bundles") => json_reply(
                200,
                &json!({
                    "now": 1_795_342_530_000u64, "usedBytes": 1, "maxBytes": 100, "count": 1,
                    "maxCount": 64, "total": 1, "nextAfter": null,
                    "bundles": [row(7, bundle_chip)]
                }),
            ),
            ("GET", "/rest/v1/targets/dev-a1") => {
                json_reply(200, &json!({"updateStatus": update_status}))
            }
            ("GET", "/rest/v1/targets/dev-a1/attributes") => {
                json_reply(200, &json!({"chip": "esp32c6"}))
            }
            ("GET", "/rest/v1/distributionsets") => {
                json_reply(200, &json!({"content": [], "total": 0}))
            }
            ("POST", "/rest/v1/distributionsets") => json_reply(
                201,
                &json!([{"id": 31, "name": "clock-1.2", "version": "1.2.0"}]),
            ),
            ("POST", "/rest/v1/targets/dev-a1/assignedDS") => json_reply(
                200,
                &json!({"assigned": 1, "alreadyAssigned": 0, "assignedActions": [{"id": 55}]}),
            ),
            ("GET", "/rest/v1/targets/dev-a1/assignedDS") => json_reply(200, &json!({"id": 31})),
            _ => Reply::status(404, ""),
        }
    })
}

fn writes(fake: &TlsFake) -> usize {
    fake.requests().iter().filter(|r| r.method != "GET").count()
}

#[test]
fn an_assignment_runs_the_steps_and_prints_one_line() {
    let fake = backend(Some("esp32c6"), "in_sync");
    let mut c = fleet(&["assign", "7", "--confirm", CONF, "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c.assert()
        .success()
        .stdout("assigned bundle 7 (clock-1.2@1.2.0) to dev-a1: set 31, action 55\n");
    let order: Vec<String> = fake
        .requests()
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r.method,
                r.target.split('?').next().unwrap_or_default()
            )
        })
        .collect();
    assert_eq!(
        order,
        [
            "GET /rest/v1/fleet/bundles",
            "GET /rest/v1/targets/dev-a1",
            "GET /rest/v1/targets/dev-a1/attributes",
            "GET /rest/v1/distributionsets",
            "POST /rest/v1/distributionsets",
            "POST /rest/v1/targets/dev-a1/assignedDS",
            "GET /rest/v1/targets/dev-a1/assignedDS",
        ]
    );
}

#[test]
fn a_target_flag_naming_the_confirmed_device_is_accepted() {
    let fake = backend(Some("esp32c6"), "in_sync");
    let mut c = fleet(&[
        "assign",
        "--target",
        "dev-a1",
        "--confirm",
        CONF,
        "--mgmt-url",
        &fake.url(),
    ]);
    with_creds(&mut c);
    c.assert().success();
}

#[test]
fn refusals_exit_1_and_make_no_write() {
    for (chip, status, confirm, want) in [
        (None, "in_sync", CONF, "has no chip"),
        (Some("esp32c6"), "pending", CONF, "open action"),
        (
            Some("esp32c6"),
            "in_sync",
            "dev-a1:clock-1.2@9.9.9",
            "--confirm does not match",
        ),
    ] {
        let fake = backend(chip, status);
        let mut c = fleet(&[
            "assign",
            "7",
            "--confirm",
            confirm,
            "--mgmt-url",
            &fake.url(),
        ]);
        with_creds(&mut c);
        c.assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(want));
        assert_eq!(writes(&fake), 0, "{want}");
    }
}

#[test]
fn usage_errors_exit_2_before_any_connection_and_do_not_echo_the_value() {
    let (url, _guard) = closed_url();
    for (args, want) in [
        (
            vec!["assign", "7", "--confirm", "hostile-value"],
            "--confirm is not valid",
        ),
        (
            vec!["assign", "7", "--confirm", CONF, "--target", "dev-b2"],
            "--target names another device than --confirm",
        ),
        (
            vec!["assign", "7", "--confirm", CONF, "--target", "Bad Id"],
            "--target is not a valid controller id",
        ),
    ] {
        let mut all = args.clone();
        all.extend(["--mgmt-url", &url]);
        let mut c = fleet(&all);
        with_creds(&mut c);
        c.assert()
            .code(2)
            .stderr(predicate::str::contains(want))
            .stderr(predicate::str::contains("hostile-value").not())
            .stderr(predicate::str::contains("Bad Id").not());
    }
    // The bundle id is digits only, and --confirm is required.
    fleet(&["assign", "x7", "--confirm", CONF]).assert().code(2);
    fleet(&["assign", "7"]).assert().code(2);
}

#[test]
fn credentials_rejected_exits_4_and_an_unreachable_backend_exits_3() {
    let fake = serve(|_| Reply::status(401, ""));
    let mut c = fleet(&["assign", "7", "--confirm", CONF, "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c.assert().code(4);
    assert_eq!(writes(&fake), 0);

    let (url, _guard) = closed_url();
    let mut c = fleet(&["assign", "7", "--confirm", CONF, "--mgmt-url", &url]);
    with_creds(&mut c);
    c.assert().code(3);
}

#[test]
fn a_lost_assignment_answer_exits_1_with_the_hint_and_is_sent_once() {
    let fake = serve(|rec| {
        let path = rec.target.split('?').next().unwrap_or_default();
        match (rec.method.as_str(), path) {
            ("GET", "/rest/v1/fleet/bundles") => json_reply(
                200,
                &json!({
                    "now": 1u64, "usedBytes": 1, "maxBytes": 100, "count": 1, "maxCount": 64,
                    "total": 1, "nextAfter": null, "bundles": [row(7, Some("esp32c6"))]
                }),
            ),
            ("GET", "/rest/v1/targets/dev-a1") => {
                json_reply(200, &json!({"updateStatus": "in_sync"}))
            }
            ("GET", "/rest/v1/targets/dev-a1/attributes") => {
                json_reply(200, &json!({"chip": "esp32c6"}))
            }
            ("GET", "/rest/v1/distributionsets") => json_reply(
                200,
                &json!({"content": [{"id": 31, "name": "clock-1.2", "version": "1.2.0",
                                      "modules": [{"id": 7}]}], "total": 1}),
            ),
            ("POST", _) => Reply::Drop,
            _ => Reply::status(404, ""),
        }
    });
    let mut c = fleet(&["assign", "7", "--confirm", CONF, "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stderr(predicate::str::contains("check `fleet devices`"));
    assert_eq!(writes(&fake), 1);
}

#[test]
fn assign_help_names_the_confirm_format_and_the_refusals() {
    fleet(&["assign", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("<device>:<name>@<version>"))
        .stdout(predicate::str::contains("before the first write"));
}

// ---- the per-command route allow-list -------------------------------------------------------

/// A hawkBit-like fake: standard routes answer empty pages, the backend's own routes answer 404,
/// so a command that strays onto `/rest/v1/fleet/` is visible in the record.
fn standard_only_backend() -> TlsFake {
    serve(|rec| {
        if rec.target.starts_with("/rest/v1/fleet/") {
            Reply::status(404, "")
        } else {
            json_reply(200, &json!({"size": 0, "total": 0, "content": []}))
        }
    })
}

fn paths(fake: &TlsFake) -> Vec<String> {
    fake.requests().into_iter().map(|r| r.target).collect()
}

#[test]
fn the_older_commands_use_standard_hawkbit_routes_only() {
    let commands: [&[&str]; 5] = [
        &["next-version", "idf_c3_watchtower_spiel"],
        &["devices"],
        &["devices", "--details"],
        &["actions", "dev-a1"],
        &["actions", "dev-a1", "--action", "5"],
    ];
    for args in commands {
        let fake = standard_only_backend();
        let mut all: Vec<&str> = args.to_vec();
        let url = fake.url();
        all.extend(["--mgmt-url", &url]);
        let mut c = fleet(&all);
        with_creds(&mut c);
        c.assert().success();
        let seen = paths(&fake);
        assert!(!seen.is_empty(), "{args:?} made no request");
        assert!(
            seen.iter()
                .all(|p| p.starts_with("/rest/v1/") && !p.starts_with("/rest/v1/fleet/")),
            "{args:?}: {seen:?}"
        );
    }
}

#[test]
fn assign_uses_the_standard_routes_and_the_bundle_listing_only() {
    let fake = backend(Some("esp32c6"), "in_sync");
    let mut c = fleet(&["assign", "7", "--confirm", CONF, "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c.assert().success();
    for p in paths(&fake) {
        let path = p.split('?').next().unwrap_or_default().to_string();
        assert!(
            path == "/rest/v1/fleet/bundles"
                || path.starts_with("/rest/v1/targets/")
                || path == "/rest/v1/distributionsets",
            "{p}"
        );
        assert!(
            !path.starts_with("/rest/v1/fleet/") || path == "/rest/v1/fleet/bundles",
            "{p}"
        );
    }
}

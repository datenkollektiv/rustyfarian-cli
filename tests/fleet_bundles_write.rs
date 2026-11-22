//! `fleet bundles delete` and `fleet bundles push` against a fake backend (TLS 1.3 on 127.0.0.1,
//! see `support/tls_fake.rs`). Ported from the behaviour of the fleet backend's operator CLI.
//!
//! Contract 3 and 4 hold here: a write is sent once and never retried, and every refusal comes
//! before the first write (a recording fake asserts it). Contract 1: one case per exit class.
#![cfg(unix)]

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::{Value, json};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

mod support;
use support::tls_fake::{Options, Recorded, Reply, TlsFake, shared_root_cert_path};

/// base64("tester:pw-secret-0123456789")
const AUTH: &str = "Basic dGVzdGVyOnB3LXNlY3JldC0wMTIzNDU2Nzg5";
const USER: &str = "tester";
const PASSWORD: &str = "pw-secret-0123456789";
const BUNDLES: &str = "/rest/v1/fleet/bundles";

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

fn json_reply(status: u16, body: &str) -> Reply {
    Reply::Answer {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.to_string(),
    }
}

fn methods_and_targets(fake: &TlsFake) -> Vec<(String, String)> {
    fake.requests()
        .into_iter()
        .map(|r| (r.method, r.target))
        .collect()
}

fn writes(fake: &TlsFake) -> usize {
    fake.requests().iter().filter(|r| r.method != "GET").count()
}

// ---- delete ---------------------------------------------------------------------------------

fn row(id: u64, name: &str, version: &str, deleted: bool) -> Value {
    json!({
        "id": id, "name": name, "version": version, "chip": null, "artifacts": 1,
        "sizeBytes": null, "sha256": null, "createdAt": 1_795_342_500_000u64,
        "boundTarget": null, "deletedAt": if deleted { json!(1_795_342_520_000u64) } else { Value::Null },
        "assignedTo": 0, "installedOn": 0, "openActions": 0, "rollouts": 0,
        "downgrade": false, "deletable": true, "blockedBy": []
    })
}

fn view(rows: Vec<Value>, next_after: Option<u64>) -> String {
    json!({
        "now": 1_795_342_530_000u64, "usedBytes": 1, "maxBytes": 100, "count": 1,
        "maxCount": 64, "total": 1, "nextAfter": next_after, "bundles": rows
    })
    .to_string()
}

/// A backend with these rows on one page; DELETE answers `delete_status`.
fn delete_backend(rows: Vec<Value>, delete_status: u16, delete_body: &'static str) -> TlsFake {
    let page = view(rows, None);
    serve(move |rec| {
        if rec.header("authorization") != Some(AUTH) {
            return Reply::status(401, "");
        }
        match rec.method.as_str() {
            "GET" => json_reply(200, &page),
            "DELETE" if delete_status == 204 => Reply::status(204, ""),
            "DELETE" => json_reply(delete_status, delete_body),
            _ => Reply::status(405, ""),
        }
    })
}

fn delete(fake: &TlsFake, id: &str, confirm: &str) -> Command {
    let mut c = fleet(&[
        "bundles",
        "delete",
        id,
        "--confirm",
        confirm,
        "--mgmt-url",
        &fake.url(),
    ]);
    with_creds(&mut c);
    c
}

#[test]
fn delete_reads_the_listing_then_deletes_and_prints_one_line() {
    let fake = delete_backend(vec![row(12, "clock-1.2", "1.2.0", false)], 204, "");
    delete(&fake, "12", "clock-1.2@1.2.0")
        .assert()
        .success()
        .stdout("deleted bundle 12: clock-1.2@1.2.0\n");
    assert_eq!(
        methods_and_targets(&fake),
        vec![
            (
                "GET".to_string(),
                format!("{BUNDLES}?limit=1000&deleted=true")
            ),
            ("DELETE".to_string(), format!("{BUNDLES}/12")),
        ]
    );
}

#[test]
fn delete_takes_its_confirmation_before_the_id() {
    let fake = delete_backend(vec![row(12, "clock-1.2", "1.2.0", false)], 204, "");
    let mut c = fleet(&[
        "bundles",
        "delete",
        "--confirm",
        "clock-1.2@1.2.0",
        "--mgmt-url",
        &fake.url(),
        "12",
    ]);
    with_creds(&mut c);
    c.assert().success();
}

#[test]
fn a_confirmation_that_differs_by_a_byte_sends_no_delete() {
    for wrong in [
        "Clock-1.2@1.2.0",
        "clock-1.2@1.2.0 ",
        " clock-1.2@1.2.0",
        "clock-1.2",
        "clock-1.2@1.2",
        "",
    ] {
        let fake = delete_backend(vec![row(12, "clock-1.2", "1.2.0", false)], 204, "");
        delete(&fake, "12", wrong)
            .assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(
                "--confirm does not match bundle 12, which is clock-1.2@1.2.0",
            ));
        assert_eq!(writes(&fake), 0, "{wrong:?}");
        assert_eq!(fake.requests().len(), 1, "only the read: {wrong:?}");
    }
}

#[test]
fn an_already_deleted_bundle_is_refused_without_a_write() {
    let fake = delete_backend(vec![row(9, "old-0.9", "0.9.0", true)], 204, "");
    delete(&fake, "9", "old-0.9@0.9.0")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "bundle 9 (old-0.9@0.9.0) is already deleted",
        ));
    assert_eq!(writes(&fake), 0);
}

#[test]
fn the_name_and_version_in_a_refusal_are_escaped() {
    let fake = delete_backend(vec![row(5, "n\u{1b}[2Jx", "1", false)], 204, "");
    let out = delete(&fake, "5", "nope")
        .assert()
        .code(1)
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8(out).expect("utf8");
    assert!(!text.contains('\u{1b}'), "{text:?}");
    assert!(text.contains("n\\u{1b}[2Jx@1"), "{text}");
}

#[test]
fn delete_follows_next_after_to_find_an_old_bundle() {
    let fake = serve(|rec| match rec.target.as_str() {
        t if t.ends_with("deleted=true") => {
            json_reply(200, &view(vec![row(30, "a", "1", false)], Some(30)))
        }
        t if t.ends_with("after=30") => {
            json_reply(200, &view(vec![row(7, "old", "2", false)], None))
        }
        _ if rec.method == "DELETE" => Reply::status(204, ""),
        _ => Reply::status(404, ""),
    });
    delete(&fake, "7", "old@2")
        .assert()
        .success()
        .stdout("deleted bundle 7: old@2\n");
    assert_eq!(
        methods_and_targets(&fake),
        vec![
            (
                "GET".to_string(),
                format!("{BUNDLES}?limit=1000&deleted=true")
            ),
            (
                "GET".to_string(),
                format!("{BUNDLES}?limit=1000&deleted=true&after=30")
            ),
            ("DELETE".to_string(), format!("{BUNDLES}/7")),
        ]
    );
}

#[test]
fn a_missing_id_is_named_and_the_page_cap_is_stated() {
    let fake = delete_backend(vec![row(1, "a", "1", false)], 204, "");
    delete(&fake, "99", "x@1")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "no bundle with id 99 was found in the listing",
        ));
    assert_eq!(writes(&fake), 0);

    // An endless chain of distinct cursors: the lookup stops at 20 pages and says so.
    let endless = serve(|rec| {
        let after = rec
            .target
            .split("after=")
            .nth(1)
            .and_then(|n| n.parse::<u64>().ok())
            .unwrap_or(1000);
        json_reply(
            200,
            &view(vec![row(after, "a", "1", false)], Some(after - 1)),
        )
    });
    delete(&endless, "5", "x@1")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "in the newest 20 pages of the listing",
        ));
    assert_eq!(endless.requests().len(), 20);
}

#[test]
fn a_refused_delete_carries_the_status_and_no_credentials() {
    let fake = delete_backend(
        vec![row(12, "clock-1.2", "1.2.0", false)],
        409,
        r#"{"message":"the bundle is still referenced: assigned"}"#,
    );
    delete(&fake, "12", "clock-1.2@1.2.0")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "HTTP 409: the bundle is still referenced: assigned",
        ))
        .stderr(predicate::str::contains(PASSWORD).not())
        .stderr(predicate::str::contains("dGVzdGVy").not());
}

#[test]
fn a_lost_delete_answer_is_sent_once_and_says_what_to_do() {
    let page = view(vec![row(12, "clock-1.2", "1.2.0", false)], None);
    let fake = serve(move |rec| {
        if rec.method == "GET" {
            json_reply(200, &page)
        } else {
            Reply::Drop
        }
    });
    delete(&fake, "12", "clock-1.2@1.2.0")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("no answer came"))
        .stderr(predicate::str::contains("fleet bundles --deleted"));
    assert_eq!(writes(&fake), 1, "a write is never retried");
}

#[test]
fn delete_exit_codes_one_per_class() {
    // 3: nothing listens.
    let (url, guard) = closed_url();
    let mut c = fleet(&[
        "bundles",
        "delete",
        "1",
        "--confirm",
        "a@1",
        "--mgmt-url",
        &url,
    ]);
    with_creds(&mut c);
    c.assert().code(3);
    // The closed port is no longer needed; `serve` takes the same lock.
    drop(guard);
    // 4: credentials rejected on the read.
    let denied = serve(|_| Reply::status(401, ""));
    delete(&denied, "1", "a@1").assert().code(4);
    assert_eq!(writes(&denied), 0);
    // 2: usage.
    for args in [
        vec!["bundles", "delete", "+4", "--confirm", "a@1"],
        vec!["bundles", "delete", "4.2", "--confirm", "a@1"],
        vec!["bundles", "delete", "x", "--confirm", "a@1"],
        vec![
            "bundles",
            "delete",
            "99999999999999999999999",
            "--confirm",
            "a@1",
        ],
        vec!["bundles", "delete", "4"],
        vec!["bundles", "delete", "--confirm", "a@1"],
    ] {
        fleet(&args).assert().code(2);
    }
}

#[test]
fn delete_never_connects_without_a_root() {
    let fake = delete_backend(vec![row(1, "a", "1", false)], 204, "");
    let mut c = fleet(&[
        "bundles",
        "delete",
        "1",
        "--confirm",
        "a@1",
        "--mgmt-url",
        &fake.url(),
    ]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD);
    c.assert()
        .code(1)
        .stderr(predicate::str::contains("FLEET_ROOT_CERT is not set"));
    assert!(fake.requests().is_empty());
}

// ---- push -----------------------------------------------------------------------------------

/// A complete bundle `<name>.bin` with its sidecars in `dir`.
fn bundle(dir: &Path, name: &str) -> PathBuf {
    let image = dir.join(format!("{name}.bin"));
    std::fs::write(&image, b"IMAGE").expect("image");
    for (suffix, text) in [
        (".sha256", "abc\n"),
        (".version", "1.2.0\n"),
        (".chip", "esp32c6\n"),
    ] {
        std::fs::write(dir.join(format!("{name}.bin{suffix}")), text).expect("sidecar");
    }
    image
}

/// A backend: GET of a target answers `target_status`, POST of a bundle answers `post`.
fn push_backend(target_status: u16, post: Reply) -> TlsFake {
    let post = std::sync::Mutex::new(Some(post));
    serve(move |rec| {
        if rec.header("authorization") != Some(AUTH) {
            return Reply::status(401, "");
        }
        match (rec.method.as_str(), rec.target.as_str()) {
            ("GET", t) if t.starts_with("/rest/v1/targets/") => {
                json_reply(target_status, r#"{"controllerId":"dev-a1"}"#)
            }
            ("POST", t) if t.starts_with(BUNDLES) => post
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
                .unwrap_or_else(|| Reply::status(500, "second POST")),
            _ => Reply::status(405, ""),
        }
    })
}

fn created(version: &str) -> Reply {
    json_reply(
        201,
        &json!({"id": 77, "name": "clock-1.2", "version": version}).to_string(),
    )
}

fn push(fake: &TlsFake, image: &Path, binding: &[&str]) -> Command {
    let mut args = vec!["bundles", "push", image.to_str().expect("utf8 path")];
    args.extend_from_slice(binding);
    let url = fake.url();
    args.extend_from_slice(&["--mgmt-url", &url]);
    let mut c = fleet(&args);
    with_creds(&mut c);
    c
}

#[test]
fn a_generic_push_sends_one_multipart_post_and_names_its_binding() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "clock-1.2");
    let fake = push_backend(200, created("1.2.0"));
    push(&fake, &image, &["--generic"])
        .assert()
        .success()
        .stdout("uploaded bundle: id 77, name clock-1.2, version 1.2.0, generic\n");
    let seen = fake.requests();
    assert_eq!(seen.len(), 1, "generic: no device lookup");
    let post = &seen[0];
    assert_eq!(post.method, "POST");
    assert_eq!(post.target, format!("{BUNDLES}?generic=true"));
    assert_eq!(
        post.header("content-type"),
        Some("multipart/form-data; boundary=rf-boundary-0")
    );
    let body = String::from_utf8(post.body.clone()).expect("ASCII body");
    assert_eq!(body.matches("filename=").count(), 4);
    for name in [
        "clock-1.2.bin",
        "clock-1.2.bin.sha256",
        "clock-1.2.bin.version",
        "clock-1.2.bin.chip",
    ] {
        assert!(body.contains(&format!("filename=\"{name}\"")), "{name}");
    }
    assert!(body.ends_with("\r\n--rf-boundary-0--\r\n"));
    assert_eq!(
        post.header("content-length").map(str::parse::<usize>),
        Some(Ok(post.body.len()))
    );
}

#[test]
fn a_bound_push_reads_the_device_first_and_escapes_what_the_server_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "clock-1.2");
    let fake = push_backend(200, created("1.2\u{1b}[2J.0"));
    push(&fake, &image, &["--target", "dev-a1"])
        .assert()
        .success()
        .stdout(
            "uploaded bundle: id 77, name clock-1.2, version 1.2\\u{1b}[2J.0, bound to dev-a1\n",
        );
    assert_eq!(
        methods_and_targets(&fake),
        vec![
            ("GET".to_string(), "/rest/v1/targets/dev-a1".to_string()),
            ("POST".to_string(), format!("{BUNDLES}?target=dev-a1")),
        ]
    );
}

#[test]
fn a_push_bound_to_a_device_that_is_not_enrolled_uploads_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let fake = push_backend(404, created("1"));
    push(&fake, &image, &["--target", "dev-a1"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("no enrolled device dev-a1:"))
        .stderr(predicate::str::contains("--generic"));
    assert_eq!(writes(&fake), 0);
}

#[test]
fn a_local_refusal_makes_no_connection() {
    let dir = tempfile::tempdir().expect("tempdir");
    let d = dir.path();
    let fake = push_backend(200, created("1"));
    let mut cases: Vec<(PathBuf, &str)> = Vec::new();

    let signed = bundle(d, "signed-1");
    std::fs::write(d.join("signed-1.bin.sig"), b"sig").expect("sig");
    cases.push((signed, "a signed bundle is not accepted here"));

    let nochip = bundle(d, "nochip-1");
    std::fs::remove_file(d.join("nochip-1.bin.chip")).expect("remove");
    cases.push((nochip, "nochip-1.bin.chip"));

    let big = bundle(d, "big-1");
    std::fs::write(&big, vec![1u8; 8 * 1024 * 1024 + 1]).expect("big");
    cases.push((big, "is larger than 8388608 bytes"));

    let long_sidecar = bundle(d, "side-1");
    std::fs::write(d.join("side-1.bin.version"), vec![b'1'; 129]).expect("sidecar");
    cases.push((long_sidecar, "is larger than 128 bytes"));

    let empty = bundle(d, "empty-1");
    std::fs::write(&empty, b"").expect("empty");
    cases.push((empty, "is empty"));

    let bad_name = d.join("a b.bin");
    std::fs::write(&bad_name, b"x").expect("bad");
    cases.push((bad_name, "bad bundle name"));

    cases.push((d.join("clock.img"), "the image file name must end in .bin"));
    cases.push((d.join("none.bin"), "cannot read"));

    for (image, why) in cases {
        push(&fake, &image, &["--generic"])
            .assert()
            .code(1)
            .stderr(predicate::str::contains(why));
    }
    assert!(fake.requests().is_empty(), "{:?}", fake.requests().len());
}

#[test]
fn a_dangling_signature_symlink_refuses_the_push() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "sym-1");
    std::os::unix::fs::symlink(dir.path().join("gone"), dir.path().join("sym-1.bin.sig"))
        .expect("symlink");
    let fake = push_backend(200, created("1"));
    push(&fake, &image, &["--generic"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("a signed bundle is not accepted"));
    assert!(fake.requests().is_empty());
}

#[test]
fn a_target_that_is_not_a_controller_id_is_a_usage_error_that_does_not_echo_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let fake = push_backend(200, created("1"));
    for bad in ["Svc-X", "svc-ingest", "ab", "a_b_c"] {
        push(&fake, &image, &["--target", bad])
            .assert()
            .code(2)
            .stderr(predicate::str::contains(
                "--target is not a valid controller id",
            ))
            .stderr(predicate::str::contains(bad).not());
    }
    assert!(fake.requests().is_empty());
}

#[test]
fn push_takes_exactly_one_binding_in_any_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let path = image.to_str().expect("utf8");
    fleet(&["bundles", "push", path]).assert().code(2);
    fleet(&["bundles", "push", path, "--generic", "--target", "dev-a1"])
        .assert()
        .code(2);
    fleet(&["bundles", "push"]).assert().code(2);
    // The binding may come before the image.
    let fake = push_backend(200, created("1.2.0"));
    let mut c = fleet(&[
        "bundles",
        "push",
        "--generic",
        "--mgmt-url",
        &fake.url(),
        path,
    ]);
    with_creds(&mut c);
    c.assert().success();
}

#[test]
fn the_servers_400_text_is_passed_through_escaped_and_capped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let fake = push_backend(
        200,
        json_reply(400, &json!({"message": "bad\u{1b}[2J image"}).to_string()),
    );
    let out = push(&fake, &image, &["--generic"])
        .assert()
        .code(1)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8(out).expect("utf8");
    assert!(
        text.contains("error: HTTP 400: bad\\u{1b}[2J image"),
        "{text:?}"
    );
    assert!(!text.contains('\u{1b}'));

    let long = push_backend(
        200,
        json_reply(400, &json!({"message": "x".repeat(5000)}).to_string()),
    );
    let out = push(&long, &image, &["--generic"])
        .assert()
        .code(1)
        .get_output()
        .stderr
        .clone();
    assert!(out.len() < 400, "capped: {}", out.len());
}

#[test]
fn a_refused_push_carries_the_status_and_no_credentials() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let fake = push_backend(200, json_reply(409, r#"{"message":"already exists"}"#));
    push(&fake, &image, &["--generic"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("HTTP 409: already exists"))
        .stderr(predicate::str::contains(PASSWORD).not())
        .stderr(predicate::str::contains("dGVzdGVy").not());
}

#[test]
fn a_lost_push_answer_is_sent_once_and_says_it_may_have_completed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let fake = push_backend(200, Reply::Drop);
    push(&fake, &image, &["--generic"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "the push may still have completed",
        ))
        .stderr(predicate::str::contains("list the bundles"));
    assert_eq!(writes(&fake), 1, "a write is never retried");
}

#[test]
fn a_201_without_a_module_is_reported_as_possibly_completed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let fake = push_backend(200, json_reply(201, r#"{"id":1}"#));
    push(&fake, &image, &["--generic"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(
            "the push may still have completed",
        ));
}

#[test]
fn push_exit_codes_one_per_class() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    // 3: nothing listens.
    let (url, guard) = closed_url();
    let mut c = fleet(&[
        "bundles",
        "push",
        image.to_str().expect("utf8"),
        "--generic",
        "--mgmt-url",
        &url,
    ]);
    with_creds(&mut c);
    c.assert().code(3);
    drop(guard);
    // 4: credentials rejected on the write.
    let denied = serve(|_| Reply::status(401, ""));
    push(&denied, &image, &["--generic"]).assert().code(4);
    // 4: and on the device read of a bound push, before any write.
    push(&denied, &image, &["--target", "dev-a1"])
        .assert()
        .code(4);
    assert_eq!(writes(&denied), 1);
}

#[test]
fn only_the_fleet_bundle_routes_and_the_target_read_are_used() {
    let dir = tempfile::tempdir().expect("tempdir");
    let image = bundle(dir.path(), "a-1");
    let fake = push_backend(200, created("1.2.0"));
    push(&fake, &image, &["--target", "dev-a1"])
        .assert()
        .success();
    for (_, target) in methods_and_targets(&fake) {
        assert!(
            target.starts_with("/rest/v1/targets/dev-a1") || target.starts_with(BUNDLES),
            "{target}"
        );
    }
}

// ---- help -----------------------------------------------------------------------------------

#[test]
fn the_help_of_bundle_and_bundles_name_each_other_and_the_new_commands() {
    fleet(&["bundle", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("`fleet bundles`"));
    fleet(&["bundles", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("`fleet bundle`"))
        .stdout(predicate::str::contains("push"))
        .stdout(predicate::str::contains("delete"));
    fleet(&["bundles", "push", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("`fleet bundle`"))
        .stdout(predicate::str::contains("--generic"));
    fleet(&["bundles", "delete", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("`fleet bundle`"))
        .stdout(predicate::str::contains("--confirm"));
}

#[test]
fn the_listing_options_still_work_without_a_subcommand() {
    let fake = serve(|_| json_reply(200, &view(vec![], None)));
    let mut c = fleet(&["bundles", "--json", "--deleted", "--mgmt-url", &fake.url()]);
    with_creds(&mut c);
    c.assert().success();
    assert_eq!(
        methods_and_targets(&fake),
        vec![(
            "GET".to_string(),
            format!("{BUNDLES}?limit=1000&deleted=true")
        )]
    );
}

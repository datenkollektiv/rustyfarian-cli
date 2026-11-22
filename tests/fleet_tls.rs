//! The fleet client's TLS rules proven on the wire (not only in the config), and the exit-code
//! map of the fleet commands, one case per class. The server is the in-process TLS fake of
//! `support/tls_fake.rs`; no test here needs the real fleet backend.
#![cfg(unix)]

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use rustls::ProtocolVersion;
use std::net::TcpListener;
use std::path::Path;
use std::sync::Mutex;

mod support;
use support::tls_fake::{Options, Recorded, Reply, TlsFake};

const USER: &str = "tester";
const PASSWORD: &str = "pw-secret-0123456789";
const BIN: &str = "idf_c3_watchtower_spiel";
const EMPTY_LIST: &str = r#"{"size":0,"total":0,"content":[]}"#;

/// Listeners are bound under this lock and `closed_url` holds it for its whole test, so no other
/// test can take the free port it hands out.
static PORTS: Mutex<()> = Mutex::new(());

fn fake(options: Options, handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> TlsFake {
    let _creation = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    TlsFake::with(options, handler)
}

fn closed_url() -> (String, std::sync::MutexGuard<'static, ()>) {
    let guard = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    (format!("https://127.0.0.1:{port}"), guard)
}

/// `fleet <args>` against `url`, trusting `root`, with valid credentials.
fn fleet(args: &[&str], url: &str, root: &Path) -> Command {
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
    c.arg("fleet").args(args).args(["--mgmt-url", url]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .env("FLEET_ROOT_CERT", root);
    c
}

fn next_version(url: &str, root: &Path) -> Command {
    fleet(&["next-version", BIN], url, root)
}

fn devices(url: &str, root: &Path) -> Command {
    fleet(&["devices"], url, root)
}

fn empty(_: &Recorded) -> Reply {
    Reply::ok(EMPTY_LIST)
}

// ---- Binding contract 2: TLS on the wire ----

#[test]
fn a_good_handshake_is_tls13_with_alpn_http11_and_the_request_arrives() {
    let server = fake(Options::default(), empty);
    next_version(&server.url(), server.root_cert_path())
        .assert()
        .success()
        .stdout("0.1.0\n");
    let hs = server.handshakes();
    assert_eq!(hs.len(), 1);
    assert_eq!(hs[0].version, Some(ProtocolVersion::TLSv1_3));
    assert_eq!(hs[0].alpn.as_deref(), Some(&b"http/1.1"[..]));
    assert!(!hs[0].resumed);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].target.starts_with("/rest/v1/softwaremodules"));
    assert!(
        reqs[0]
            .header("user-agent")
            .is_some_and(|ua| ua.starts_with("rustyfarian-cli/")),
        "{:?}",
        reqs[0].headers
    );
}

#[test]
fn a_tls12_only_server_is_refused_with_exit_3_before_any_request() {
    let server = fake(
        Options {
            tls12_only: true,
            ..Options::default()
        },
        empty,
    );
    next_version(&server.url(), server.root_cert_path())
        .assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains("TLS 1.3"));
    assert!(server.requests().is_empty());
    assert!(server.handshakes().is_empty());
}

#[test]
fn two_connections_never_resume_a_session_although_the_server_offers_tickets() {
    // `Connection: close` on the first page makes the client dial again for the second one,
    // with the same TLS config: a client that kept resumption on would resume here.
    let server = fake(
        Options {
            session_tickets: true,
            ..Options::default()
        },
        |rec| {
            let version = if rec.target.contains("offset=0") {
                "0.1.0"
            } else {
                "0.1.1"
            };
            Reply::Answer {
                status: 200,
                headers: vec![("Connection".into(), "close".into())],
                body: format!(
                    r#"{{"size":1,"total":2,"content":[{{"name":"{BIN}-v{version}","version":"{version}"}}]}}"#
                ),
            }
        },
    );
    next_version(&server.url(), server.root_cert_path())
        .assert()
        .success()
        .stdout("0.1.2\n");
    assert_eq!(server.handshakes().len(), 2, "two connections were made");
    assert_eq!(server.resumptions(), 0);
}

#[test]
fn a_certificate_for_another_address_is_refused_with_exit_3() {
    let server = fake(
        Options {
            wrong_name: true,
            ..Options::default()
        },
        empty,
    );
    next_version(&server.url(), server.root_cert_path())
        .assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains("not valid for 127.0.0.1"))
        .stderr(predicate::str::contains("FLEET_ROOT_CERT"));
    assert!(server.requests().is_empty());
}

#[test]
fn an_unknown_root_is_refused_with_exit_3() {
    let server = fake(Options::default(), empty);
    // A second fake has a root of its own: the first server's leaf is unknown to it.
    let other = fake(Options::default(), empty);
    next_version(&server.url(), other.root_cert_path())
        .assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains("not signed by the root"));
    assert!(server.requests().is_empty());
}

#[test]
fn an_expired_leaf_is_refused_with_exit_3() {
    let server = fake(
        Options {
            expired_leaf: true,
            ..Options::default()
        },
        empty,
    );
    next_version(&server.url(), server.root_cert_path())
        .assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains("expired"));
    assert!(server.requests().is_empty());
}

#[test]
fn a_tls_failure_never_echoes_the_credentials() {
    let server = fake(
        Options {
            wrong_name: true,
            ..Options::default()
        },
        empty,
    );
    next_version(&server.url(), server.root_cert_path())
        .assert()
        .code(3)
        .stderr(predicate::str::contains(PASSWORD).not());
}

#[test]
fn a_plain_http_server_is_never_dialled() {
    // The URL rule refuses http:// before any connection: a listener must see nothing.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let root = TlsFake::start();
    next_version(&format!("http://127.0.0.1:{port}"), root.root_cert_path())
        .assert()
        .code(1)
        .stderr(predicate::str::contains("https only"));
    listener.set_nonblocking(true).expect("nonblocking");
    let err = listener.accept().expect_err("no connection");
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn https_localhost_is_refused_before_any_connection() {
    let server = fake(Options::default(), empty);
    let url = format!("https://localhost:{}", server.port());
    next_version(&url, server.root_cert_path())
        .assert()
        .code(1)
        .stderr(predicate::str::contains("IP addresses"))
        .stderr(predicate::str::contains(format!(
            "https://127.0.0.1:{}",
            server.port()
        )));
    assert!(server.handshakes().is_empty());
}

#[test]
fn the_default_url_is_https_on_loopback_8081() {
    // Nothing listens on 8081 in the test run (or something else answers): either way the
    // client dials TLS, so the failure is "unreachable" or a handshake failure, never a
    // plain-http error and never a usage error.
    let root = TlsFake::start();
    let mut c = cargo_bin_cmd!("rustyfarian-cli");
    c.env_remove("FLEET_MGMT_URL")
        .env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .env("FLEET_ROOT_CERT", root.root_cert_path())
        .args(["fleet", "next-version", BIN]);
    c.assert()
        .code(3)
        .stderr(predicate::str::contains("https://127.0.0.1:8081"));
}

#[test]
fn the_lock_file_and_deny_config_keep_public_roots_and_aws_lc_out() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).expect("Cargo.lock");
    let deny = std::fs::read_to_string(root.join("deny.toml")).expect("deny.toml");
    for banned in [
        "webpki-roots",
        "aws-lc-rs",
        "aws-lc-sys",
        "rustls-native-certs",
        "rustls-pemfile",
    ] {
        assert!(
            !lock.contains(&format!("name = \"{banned}\"")),
            "{banned} is in Cargo.lock"
        );
        assert!(
            deny.contains(&format!("name = \"{banned}\"")),
            "{banned} is not banned in deny.toml"
        );
    }
}

// ---- Binding contract 1: the exit-code map, one case per class and family ----

/// The families: `fleet next-version` and `fleet devices`.
fn families(url: &str, root: &Path) -> [(&'static str, Command); 2] {
    [
        ("next-version", next_version(url, root)),
        ("devices", devices(url, root)),
    ]
}

#[test]
fn exit_0_success() {
    let server = fake(Options::default(), empty);
    for (_, mut c) in families(&server.url(), server.root_cert_path()) {
        c.assert().code(0).stderr("");
    }
}

#[test]
fn exit_1_a_runtime_error_or_refusal() {
    // An answer that is not what the API documents, an unexpected status, and a refused
    // configuration (no root).
    let garbage = fake(Options::default(), |_| Reply::ok("not json"));
    for (_, mut c) in families(&garbage.url(), garbage.root_cert_path()) {
        c.assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("GET /rest/v1/"));
    }
    let missing = fake(Options::default(), |_| Reply::status(404, ""));
    for (_, mut c) in families(&missing.url(), missing.root_cert_path()) {
        c.assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains("HTTP 404"));
    }
    for (_, mut c) in families(&missing.url(), missing.root_cert_path()) {
        c.env_remove("FLEET_ROOT_CERT")
            .assert()
            .code(1)
            .stderr(predicate::str::contains("FLEET_ROOT_CERT is not set"));
    }
}

#[test]
fn exit_2_usage() {
    // clap owns usage errors: an out-of-range --watch, and a missing argument.
    let server = fake(Options::default(), empty);
    let mut c = fleet(
        &["devices", "--watch", "5"],
        &server.url(),
        server.root_cert_path(),
    );
    c.assert().code(2).stdout("");
    let mut c = fleet(&["next-version"], &server.url(), server.root_cert_path());
    c.assert().code(2).stdout("");
    assert!(server.requests().is_empty());
}

#[test]
fn exit_3_unreachable_by_connect_and_by_handshake() {
    let (url, _guard) = closed_url();
    let root = TlsFake::start();
    for (_, mut c) in families(&url, root.root_cert_path()) {
        c.assert()
            .code(3)
            .stdout("")
            .stderr(predicate::str::contains("not reachable"));
    }
    drop(_guard);
    let tls12 = fake(
        Options {
            tls12_only: true,
            ..Options::default()
        },
        empty,
    );
    for (_, mut c) in families(&tls12.url(), tls12.root_cert_path()) {
        c.assert()
            .code(3)
            .stdout("")
            .stderr(predicate::str::contains("TLS"));
    }
}

#[test]
fn exit_4_credentials_rejected() {
    for status in [401, 403] {
        let server = fake(Options::default(), move |_| Reply::status(status, ""));
        for (_, mut c) in families(&server.url(), server.root_cert_path()) {
            c.assert()
                .code(4)
                .stdout("")
                .stderr(predicate::str::contains("rejected the credentials"))
                .stderr(predicate::str::contains(PASSWORD).not());
        }
    }
}

#[test]
fn a_broken_pipe_on_stdout_is_not_a_failure() {
    use std::process::{Command as Std, Stdio};
    let server = fake(Options::default(), empty);
    let mut child = Std::new(env!("CARGO_BIN_EXE_rustyfarian-cli"))
        .args(["fleet", "next-version", BIN, "--mgmt-url", &server.url()])
        .env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD)
        .env("FLEET_ROOT_CERT", server.root_cert_path())
        .env_remove("HTTPS_PROXY")
        .env_remove("https_proxy")
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    // The reader leaves before the answer arrives: the version cannot be written.
    drop(child.stdout.take());
    let out = child.wait_with_output().expect("wait");
    assert_eq!(out.status.code(), Some(0), "{:?}", out.stderr);
    assert!(out.stderr.is_empty(), "{:?}", out.stderr);
}

/// A proxy that answers every CONNECT with 403 and counts the connections it saw.
fn refusing_proxy() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            counter.fetch_add(1, Ordering::SeqCst);
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                head.push(byte[0]);
            }
            let _ = stream.write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });
    (url, seen)
}

#[test]
fn a_proxy_that_refuses_the_tunnel_makes_a_write_unreachable_not_lost() {
    // Contract 3: nothing was sent, so exit 3 and never "the request was sent".
    let (proxy, tunnels) = refusing_proxy();
    let server = fake(Options::default(), empty);
    let dir = tempfile::tempdir().expect("tempdir");
    let image = dir.path().join("clock-1.2.bin");
    std::fs::write(&image, b"IMAGE").expect("image");
    for (suffix, text) in [
        (".sha256", "abc\n"),
        (".version", "1.2.0\n"),
        (".chip", "esp32c6\n"),
    ] {
        std::fs::write(dir.path().join(format!("clock-1.2.bin{suffix}")), text).expect("sidecar");
    }
    // A non-loopback address, so the proxy from the environment applies.
    let url = format!("https://192.0.2.1:{}", server.port());
    let mut c = fleet(
        &[
            "bundles",
            "push",
            image.to_str().expect("utf8"),
            "--generic",
        ],
        &url,
        server.root_cert_path(),
    );
    c.env("HTTPS_PROXY", &proxy);
    c.assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains("not reachable"))
        .stderr(predicate::str::contains("no answer came").not());
    assert_eq!(tunnels.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(server.requests().is_empty(), "nothing may reach the server");
}

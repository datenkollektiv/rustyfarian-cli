//! `fleet next-version`, `fleet devices` and `fleet bundle` against a fake Management API (TLS 1.3
//! on 127.0.0.1, see `support/tls_fake.rs`), with a
//! fake cargo, git and espflash on PATH. No real network, hardware or build; credentials always
//! come from the environment, so nothing here can prompt.
#![cfg(unix)]

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use sha2::{Digest, Sha256};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

mod support;
use support::tls_fake::{Options, Recorded, Reply, TlsFake, shared_root_cert_path};

/// base64("tester:pw-secret-0123456789")
const AUTH: &str = "Basic dGVzdGVyOnB3LXNlY3JldC0wMTIzNDU2Nzg5";
const USER: &str = "tester";
const PASSWORD: &str = "pw-secret-0123456789";
const BIN: &str = "idf_c3_watchtower_spiel";
/// 62 characters: with `-v10.10.10` the bundle name is over the 64-character limit.
const LONG_BIN: &str = "idf_c3_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
const BASE_URL: &str = "http://10.0.0.5:8080/DEFAULT";
const ELF: &str = "target/idf/riscv32imc-esp-espidf/release/idf_c3_watchtower_spiel";
/// midway's partitions.csv, comments trimmed (slot 0x1E0000 = 1966080 bytes).
const CSV: &str = "# Name,    Type, SubType, Offset,   Size\nnvs,       data, nvs,     0x9000,   0x4000\notadata,   data, ota,     0xd000,   0x2000\nphy_init,  data, phy,     0xf000,   0x1000\nota_0,     app,  ota_0,   0x10000,  0x1E0000\nota_1,     app,  ota_1,   0x1F0000, 0x1E0000\n";

type Handler = Box<dyn Fn(&str, Option<&str>) -> (u16, String) + Send + Sync>;

/// The fake Management API: the in-process TLS fake (TLS 1.3, ring, a throw-away root shared by
/// this test process) behind a `(path, Authorization) -> (status, body)` route function.
struct Server {
    fake: TlsFake,
}

impl Server {
    /// `https://127.0.0.1:<port>`
    fn url(&self) -> String {
        self.fake.url()
    }
    /// Every request target received, in order.
    fn paths(&self) -> Vec<String> {
        self.fake.requests().into_iter().map(|r| r.target).collect()
    }
    /// The Authorization header of every request received.
    fn auths(&self) -> Vec<Option<String>> {
        self.fake
            .requests()
            .iter()
            .map(|r| r.header("authorization").map(str::to_string))
            .collect()
    }
}

/// Every plain listener of this file is bound under this lock, and `closed_url` keeps it for the
/// whole test: see there.
static PORTS: Mutex<()> = Mutex::new(());

fn bind_local() -> TcpListener {
    let _creation = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    TcpListener::bind("127.0.0.1:0").expect("bind")
}

fn serve(handler: Handler) -> Server {
    serve_dated(handler, None)
}

/// As `serve`, and every answer carries `Date: <date>` when one is given.
fn serve_dated(handler: Handler, date: Option<&'static str>) -> Server {
    serve_reply(move |rec| {
        let (status, body) = handler(&rec.target, rec.header("authorization"));
        // For a 3xx the "body" is the Location to send the client to.
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        if let Some(d) = date {
            headers.push(("Date".to_string(), d.to_string()));
        }
        if (300..400).contains(&status) {
            headers.push(("Location".to_string(), body));
            return Reply::Answer {
                status,
                headers,
                body: String::new(),
            };
        }
        Reply::Answer {
            status,
            headers,
            body,
        }
    })
}

/// A server whose answers are chosen by `handler` from the whole recorded request.
fn serve_reply(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> Server {
    // Bound under `PORTS`, so `closed_url` can rely on its free port staying free.
    let _creation = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let options = Options {
        shared_root: true,
        ..Options::default()
    };
    Server {
        fake: TlsFake::with(options, handler),
    }
}

fn modules_page(offset: usize) -> String {
    // Three modules, two per page whatever limit the client asks for; one of them deleted.
    let all = [
        r#"{"name":"idf_c3_watchtower_spiel-v0.1.4","version":"0.1.4","deleted":false}"#,
        r#"{"name":"idf_c3_watchtower_spiel-v0.2.0","version":"0.2.0","deleted":true}"#,
        r#"{"name":"other-v9.0.0","version":"9.0.0","deleted":false}"#,
    ];
    let page: Vec<&str> = all.iter().skip(offset).take(2).copied().collect();
    format!(
        r#"{{"size":{},"total":{},"content":[{}]}}"#,
        page.len(),
        all.len(),
        page.join(",")
    )
}

/// The fake lab backend: Basic auth, a paged module list, three devices.
fn lab() -> Server {
    serve(Box::new(lab_answer))
}

fn lab_answer(path: &str, auth: Option<&str>) -> (u16, String) {
    if auth != Some(AUTH) {
        return (401, String::new());
    }
    if let Some(q) = path.strip_prefix("/rest/v1/softwaremodules?") {
        let offset = q
            .split('&')
            .find_map(|kv| kv.strip_prefix("offset="))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        return (200, modules_page(offset));
    }
    match path {
        "/rest/v1/targets/dev-one/installedDS" => (200, r#"{"version":"0.5.0"}"#.into()),
        // fleetd-ddi answers `{}` for a device without attributes.
        "/rest/v1/targets/dev-one/attributes" => (200, "{}".into()),
        "/rest/v1/targets/dev-none/installedDS" => (204, String::new()),
        "/rest/v1/targets/dev-none/attributes" => (200, "{}".into()),
        // Reported above the installed set.
        "/rest/v1/targets/dev-attr/installedDS" => (200, r#"{"version":"0.5.0"}"#.into()),
        "/rest/v1/targets/dev-attr/attributes" => {
            (200, r#"{"version":"0.7.0","chip":"esp32c3"}"#.into())
        }
        "/rest/v1/targets/dev-junk/installedDS" => (200, r#"{"version":"0.5.0"}"#.into()),
        "/rest/v1/targets/dev-junk/attributes" => (200, r#"{"version":"v7"}"#.into()),
        // Flashed over USB: nothing installed through the fleet, yet it reports 0.3.0.
        "/rest/v1/targets/dev-usb/installedDS" => (204, String::new()),
        "/rest/v1/targets/dev-usb/attributes" => (200, r#"{"version":"0.3.0"}"#.into()),
        "/rest/v1/targets/dev-boom/installedDS" => (500, String::new()),
        "/rest/v1/targets/dev-boom/attributes" => (200, "{}".into()),
        // dev-half: deleted after its attributes were read; every other lookup is the 404 fallback.
        "/rest/v1/targets/dev-half/attributes" => (200, r#"{"chip":"esp32c6"}"#.into()),
        // Newest action per device, for `fleet devices --details`.
        "/rest/v1/targets/dev-one/actions?offset=0&limit=1" => (
            200,
            r#"{"size":1,"total":3,"content":[{"id":7,"status":"finished","lastStatusCode":200}]}"#
                .into(),
        ),
        "/rest/v1/targets/dev-attr/actions?offset=0&limit=1" => (
            200,
            r#"{"size":1,"total":1,"content":[{"id":9,"status":"error","lastStatusCode":null}]}"#
                .into(),
        ),
        "/rest/v1/targets/dev-none/actions?offset=0&limit=1"
        | "/rest/v1/targets/dev-usb/actions?offset=0&limit=1" => {
            (200, r#"{"size":0,"total":0,"content":[]}"#.into())
        }
        // The golden devices of the render test of the fleet backend's device listing.
        "/rest/v1/targets/dev-a1/installedDS" => (200, r#"{"version":"1.2.0"}"#.into()),
        "/rest/v1/targets/dev-a1/attributes" => {
            (200, r#"{"chip":"esp32c6","version":"1.2.0"}"#.into())
        }
        "/rest/v1/targets/dev-a1/actions?offset=0&limit=1" => (
            200,
            r#"{"size":1,"total":1,"content":[{"id":3,"status":"finished"}]}"#.into(),
        ),
        "/rest/v1/targets/dev-b2/installedDS" | "/rest/v1/targets/dev-c3/installedDS" => {
            (204, String::new())
        }
        "/rest/v1/targets/dev-b2/attributes" => (200, r#"{"version":"0.9.0"}"#.into()),
        "/rest/v1/targets/dev-c3/attributes" => (200, "{}".into()),
        "/rest/v1/targets/dev-b2/actions?offset=0&limit=1" => (
            200,
            r#"{"size":1,"total":1,"content":[{"id":4,"status":"error","lastStatusCode":1004}]}"#
                .into(),
        ),
        "/rest/v1/targets/dev-c3/actions?offset=0&limit=1" => {
            (200, r#"{"size":0,"total":0,"content":[]}"#.into())
        }
        // Error actions whose lastStatusCode is an earlier progress code, for fleetClosingCode.
        "/rest/v1/targets/dev-close/installedDS" | "/rest/v1/targets/dev-closenull/installedDS" => {
            (204, String::new())
        }
        "/rest/v1/targets/dev-close/attributes" | "/rest/v1/targets/dev-closenull/attributes" => {
            (200, "{}".into())
        }
        "/rest/v1/targets/dev-close/actions?offset=0&limit=1" => (
            200,
            r#"{"size":1,"total":1,"content":[{"id":5,"status":"error","lastStatusCode":50,"fleetClosingCode":1004}]}"#
                .into(),
        ),
        "/rest/v1/targets/dev-closenull/actions?offset=0&limit=1" => (
            200,
            r#"{"size":1,"total":1,"content":[{"id":6,"status":"error","lastStatusCode":50,"fleetClosingCode":null}]}"#
                .into(),
        ),
        "/rest/v1/targets/dev-gone/installedDS" => (
            404,
            r#"{"errorCode":"hawkbit.server.error.repo.entitiyNotFound"}"#.into(),
        ),
        _ => (404, String::new()),
    }
}

/// A loopback URL with nothing listening. The port was free when read, and the returned guard
/// holds `PORTS` until the test ends, so no other test of this process can bind a listener
/// (the only way the port could be taken) while the CLI connects. Bind it again and the
/// connection is refused, which is what "closed" means here.
fn closed_url() -> (String, std::sync::MutexGuard<'static, ()>) {
    let guard = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    (format!("https://127.0.0.1:{port}"), guard)
}

/// A server that answers every request with `reply` as raw bytes, then closes.
fn serve_raw(reply: &'static [u8]) -> Server {
    serve_reply(move |_| Reply::Raw(reply.to_vec()))
}

fn sandbox(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fleet-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("sandbox");
    dir.canonicalize().expect("canonical")
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, body).expect("script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Variables that must not leak in from the developer's shell.
fn scrub(c: &mut Command) {
    for var in [
        "FLEET_MGMT_URL",
        "FLEET_MGMT_USER",
        "FLEET_MGMT_PASSWORD",
        "FLEET_ROOT_CERT",
        "DDI_BASE_URL",
        "DDI_ALLOW_LOCAL_PIN",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "FAKE_CARGO_EXIT",
        "FAKE_ESPFLASH_EXIT",
        "FAKE_GIT_RC",
        "FAKE_GIT_INSIDE",
        "FAKE_ESPFLASH_MKDIR",
    ] {
        c.env_remove(var);
    }
}

/// The one root every fake of this process is signed by: `FLEET_ROOT_CERT` is mandatory. A test
/// that needs another root sets the variable again after this call.
fn with_root(c: &mut Command) {
    c.env("FLEET_ROOT_CERT", shared_root_cert_path());
}

/// Credentials and the root.
fn with_creds(c: &mut Command) {
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD);
    with_root(c);
}

fn next_version(args: &[&str]) -> Command {
    let mut c = cargo_bin_cmd!("rustyfarian-cli");
    scrub(&mut c);
    c.args(["fleet", "next-version"]).args(args);
    c
}

// --- next-version ---

#[test]
fn next_version_prints_only_the_proposal_and_pages() {
    let server = lab();
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert().success().stdout("0.2.1\n");
    let paths = server.paths();
    assert_eq!(
        paths,
        vec![
            "/rest/v1/softwaremodules?offset=0&limit=100",
            "/rest/v1/softwaremodules?offset=2&limit=100"
        ]
    );
    assert!(paths.iter().all(|p| !p.contains("/rest/v1/fleet/")));
    assert!(server.auths().iter().all(|a| a.as_deref() == Some(AUTH)));
}

#[test]
fn next_version_reads_the_url_from_the_environment() {
    let server = lab();
    let mut c = next_version(&[BIN]);
    with_creds(&mut c);
    c.env("FLEET_MGMT_URL", server.url())
        .assert()
        .success()
        .stdout("0.2.1\n");
}

#[test]
fn next_version_device_can_raise_the_proposal() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-one", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert().success().stdout("0.5.1\n");
    assert!(
        server
            .paths()
            .contains(&"/rest/v1/targets/dev-one/installedDS".to_string())
    );
}

#[test]
fn next_version_device_without_installed_set_counts_as_none() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-none", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert().success().stdout("0.2.1\n");
}

#[test]
fn next_version_unknown_device_names_the_id() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-gone", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("dev-gone"));
}

#[test]
fn next_version_invalid_device_id_is_refused_before_any_request() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "a/../b", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("device id"));
    assert!(server.paths().is_empty());
}

#[test]
fn next_version_nothing_found_is_0_1_0() {
    let server = serve(Box::new(|_, _| {
        (200, r#"{"size":0,"total":0,"content":[]}"#.into())
    }));
    let mut c = next_version(&["idf_c3_unseen", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert().success().stdout("0.1.0\n");
}

#[test]
fn next_version_unreachable_backend_prints_the_hint() {
    let (url, _port_guard) = closed_url();
    let mut c = next_version(&[BIN, "--mgmt-url", &url]);
    with_creds(&mut c);
    c.assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains(format!(
            "fleet backend is not reachable at {url}"
        )))
        .stderr(predicate::str::contains(
            "is the Management API reachable at",
        ))
        .stderr(predicate::str::contains("FLEET_MGMT_URL"));
}

#[test]
fn next_version_rejected_credentials_never_echo_them() {
    let server = lab();
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", "wrong-password-xyz-0123");
    with_root(&mut c);
    c.assert()
        .code(4)
        .stdout("")
        .stderr(predicate::str::contains("rejected the credentials"))
        .stderr(predicate::str::contains("wrong-password-xyz-0123").not())
        .stderr(predicate::str::contains(PASSWORD).not());
}

#[test]
fn next_version_malformed_answer_names_the_request() {
    let server = serve(Box::new(|_, _| (200, "not json".into())));
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("GET /rest/v1/softwaremodules"));
}

#[test]
fn next_version_unexpected_status_names_the_request() {
    let server = serve(Box::new(|_, _| (404, String::new())));
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("HTTP 404"));
}

#[test]
fn next_version_plain_http_to_a_remote_host_is_refused_before_connecting() {
    // 192.0.2.1 is TEST-NET-1: a connection attempt would hang rather than fail fast.
    let mut c = next_version(&[BIN, "--mgmt-url", "http://192.0.2.1:8081"]);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("https only"))
        .stderr(predicate::str::contains("https://192.0.2.1:8081"));
}

#[test]
fn next_version_url_with_userinfo_is_refused() {
    let mut c = next_version(&[BIN, "--mgmt-url", "https://alice:s3cret@example.com"]);
    c.assert()
        .code(1)
        .stderr(predicate::str::contains("s3cret").not());
}

#[test]
fn next_version_one_credential_variable_is_an_error() {
    let server = lab();
    let mut only_user = next_version(&[BIN, "--mgmt-url", &server.url()]);
    only_user.env("FLEET_MGMT_USER", USER);
    with_root(&mut only_user);
    only_user
        .assert()
        .code(1)
        .stderr(predicate::str::contains("FLEET_MGMT_PASSWORD"));
    let mut only_pw = next_version(&[BIN, "--mgmt-url", &server.url()]);
    only_pw.env("FLEET_MGMT_PASSWORD", PASSWORD);
    with_root(&mut only_pw);
    only_pw
        .assert()
        .code(1)
        .stderr(predicate::str::contains("FLEET_MGMT_USER"))
        .stderr(predicate::str::contains(PASSWORD).not());
    assert!(server.paths().is_empty());
}

#[test]
fn next_version_short_env_password_exits_1_before_any_connection() {
    let server = lab();
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", "short-pw-1234");
    with_root(&mut c);
    c.assert()
        .code(1)
        .stderr(predicate::str::contains("minimum is 16"))
        .stderr(predicate::str::contains("short-pw-1234").not());
    assert!(server.paths().is_empty());
}

#[test]
fn next_version_help_says_https_only_and_names_the_root() {
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["fleet", "next-version", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("https only (TLS 1.3)"))
        .stdout(predicate::str::contains("https://127.0.0.1:8081"))
        .stdout(predicate::str::contains("FLEET_ROOT_CERT is required"));
}

#[test]
fn fleet_is_listed_in_the_top_level_help() {
    cargo_bin_cmd!("rustyfarian-cli")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::is_match(r"(?m)^\s+fleet\s").expect("valid regex"));
}

// --- bundle ---

struct Ws {
    cmd: Command,
    ws: PathBuf,
    root: PathBuf,
}

/// An app image of `len` bytes: magic 0xE9 and the chip id little-endian at offset 12.
fn header_image(len: usize, chip: u16) -> Vec<u8> {
    let mut v = vec![0xAB; len];
    v[0] = 0xE9;
    v[12..14].copy_from_slice(&chip.to_le_bytes());
    v
}

/// A fixture workspace with fake cargo, git and espflash on PATH, running `fleet bundle <args>`.
/// The fake espflash `save-image` copies `image.bin` from the sandbox root to its last argument.
fn bundle_cmd(name: &str, args: &[&str]) -> Ws {
    let root = sandbox(name);
    let ws = root.join("ws");
    let bin = root.join("bin");
    std::fs::create_dir_all(&ws).expect("ws");
    std::fs::create_dir_all(&bin).expect("bin");
    let envs = root.join("envs");
    std::fs::create_dir_all(&envs).expect("envs");
    std::fs::write(ws.join("partitions.csv"), CSV).expect("csv");
    std::fs::write(
        ws.join("Cargo.lock"),
        "[[package]]\nname = \"x\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
    )
    .expect("lock");
    let pkg = |n: &str, target: &str, features: &str| {
        format!(
            r#"{{"name":"{n}","manifest_path":"{}/crates/{n}/Cargo.toml","features":{features},"targets":[{{"name":"{target}","kind":["bin"]}}]}}"#,
            ws.display()
        )
    };
    let metadata = format!(
        r#"{{"workspace_root":"{}","packages":[{},{},{}]}}"#,
        ws.display(),
        pkg(
            "watchtower-spiel-idf",
            BIN,
            r#"{"ota-ddi-lab":[],"default":[]}"#
        ),
        pkg("plain-idf", "idf_c3_plain", r#"{"default":[]}"#),
        pkg("long-idf", LONG_BIN, r#"{"ota-ddi-lab":[]}"#),
    );
    std::fs::write(root.join("metadata.json"), metadata).expect("metadata");
    std::fs::write(root.join("image.bin"), header_image(1000, 5)).expect("image");
    script(
        &bin.join("cargo"),
        "#!/bin/sh\nif [ -n \"$FAKE_ENV_DIR\" ]; then env > \"$FAKE_ENV_DIR/cargo-$1.dump\"; fi\n[ \"$1\" = metadata ] && { cat \"$FAKE_CARGO_METADATA\"; exit 0; }\n\
         { echo \"$*\"; echo \"FIRMWARE_VERSION=$FIRMWARE_VERSION DDI_BASE_URL=$DDI_BASE_URL MCU=$MCU ROOT=$ESP_IDF_SYS_ROOT_CRATE\"; } > \"$FAKE_CARGO_LOG\"\n\
         [ \"${FAKE_CARGO_EXIT:-0}\" != 0 ] && exit \"$FAKE_CARGO_EXIT\"\n\
         mkdir -p \"$(dirname \"$FAKE_CARGO_ELF\")\"; : > \"$FAKE_CARGO_ELF\"\nexit 0\n",
    );
    script(
        &bin.join("git"),
        // `git -C <root> rev-parse|check-ignore ...`; FAKE_GIT_INSIDE: unset = a work tree,
        // `no` = not a repository, `fatal` = any other fatal error (both exit 128, as git does).
        "#!/bin/sh\necho \"$*\" >> \"$FAKE_GIT_LOG\"\nif [ -n \"$FAKE_ENV_DIR\" ]; then env > \"$FAKE_ENV_DIR/git-$3.dump\"; fi\n\
         if [ \"$3\" = rev-parse ]; then\n\
         case \"$FAKE_GIT_INSIDE\" in\n\
         no) echo 'fatal: not a git repository (or any of the parent directories): .git' >&2; exit 128;;\n\
         fatal) echo 'fatal: detected dubious ownership in repository' >&2; exit 128;;\n\
         esac\necho true; exit 0\nfi\nexit ${FAKE_GIT_RC:-0}\n",
    );
    script(
        &bin.join("espflash"),
        "#!/bin/sh\nif [ -n \"$FAKE_ENV_DIR\" ]; then env > \"$FAKE_ENV_DIR/espflash-$1.dump\"; fi\n\
         { echo \"$*\"; echo \"SKIP=$ESPFLASH_SKIP_UPDATE_CHECK\"; } > \"$FAKE_ESPFLASH_LOG\"\n\
         [ \"${FAKE_ESPFLASH_EXIT:-0}\" != 0 ] && exit \"$FAKE_ESPFLASH_EXIT\"\n\
         for a; do last=\"$a\"; done\ncp \"$FAKE_IMAGE_SRC\" \"$last\"\n\
         if [ -n \"$FAKE_ESPFLASH_MKDIR\" ]; then mkdir \"$last$FAKE_ESPFLASH_MKDIR\"; fi\nexit 0\n",
    );
    let sys = std::env::var("PATH").unwrap_or_default();
    let mut cmd = cargo_bin_cmd!("rustyfarian-cli");
    scrub(&mut cmd);
    cmd.current_dir(&ws)
        .env("PATH", format!("{}:{sys}", bin.display()))
        .env("FAKE_CARGO_METADATA", root.join("metadata.json"))
        .env("FAKE_CARGO_LOG", root.join("cargo.log"))
        .env("FAKE_CARGO_ELF", ELF)
        .env("FAKE_GIT_LOG", root.join("git.log"))
        .env("FAKE_ESPFLASH_LOG", root.join("espflash.log"))
        .env("FAKE_IMAGE_SRC", root.join("image.bin"))
        .env("FAKE_ENV_DIR", &envs)
        .env("DDI_BASE_URL", BASE_URL)
        .args(["fleet", "bundle"])
        .args(args);
    Ws { cmd, ws, root }
}

impl Ws {
    fn out(&self) -> PathBuf {
        self.ws.join("tmp/ddi-bundle")
    }
    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.root.join(file)).unwrap_or_default()
    }
    fn set_image(&self, image: Vec<u8>) {
        std::fs::write(self.root.join("image.bin"), image).expect("image");
    }
    fn bundle_files(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.out())
            .map(|d| {
                d.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }
}

#[test]
fn bundle_happy_path_offline() {
    let mut w = bundle_cmd("bundle-happy", &[BIN, "0.2.1", "--offline"]);
    let image = header_image(1000, 5);
    let sha: String = Sha256::digest(&image)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("{BIN}-v0.2.1.bin");
    let bin = w.out().join(&name);
    w.cmd
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "Image:    {} (1000 of 1966080 bytes, 1965080 free; sha256 {sha})",
            bin.display()
        )))
        .stdout(predicate::str::contains(format!(
            "Sha256:   {}.sha256",
            bin.display()
        )))
        .stdout(predicate::str::contains(format!(
            "Version:  {}.version",
            bin.display()
        )))
        .stdout(predicate::str::contains(format!(
            "Chip:     {}.chip",
            bin.display()
        )))
        .stdout(predicate::str::contains(
            "Note:     DDI LAB IMAGE for lab boards only, never a release image",
        ))
        .stderr(predicate::str::contains("hint").not());
    assert_eq!(
        w.read("cargo.log"),
        "+esp build --release --target riscv32imc-esp-espidf --target-dir target/idf --bin idf_c3_watchtower_spiel -p watchtower-spiel-idf --no-default-features --features ota-ddi-lab\n\
         FIRMWARE_VERSION=0.2.1 DDI_BASE_URL=http://10.0.0.5:8080/DEFAULT MCU=esp32c3 ROOT=watchtower-spiel-idf\n"
    );
    assert_eq!(
        w.read("espflash.log"),
        format!(
            "save-image --chip esp32c3 --flash-size 4mb --partition-table partitions.csv {ELF} {}\nSKIP=true\n",
            bin.display()
        )
    );
    assert!(w.read("git.log").contains("check-ignore -q"));
    assert_eq!(
        w.bundle_files(),
        vec![
            name.clone(),
            format!("{name}.chip"),
            format!("{name}.sha256"),
            format!("{name}.version"),
        ]
    );
    assert_eq!(std::fs::read(&bin).expect("bin"), image);
    let side =
        |s: &str| std::fs::read_to_string(w.out().join(format!("{name}{s}"))).expect("sidecar");
    assert_eq!(side(".sha256"), format!("{sha}\n"));
    assert_eq!(side(".version"), "0.2.1\n");
    assert_eq!(side(".chip"), "esp32c3\n");
}

#[test]
fn bundle_accepts_an_s3_name_and_checks_chip_id_9() {
    let name = "idf_s3_vault";
    let elf = "target/idf/xtensa-esp32s3-espidf/release/idf_s3_vault";
    let mut w = bundle_cmd("bundle-s3", &[name, "0.1.0", "--offline"]);
    std::fs::write(
        w.root.join("metadata.json"),
        format!(
            r#"{{"workspace_root":"{ws}","packages":[{{"name":"vault-idf","manifest_path":"{ws}/crates/vault-idf/Cargo.toml","features":{{"ota-ddi-lab":[]}},"targets":[{{"name":"{name}","kind":["bin"]}}]}}]}}"#,
            ws = w.ws.display()
        ),
    )
    .expect("metadata");
    w.set_image(header_image(1000, 9));
    w.cmd.env("FAKE_CARGO_ELF", elf);
    w.cmd.assert().success();
    assert_eq!(
        w.read("cargo.log"),
        "+esp build --release --target xtensa-esp32s3-espidf --target-dir target/idf --bin idf_s3_vault -p vault-idf --no-default-features --features ota-ddi-lab\n\
         FIRMWARE_VERSION=0.1.0 DDI_BASE_URL=http://10.0.0.5:8080/DEFAULT MCU=esp32s3 ROOT=vault-idf\n"
    );
    assert_eq!(
        std::fs::read_to_string(w.out().join(format!("{name}-v0.1.0.bin.chip"))).expect("chip"),
        "esp32s3\n"
    );
}

#[test]
fn bundle_flags_reach_cargo_and_espflash() {
    let mut w = bundle_cmd(
        "bundle-flags",
        &[
            BIN,
            "0.2.1",
            "--offline",
            "--target-dir",
            "out/idf",
            "--flash-size",
            "8mb",
        ],
    );
    w.cmd.env(
        "FAKE_CARGO_ELF",
        "out/idf/riscv32imc-esp-espidf/release/idf_c3_watchtower_spiel",
    );
    w.cmd.assert().success();
    assert!(w.read("cargo.log").contains("--target-dir out/idf "));
    assert!(w.read("espflash.log").contains("--flash-size 8mb"));
}

#[test]
fn bundle_help_says_what_it_needs() {
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["fleet", "bundle", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("DDI_BASE_URL"))
        .stdout(predicate::str::contains("--offline"))
        .stdout(predicate::str::contains("never .sig"));
}

#[test]
fn bundle_refuses_a_used_version_before_building() {
    let server = lab();
    let mut w = bundle_cmd("bundle-used", &[BIN, "0.2.0", "--mgmt-url", &server.url()]);
    with_creds(&mut w.cmd);
    w.cmd
        .assert()
        .code(1)
        .stderr(predicate::str::contains("already used on the fleet"));
    assert_eq!(w.read("cargo.log"), "");
    assert!(w.bundle_files().is_empty());
}

#[test]
fn bundle_warns_when_the_version_is_not_above_every_known_one() {
    let server = lab();
    let mut w = bundle_cmd("bundle-below", &[BIN, "0.1.9", "--mgmt-url", &server.url()]);
    with_creds(&mut w.cmd);
    w.cmd.assert().success().stderr(predicate::str::contains(
        "version 0.1.9 is not above every known version (highest: 0.2.0)",
    ));
    assert_eq!(w.bundle_files().len(), 4);
}

#[test]
fn bundle_with_an_unreachable_backend_hints_and_still_builds() {
    let (url, _port_guard) = closed_url();
    let mut w = bundle_cmd("bundle-unreachable", &[BIN, "0.2.1", "--mgmt-url", &url]);
    with_creds(&mut w.cmd);
    w.cmd
        .assert()
        .success()
        .stderr(predicate::str::contains("fleet backend is not reachable"))
        .stderr(predicate::str::contains(
            "is the Management API reachable at",
        ));
    assert_eq!(w.bundle_files().len(), 4);
}

#[test]
fn bundle_with_rejected_credentials_warns_and_still_builds() {
    let server = lab();
    let mut w = bundle_cmd("bundle-401", &[BIN, "0.2.1", "--mgmt-url", &server.url()]);
    w.cmd
        .env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", "wrong-password-xyz-0123");
    with_root(&mut w.cmd);
    w.cmd
        .assert()
        .success()
        .stderr(predicate::str::contains("rejected the credentials"))
        .stderr(predicate::str::contains("wrong-password-xyz-0123").not());
    assert_eq!(w.bundle_files().len(), 4);
}

#[test]
fn bundle_offline_never_contacts_the_fleet() {
    // A refused URL would fail the command if --offline did not skip all fleet handling.
    let mut w = bundle_cmd("bundle-offline", &[BIN, "0.2.1", "--offline"]);
    w.cmd.env("FLEET_MGMT_URL", "http://192.0.2.1:8081");
    w.cmd.assert().success().stderr("");
}

#[test]
fn bundle_offline_conflicts_with_fleet_flags() {
    let mut w = bundle_cmd(
        "bundle-conflict",
        &[BIN, "0.2.1", "--offline", "--device", "x1"],
    );
    w.cmd.assert().code(2);
}

#[test]
fn bundle_plain_http_to_a_remote_host_is_refused_before_anything_else() {
    let mut w = bundle_cmd(
        "bundle-remote",
        &[BIN, "0.2.1", "--mgmt-url", "http://192.0.2.1:8081"],
    );
    w.cmd
        .assert()
        .code(1)
        .stderr(predicate::str::contains("https only"));
    assert_eq!(w.read("cargo.log"), "");
    assert_eq!(w.read("git.log"), "");
}

#[test]
fn bundle_prompt_accepts_the_proposal_on_an_empty_line() {
    let server = lab();
    let mut w = bundle_cmd("bundle-prompt", &[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut w.cmd);
    w.cmd
        .write_stdin("\n")
        .assert()
        .success()
        .stderr(predicate::str::contains("version [0.2.1]: "));
    assert!(w.bundle_files().contains(&format!("{BIN}-v0.2.1.bin")));
    assert!(w.read("cargo.log").contains("FIRMWARE_VERSION=0.2.1 "));
}

#[test]
fn bundle_prompt_takes_a_typed_version() {
    let server = lab();
    let mut w = bundle_cmd("bundle-typed", &[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut w.cmd);
    w.cmd.write_stdin("1.0.0\n").assert().success();
    assert!(w.bundle_files().contains(&format!("{BIN}-v1.0.0.bin")));
}

#[test]
fn bundle_prompt_refuses_a_typed_used_version() {
    let server = lab();
    let mut w = bundle_cmd("bundle-typed-used", &[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut w.cmd);
    w.cmd
        .write_stdin("0.1.4\n")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("already used on the fleet"));
    assert_eq!(w.read("cargo.log"), "");
}

#[test]
fn bundle_prompt_without_a_proposal_when_the_fleet_is_down() {
    let (url, _port_guard) = closed_url();
    let mut w = bundle_cmd("bundle-prompt-down", &[BIN, "--mgmt-url", &url]);
    with_creds(&mut w.cmd);
    w.cmd
        .write_stdin("0.3.0\n")
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "is the Management API reachable at",
        ))
        .stderr(predicate::str::contains("version: "));
    assert!(w.bundle_files().contains(&format!("{BIN}-v0.3.0.bin")));
}

#[test]
fn bundle_without_version_and_without_input_is_an_error() {
    let mut w = bundle_cmd("bundle-noinput", &[BIN, "--offline"]);
    w.cmd
        .assert()
        .code(1)
        .stderr(predicate::str::contains("no version given"));
    assert_eq!(w.read("cargo.log"), "");
}

#[test]
fn bundle_too_large_image_removes_every_file() {
    let mut w = bundle_cmd("bundle-large", &[BIN, "0.2.1", "--offline"]);
    w.set_image(header_image(1_966_081, 5));
    w.cmd
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "image is 1966081 bytes, larger than the 1966080-byte OTA slot",
        ))
        .stdout(predicate::str::contains("Image:").not());
    assert!(w.bundle_files().is_empty());
}

#[test]
fn bundle_wrong_chip_id_removes_every_file() {
    let mut w = bundle_cmd("bundle-chip", &[BIN, "0.2.1", "--offline"]);
    w.set_image(header_image(1000, 13));
    w.cmd.assert().code(1).stderr(predicate::str::contains(
        "chip id at offset 12 is 13, expected 5 for esp32c3",
    ));
    assert!(w.bundle_files().is_empty());
}

#[test]
fn bundle_bad_magic_and_short_images_are_refused() {
    for (name, image, needle) in [
        ("bundle-magic", vec![0u8; 100], "byte 0 is 0"),
        ("bundle-short", header_image(15, 5), "too short"),
    ] {
        let mut w = bundle_cmd(name, &[BIN, "0.2.1", "--offline"]);
        w.set_image(image);
        w.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains(needle));
        assert!(w.bundle_files().is_empty(), "{name}");
    }
}

#[test]
fn bundle_failed_save_image_removes_stale_files_too() {
    let mut w = bundle_cmd("bundle-stale", &[BIN, "0.2.1", "--offline"]);
    std::fs::create_dir_all(w.out()).expect("out");
    let name = format!("{BIN}-v0.2.1.bin");
    for suffix in ["", ".sha256", ".version", ".chip", ".sig"] {
        std::fs::write(w.out().join(format!("{name}{suffix}")), "old").expect("stale");
    }
    std::fs::write(w.out().join("unrelated.txt"), "keep").expect("other");
    w.cmd
        .env("FAKE_ESPFLASH_EXIT", "1")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("espflash save-image failed"));
    assert_eq!(w.bundle_files(), vec!["unrelated.txt".to_string()]);
}

#[test]
fn bundle_cargo_failure_propagates_its_exit_code() {
    let mut w = bundle_cmd("bundle-cargo", &[BIN, "0.2.1", "--offline"]);
    w.cmd.env("FAKE_CARGO_EXIT", "7").assert().code(7);
    assert!(w.bundle_files().is_empty());
    assert_eq!(w.read("espflash.log"), "");
}

type Tweak = Box<dyn Fn(&mut Ws)>;

#[test]
fn bundle_checks_before_the_build_all_stop_before_cargo_builds() {
    let none = || -> Tweak { Box::new(|_| {}) };
    let cases: Vec<(&str, Vec<&str>, Tweak, &str)> = vec![
        (
            "not-idf",
            vec!["hal_c3_x", "0.1.0"],
            none(),
            "must start with \"idf_\"",
        ),
        (
            "unknown-target",
            vec!["idf_c3_nope", "0.1.0"],
            none(),
            "no bin or example named",
        ),
        (
            "no-feature",
            vec!["idf_c3_plain", "0.1.0"],
            none(),
            "no `ota-ddi-lab` feature",
        ),
        (
            "bad-version",
            vec![BIN, "01.0.0"],
            none(),
            "MAJOR.MINOR.PATCH",
        ),
        ("big-version", vec![BIN, "1.0.65536"], none(), "above 65535"),
        (
            "newline-version",
            vec![BIN, "1.0.0\n"],
            none(),
            "MAJOR.MINOR.PATCH",
        ),
        (
            "no-base-url",
            vec![BIN, "0.1.0"],
            Box::new(|w| {
                w.cmd.env_remove("DDI_BASE_URL");
            }),
            "does not read",
        ),
        (
            "bad-base-url",
            vec![BIN, "0.1.0"],
            Box::new(|w| {
                w.cmd.env("DDI_BASE_URL", "http://user@host");
            }),
            "whitespace or userinfo",
        ),
        (
            "local-pin",
            vec![BIN, "0.1.0"],
            Box::new(|w| {
                std::fs::write(
                    w.ws.join("Cargo.lock"),
                    "source = \"git+file:///Users/me/x#abc\"\n",
                )
                .expect("lock");
            }),
            "git+file://",
        ),
        (
            "tracked-out-dir",
            vec![BIN, "0.1.0"],
            Box::new(|w| {
                w.cmd.env("FAKE_GIT_RC", "1");
            }),
            "would be tracked by git",
        ),
        (
            "no-partitions",
            vec![BIN, "0.1.0"],
            Box::new(|w| {
                std::fs::remove_file(w.ws.join("partitions.csv")).expect("rm");
            }),
            "partitions.csv",
        ),
        (
            "long-name",
            vec![LONG_BIN, "10.10.10"],
            none(),
            "at most 64 characters",
        ),
    ];
    for (name, args, tweak, needle) in cases {
        let mut all: Vec<&str> = args.clone();
        all.push("--offline");
        let mut w = bundle_cmd(&format!("bundle-pre-{name}"), &all);
        tweak(&mut w);
        w.cmd
            .assert()
            .failure()
            .stderr(predicate::str::contains(needle));
        assert_eq!(w.read("cargo.log"), "", "{name} reached the build");
        assert!(w.bundle_files().is_empty(), "{name}");
    }
}

#[test]
fn bundle_local_pin_is_allowed_with_the_bench_override() {
    let mut w = bundle_cmd("bundle-pin-ok", &[BIN, "0.1.0", "--offline"]);
    std::fs::write(w.ws.join("Cargo.lock"), "source = \"git+file:///x#a\"\n").expect("lock");
    w.cmd.env("DDI_ALLOW_LOCAL_PIN", "1").assert().success();
}

#[test]
fn bundle_must_run_from_the_workspace_root() {
    let mut w = bundle_cmd("bundle-cwd", &[BIN, "0.1.0", "--offline"]);
    let sub = w.ws.join("sub");
    std::fs::create_dir_all(&sub).expect("sub");
    w.cmd
        .current_dir(&sub)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("run from the workspace root"));
    assert_eq!(w.read("cargo.log"), "");
}

#[test]
fn bundle_requests_only_standard_module_paths() {
    let server = lab();
    let mut w = bundle_cmd("bundle-paths", &[BIN, "0.2.1", "--mgmt-url", &server.url()]);
    with_creds(&mut w.cmd);
    w.cmd.assert().success();
    assert!(!server.paths().is_empty());
    assert!(
        server
            .paths()
            .iter()
            .all(|p| p.starts_with("/rest/v1/softwaremodules"))
    );
}

// --- review fixes ---

#[test]
fn next_version_ignores_proxy_variables_for_a_loopback_target() {
    // S1: loopback Mgmt traffic never goes through a proxy. The proxy variables are set after
    // `scrub`, so nothing hides them from the CLI.
    let server = lab();
    let proxy = bind_local();
    let proxy_url = format!(
        "http://127.0.0.1:{}",
        proxy.local_addr().expect("addr").port()
    );
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    for var in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        c.env(var, &proxy_url);
    }
    c.assert().success().stdout("0.2.1\n");
    assert!(
        !server.paths().is_empty(),
        "the request must reach the server"
    );
    proxy.set_nonblocking(true).expect("nonblocking");
    let err = proxy
        .accept()
        .expect_err("the proxy must see no connection");
    assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn next_version_device_reported_version_raises_the_proposal() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-attr", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .success()
        .stdout("0.7.1\n")
        .stderr(predicate::str::contains("note:").not());
    assert!(
        server
            .paths()
            .contains(&"/rest/v1/targets/dev-attr/attributes".to_string())
    );
}

#[test]
fn next_version_device_without_a_version_attribute_notes_it() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-one", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .success()
        .stdout("0.5.1\n")
        .stderr(predicate::str::contains(
            "device dev-one reports no \"version\" attribute",
        ));
}

#[test]
fn next_version_device_with_an_unparseable_reported_version_notes_it() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-junk", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .success()
        .stdout("0.5.1\n")
        .stderr(predicate::str::contains(
            "device dev-junk reports version \"v7\", which is not MAJOR.MINOR.PATCH",
        ));
}

#[test]
fn next_version_device_flashed_over_usb_uses_its_reported_version() {
    // installedDS answers 204 (nothing installed through the fleet), the attribute says 0.3.0.
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-usb", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert().success().stdout("0.3.1\n");
}

#[test]
fn next_version_device_without_attributes_and_without_installed_set() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-none", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .success()
        .stdout("0.2.1\n")
        .stderr(predicate::str::contains("reports no \"version\" attribute"));
}

#[test]
fn next_version_unknown_device_stops_before_the_attributes() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-gone", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert().code(1);
    assert!(server.paths().iter().all(|p| !p.ends_with("/attributes")));
}

#[test]
fn next_version_device_read_failure_is_an_error() {
    let server = lab();
    let mut c = next_version(&[BIN, "--device", "dev-boom", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("HTTP 500"));
}

#[test]
fn next_version_http_statuses_map_to_exit_codes() {
    for (status, code, needle) in [
        (403, 4, "rejected the credentials (HTTP 403)"),
        (429, 1, "answered HTTP 429"),
        (500, 1, "answered HTTP 500"),
    ] {
        let server = serve(Box::new(move |_, _| (status, String::new())));
        let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
        with_creds(&mut c);
        c.assert()
            .code(code)
            .stdout("")
            .stderr(predicate::str::contains(needle))
            .stderr(predicate::str::contains(PASSWORD).not());
    }
}

#[test]
fn next_version_does_not_follow_a_redirect_nor_send_the_credential_on() {
    let elsewhere = lab();
    let target = format!("{}/rest/v1/softwaremodules", elsewhere.url());
    let server = serve(Box::new(move |_, _| (302, target.clone())));
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("answered HTTP 302"));
    assert!(elsewhere.paths().is_empty(), "the redirect was followed");
}

#[test]
fn next_version_paging_rejects_a_total_below_the_entries_seen() {
    let server = serve(Box::new(|_, _| {
        (
            200,
            r#"{"size":1,"total":0,"content":[{"id":1,"name":"idf_c3_x-v0.1.4","version":"0.1.4"}]}"#
                .into(),
        )
    }));
    let mut c = next_version(&["idf_c3_x", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("GET /rest/v1/softwaremodules"))
        .stderr(predicate::str::contains("malformed answer"));
}

#[test]
fn next_version_paging_detects_a_server_that_ignores_offset() {
    let server = serve(Box::new(|_, _| {
        (
            200,
            r#"{"size":1,"total":5,"content":[{"id":1,"name":"idf_c3_x-v0.1.4","version":"0.1.4"}]}"#
                .into(),
        )
    }));
    let mut c = next_version(&["idf_c3_x", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("ignores \"offset\""))
        .stderr(predicate::str::contains("offset=1"));
}

#[test]
fn next_version_paging_ends_cleanly_on_an_empty_page() {
    // `total` promises more than the server has; the empty page is the end.
    let server = serve(Box::new(|path, _| {
        if path.contains("offset=0") {
            (
                200,
                r#"{"size":1,"total":9,"content":[{"id":1,"name":"idf_c3_x-v0.1.4","version":"0.1.4"}]}"#
                    .into(),
            )
        } else {
            (200, r#"{"size":0,"total":9,"content":[]}"#.into())
        }
    }));
    let mut c = next_version(&["idf_c3_x", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert().success().stdout("0.1.5\n");
}

#[test]
fn next_version_truncated_answer_is_a_failed_request_not_an_unreachable_backend() {
    let server =
        serve_raw(b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\nConnection: close\r\n\r\n{\"con");
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("GET /rest/v1/softwaremodules"))
        .stderr(predicate::str::contains("not reachable").not())
        .stderr(predicate::str::contains("port-forward").not());
}

#[test]
fn next_version_refuses_an_oversized_answer() {
    let server = serve(Box::new(|_, _| (200, " ".repeat(2 * 1024 * 1024))));
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("GET /rest/v1/softwaremodules"))
        .stderr(predicate::str::contains("reading the answer failed"));
}

#[test]
fn next_version_help_documents_the_partial_credential_exit_code() {
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["fleet", "next-version", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "only one of FLEET_MGMT_USER and FLEET_MGMT_PASSWORD being set",
        ));
}

#[test]
fn bundle_flash_size_is_validated_as_a_usage_error() {
    let mut w = bundle_cmd(
        "bundle-flash-size",
        &[BIN, "0.2.1", "--offline", "--flash-size", "4mb;ls"],
    );
    w.cmd
        .assert()
        .code(2)
        .stderr(predicate::str::contains("--flash-size"));
    assert_eq!(w.read("cargo.log"), "");
}

#[test]
fn bundle_flash_size_is_normalised_to_lowercase() {
    let mut w = bundle_cmd(
        "bundle-flash-case",
        &[BIN, "0.2.1", "--offline", "--flash-size", "8MB"],
    );
    w.cmd.assert().success();
    assert!(w.read("espflash.log").contains("--flash-size 8mb"));
}

#[test]
fn bundle_children_never_see_the_fleet_variables() {
    // S2: the CLI itself uses them (the fake server checks the header); no child gets them.
    let server = lab();
    let mut w = bundle_cmd("bundle-env", &[BIN, "0.2.1"]);
    with_creds(&mut w.cmd);
    w.cmd.env("FLEET_MGMT_URL", server.url());
    w.cmd.assert().success();
    assert!(!server.paths().is_empty());
    for dump in [
        "cargo-metadata",
        "cargo-+esp",
        "espflash-save-image",
        "git-rev-parse",
        "git-check-ignore",
    ] {
        let text = w.read(&format!("envs/{dump}.dump"));
        assert!(
            text.contains("PATH="),
            "{dump} did not run or dumped nothing"
        );
        assert!(
            !text.contains("FLEET_MGMT"),
            "{dump} inherited a fleet variable"
        );
        assert!(!text.contains(PASSWORD), "{dump} inherited the password");
    }
}

#[test]
fn bundle_refuses_a_symlinked_tmp_or_bundle_dir() {
    for (name, link_tmp) in [("bundle-link-tmp", true), ("bundle-link-out", false)] {
        let mut w = bundle_cmd(name, &[BIN, "0.2.1", "--offline"]);
        let elsewhere = w.root.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("elsewhere");
        if link_tmp {
            std::os::unix::fs::symlink(&elsewhere, w.ws.join("tmp")).expect("link");
        } else {
            std::fs::create_dir_all(w.ws.join("tmp")).expect("tmp");
            std::os::unix::fs::symlink(&elsewhere, w.out()).expect("link");
        }
        w.cmd
            .assert()
            .code(1)
            .stderr(predicate::str::contains("is a symlink"));
        assert_eq!(w.read("cargo.log"), "", "{name}");
        assert_eq!(
            std::fs::read_dir(&elsewhere).expect("dir").count(),
            0,
            "{name}"
        );
    }
}

#[test]
fn bundle_outside_a_git_repository_is_fine() {
    let mut w = bundle_cmd("bundle-no-repo", &[BIN, "0.2.1", "--offline"]);
    w.cmd.env("FAKE_GIT_INSIDE", "no").assert().success();
    assert!(!w.read("git.log").contains("check-ignore"));
}

#[test]
fn bundle_other_fatal_git_errors_are_errors() {
    let mut w = bundle_cmd("bundle-git-fatal", &[BIN, "0.2.1", "--offline"]);
    w.cmd
        .env("FAKE_GIT_INSIDE", "fatal")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("dubious ownership"));
    assert_eq!(w.read("cargo.log"), "");
    // check-ignore failing with 128 inside a repository is an error too, not "outside".
    let mut w = bundle_cmd("bundle-git-128", &[BIN, "0.2.1", "--offline"]);
    w.cmd
        .env("FAKE_GIT_RC", "128")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("`git check-ignore` failed"));
    assert_eq!(w.read("cargo.log"), "");
}

#[test]
fn bundle_failed_build_leaves_no_stale_bundle() {
    let mut w = bundle_cmd("bundle-stale-build", &[BIN, "0.2.1", "--offline"]);
    std::fs::create_dir_all(w.out()).expect("out");
    let name = format!("{BIN}-v0.2.1.bin");
    for suffix in ["", ".sha256", ".version", ".chip"] {
        std::fs::write(w.out().join(format!("{name}{suffix}")), "old").expect("stale");
    }
    w.cmd.env("FAKE_CARGO_EXIT", "7").assert().code(7);
    assert!(w.bundle_files().is_empty());
}

#[test]
fn bundle_sidecar_write_failure_removes_the_bundle() {
    // The fake espflash leaves a directory where the .sha256 file goes.
    let mut w = bundle_cmd("bundle-sidecar-fail", &[BIN, "0.2.1", "--offline"]);
    w.cmd
        .env("FAKE_ESPFLASH_MKDIR", ".sha256")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("cannot write"))
        .stdout(predicate::str::contains("Image:").not());
    let name = format!("{BIN}-v0.2.1.bin");
    assert!(!w.bundle_files().contains(&name));
    assert!(!w.bundle_files().contains(&format!("{name}.version")));
}

#[test]
fn bundle_keeps_the_used_versions_when_only_the_device_fails() {
    // C5: dev-boom's installedDS answers 500; the module list was fetched before.
    let server = lab();
    let mut w = bundle_cmd(
        "bundle-device-fails-used",
        &[
            BIN,
            "0.2.0",
            "--device",
            "dev-boom",
            "--mgmt-url",
            &server.url(),
        ],
    );
    with_creds(&mut w.cmd);
    w.cmd
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "device's version could not be read",
        ))
        .stderr(predicate::str::contains("already used on the fleet"));
    assert_eq!(w.read("cargo.log"), "");

    let mut w = bundle_cmd(
        "bundle-device-fails-below",
        &[
            BIN,
            "0.1.9",
            "--device",
            "dev-boom",
            "--mgmt-url",
            &server.url(),
        ],
    );
    with_creds(&mut w.cmd);
    w.cmd
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "device's version could not be read",
        ))
        .stderr(predicate::str::contains(
            "version 0.1.9 is not above every known version (highest: 0.2.0)",
        ));
}

#[test]
fn bundle_unknown_device_is_still_an_error() {
    let server = lab();
    let mut w = bundle_cmd(
        "bundle-device-gone",
        &[
            BIN,
            "0.9.0",
            "--device",
            "dev-gone",
            "--mgmt-url",
            &server.url(),
        ],
    );
    with_creds(&mut w.cmd);
    w.cmd
        .assert()
        .code(1)
        .stderr(predicate::str::contains("dev-gone"));
    assert_eq!(w.read("cargo.log"), "");
}

#[test]
fn bundle_device_reported_version_raises_the_proposal_and_the_warning() {
    let server = lab();
    let mut w = bundle_cmd(
        "bundle-device-attr",
        &[BIN, "--device", "dev-attr", "--mgmt-url", &server.url()],
    );
    with_creds(&mut w.cmd);
    w.cmd
        .write_stdin("\r\n")
        .assert()
        .success()
        .stderr(predicate::str::contains("version [0.7.1]: "));
    assert!(w.bundle_files().contains(&format!("{BIN}-v0.7.1.bin")));

    let mut w = bundle_cmd(
        "bundle-device-attr-warn",
        &[
            BIN,
            "0.6.0",
            "--device",
            "dev-attr",
            "--mgmt-url",
            &server.url(),
        ],
    );
    with_creds(&mut w.cmd);
    w.cmd.assert().success().stderr(predicate::str::contains(
        "version 0.6.0 is not above every known version (highest: 0.7.0)",
    ));
}

// --- devices ---

fn devices(args: &[&str]) -> Command {
    let mut c = cargo_bin_cmd!("rustyfarian-cli");
    scrub(&mut c);
    c.args(["fleet", "devices"]).args(args);
    c
}

fn target_json(id: &str) -> String {
    format!(
        r#"{{"controllerId":{id:?},"updateStatus":"in_sync","lastControllerRequestAt":1700000000000}}"#
    )
}

/// The lab backend plus `GET /rest/v1/targets` over `ids`, two entries per page.
fn devices_lab(ids: Vec<String>) -> Server {
    devices_lab_with(ids, &[], None)
}

/// As `devices_lab`; `targets` replaces the target JSON of the given ids, and `date` is the
/// `Date` header of every answer.
fn devices_lab_with(
    ids: Vec<String>,
    targets: &[(&str, &str)],
    date: Option<&'static str>,
) -> Server {
    let targets: Vec<(String, String)> = targets
        .iter()
        .map(|(i, j)| ((*i).to_string(), (*j).to_string()))
        .collect();
    serve_dated(
        Box::new(move |path, auth| {
            if auth != Some(AUTH) {
                return (401, String::new());
            }
            if let Some(q) = path.strip_prefix("/rest/v1/targets?") {
                let offset = q
                    .split('&')
                    .find_map(|kv| kv.strip_prefix("offset="))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let page: Vec<String> = ids
                    .iter()
                    .skip(offset)
                    .take(2)
                    .map(|i| {
                        targets
                            .iter()
                            .find(|(t, _)| t == i)
                            .map_or_else(|| target_json(i), |(_, j)| j.clone())
                    })
                    .collect();
                return (
                    200,
                    format!(
                        r#"{{"size":{},"total":{},"content":[{}]}}"#,
                        page.len(),
                        ids.len(),
                        page.join(",")
                    ),
                );
            }
            lab_answer(path, auth)
        }),
        date,
    )
}

const GOLDEN_DATE: &str = "Sun, 22 Nov 2026 10:15:30 GMT";
const GOLDEN_TARGETS: [(&str, &str); 3] = [
    (
        "dev-a1",
        r#"{"controllerId":"dev-a1","lastControllerRequestAt":1795342500000,"fleetHealth":"ok","fleetHealthReason":"action 3 finished","fleetLastFeedbackAt":1795342400000,"pollStatus":{"lastRequestAt":1795342500000,"nextExpectedRequestAt":1795342530000}}"#,
    ),
    (
        "dev-b2",
        r#"{"controllerId":"dev-b2","lastControllerRequestAt":1795342520000,"fleetHealth":"rolled_back","fleetHealthReason":"action 4 rolled back (1004)","fleetLastKnownInstalledVersion":"1.0.0"}"#,
    ),
    (
        "dev-c3",
        r#"{"controllerId":"dev-c3","fleetHealth":"never_polled","fleetHealthReason":"no poll yet"}"#,
    ),
];
const GOLDEN_TABLE: &str = "\
server now: 2026-11-22T10:15:30Z   poll interval: 30 s   devices: 3
ID      CHIP     INSTALLED           REPORTED  MISMATCH  HEALTH        REASON                       LAST POLL             LAST FEEDBACK         LAST ACTION
dev-a1  esp32c6  1.2.0               1.2.0     no        ok            action 3 finished            2026-11-22T10:15:00Z  2026-11-22T10:13:20Z  3 finished
dev-b2  -        1.0.0 (last known)  0.9.0     yes       rolled_back   action 4 rolled back (1004)  2026-11-22T10:15:20Z  -                     4 error 1004
dev-c3  -        unknown             -         no        never_polled  no poll yet                  -                     -                     -
";

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

fn stdout_of(c: &mut Command) -> String {
    let out = c.assert().success().get_output().stdout.clone();
    String::from_utf8(out).expect("utf8")
}

fn tokens(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

#[test]
fn devices_lean_table_over_two_pages_makes_no_per_device_request() {
    let server = devices_lab(ids(&["dev-one", "dev-none", "dev-attr"]));
    let mut c = devices(&["--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "devices: 3");
    assert_eq!(tokens(lines[1]), ["ID", "UPDATE", "LAST", "POLL", "AGO"]);
    assert_eq!(lines.len(), 5);
    assert_eq!(
        tokens(lines[2])[..3],
        ["dev-one", "in_sync", "2023-11-14T22:13:20Z"]
    );
    assert!(!out.contains("CHIP"));
    assert_eq!(
        server.paths(),
        vec![
            "/rest/v1/targets?offset=0&limit=100",
            "/rest/v1/targets?offset=2&limit=100"
        ]
    );
    assert!(server.auths().iter().all(|a| a.as_deref() == Some(AUTH)));
}

#[test]
fn devices_details_golden_table_from_the_fake_server() {
    let server = devices_lab_with(
        ids(&["dev-a1", "dev-b2", "dev-c3"]),
        &GOLDEN_TARGETS,
        Some(GOLDEN_DATE),
    );
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    assert_eq!(stdout_of(&mut c), GOLDEN_TABLE);
}

#[test]
fn devices_details_only_standard_routes() {
    let server = devices_lab_with(
        ids(&["dev-a1", "dev-b2", "dev-c3"]),
        &GOLDEN_TARGETS,
        Some(GOLDEN_DATE),
    );
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    stdout_of(&mut c);
    let paths = server.paths();
    assert!(
        paths.iter().all(|p| p.starts_with("/rest/v1/targets")),
        "{paths:?}"
    );
    assert!(paths.iter().all(|p| !p.contains("/rest/v1/fleet/")));
    assert!(paths.contains(&"/rest/v1/targets/dev-b2/actions?offset=0&limit=1".to_string()));
}

#[test]
fn devices_details_without_fleet_fields_dashes_health_reason_feedback() {
    // No Date header, no pollStatus, none of the fleet* fields: a real hawkBit.
    let server = devices_lab(ids(&["dev-one", "dev-none"]));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].starts_with("local now: 20"), "{}", lines[0]);
    assert!(lines[0].ends_with("Z   devices: 2"), "{}", lines[0]);
    assert!(!out.contains("poll interval:"));
    assert!(!out.contains("server now:"));
    // dev-one: installed 0.5.0, no attributes, newest action 7 finished 200.
    assert_eq!(
        tokens(lines[2]),
        [
            "dev-one",
            "-",
            "0.5.0",
            "-",
            "no",
            "-",
            "-",
            "2023-11-14T22:13:20Z",
            "-",
            "7",
            "finished",
            "200"
        ]
    );
    // dev-none: installedDS answers 204, attributes `{}`, no action.
    assert_eq!(
        tokens(lines[3]),
        [
            "dev-none",
            "-",
            "unknown",
            "-",
            "no",
            "-",
            "-",
            "2023-11-14T22:13:20Z",
            "-",
            "-"
        ]
    );
}

#[test]
fn devices_details_last_action_prefers_fleet_closing_code() {
    let server = devices_lab(ids(&["dev-close", "dev-closenull"]));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    let lines: Vec<&str> = out.lines().collect();
    let close = tokens(lines[2]);
    assert_eq!(close[0], "dev-close");
    assert_eq!(close[close.len() - 3..], ["5", "error", "1004"]);
    let null = tokens(lines[3]);
    assert_eq!(null[0], "dev-closenull");
    assert_eq!(null[null.len() - 2..], ["6", "error"]);
    assert!(!tokens(lines[3]).contains(&"50"), "{}", lines[3]);
}

#[test]
fn devices_details_unparseable_date_falls_back_to_local_now() {
    let server = devices_lab_with(
        ids(&["dev-one"]),
        &[],
        Some("Sunday, 22-Nov-26 10:15:30 GMT"),
    );
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    assert!(stdout_of(&mut c).starts_with("local now: 20"));
}

#[test]
fn devices_details_unknown_health_is_shown_and_exits_0() {
    let server = devices_lab_with(
        ids(&["dev-one"]),
        &[(
            "dev-one",
            r#"{"controllerId":"dev-one","fleetHealth":"brand_new_state"}"#,
        )],
        Some(GOLDEN_DATE),
    );
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    assert_eq!(
        tokens(out.lines().nth(2).expect("row"))[5],
        "brand_new_state"
    );
}

#[test]
fn devices_details_hostile_health_is_escaped() {
    let server = devices_lab_with(
        ids(&["dev-one"]),
        &[(
            "dev-one",
            r#"{"controllerId":"dev-one","fleetHealth":"x\u001b[2Jy","fleetHealthReason":"a\u202eb\nrow"}"#,
        )],
        Some(GOLDEN_DATE),
    );
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    assert!(
        !out.contains('\u{1b}') && !out.contains('\u{202e}'),
        "{out:?}"
    );
    assert!(out.contains("x\\u{1b}[2Jy"), "{out:?}");
    assert!(out.contains("a\\u{202e}b\\u{a}row"), "{out:?}");
    assert_eq!(out.lines().count(), 3);
}

#[test]
fn devices_details_fill_the_columns_and_dash_what_is_missing() {
    let server = devices_lab(ids(&["dev-one", "dev-none", "dev-attr", "dev-gone"]));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].ends_with("   devices: 4"), "{}", lines[0]);
    assert_eq!(
        tokens(lines[1])[..5],
        ["ID", "CHIP", "INSTALLED", "REPORTED", "MISMATCH"]
    );
    // The device columns, without the ID and the health columns.
    let cols = |i: usize| {
        let t = tokens(lines[i]);
        // CHIP INSTALLED REPORTED MISMATCH ... LAST ACTION (everything after LAST POLL/FEEDBACK).
        let mut v = t[1..5].to_vec();
        v.extend(&t[t.len() - 2..]);
        v
    };
    // dev-one: installed 0.5.0, no attributes, newest action 7 finished 200.
    assert_eq!(cols(2), ["-", "0.5.0", "-", "no", "finished", "200"]);
    // dev-attr: chip and reported version; reported 0.7.0 differs from installed 0.5.0.
    assert_eq!(
        tokens(lines[4])[..5],
        ["dev-attr", "esp32c3", "0.5.0", "0.7.0", "yes"]
    );
    assert_eq!(
        tokens(lines[4])[tokens(lines[4]).len() - 2..],
        ["9", "error"]
    );
    // dev-gone: 404 on the lookup, the row stays with dashes.
    assert_eq!(
        tokens(lines[5])[..5],
        ["dev-gone", "-", "unknown", "-", "no"]
    );
    let paths = server.paths();
    assert!(paths.contains(&"/rest/v1/targets/dev-none/installedDS".to_string()));
    assert!(paths.iter().all(|p| !p.contains("/rest/v1/fleet/")));
}

#[test]
fn devices_details_a_device_deleted_between_lookups_keeps_its_row_with_dashes() {
    // dev-half answers its attributes and then 404 on installedDS; dev-junk answers attributes
    // and installedDS and then 404 on actions. Neither ends the run, and no half-read cell shows.
    let server = devices_lab(ids(&["dev-half", "dev-junk"]));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].ends_with("   devices: 2"), "{}", lines[0]);
    for (i, id) in [(2, "dev-half"), (3, "dev-junk")] {
        assert_eq!(
            tokens(lines[i]),
            [
                id,
                "-",
                "unknown",
                "-",
                "no",
                "-",
                "-",
                "2023-11-14T22:13:20Z",
                "-",
                "-"
            ]
        );
    }
    let paths = server.paths();
    assert!(paths.contains(&"/rest/v1/targets/dev-half/installedDS".to_string()));
    assert!(
        !paths
            .iter()
            .any(|p| p.starts_with("/rest/v1/targets/dev-half/actions"))
    );
    assert!(
        paths
            .iter()
            .any(|p| p.starts_with("/rest/v1/targets/dev-junk/actions"))
    );
}

#[test]
fn devices_details_never_look_up_an_empty_or_dot_id() {
    // Ids come from the server: `..` would resolve to another route, an empty one to `//`.
    let server = devices_lab(ids(&["..", "", "."]));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines[0].ends_with("   devices: 3"), "{}", lines[0]);
    assert_eq!(tokens(lines[2])[0], "..");
    assert_eq!(tokens(lines[3])[0], "-");
    assert_eq!(tokens(lines[4])[0], ".");
    for line in &lines[2..] {
        assert_eq!(tokens(line)[1..5], ["-", "unknown", "-", "no"], "{line}");
    }
    assert!(
        server
            .paths()
            .iter()
            .all(|p| p.starts_with("/rest/v1/targets?")),
        "{:?}",
        server.paths()
    );
}

#[test]
fn devices_zero_devices_print_only_the_count() {
    let server = devices_lab_with(vec![], &[], Some(GOLDEN_DATE));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .success()
        .stdout("server now: 2026-11-22T10:15:30Z   devices: 0\n");
}

#[test]
fn devices_is_dispatched_and_reads_the_url_from_the_environment() {
    let server = devices_lab(ids(&["dev-one"]));
    let mut c = devices(&[]);
    with_creds(&mut c);
    c.env("FLEET_MGMT_URL", server.url())
        .assert()
        .success()
        .stdout(predicate::str::starts_with("devices: 1\n"))
        .stderr(predicate::str::contains("not implemented").not());
}

#[test]
fn devices_unreachable_backend_prints_the_hint_and_exits_3() {
    let (url, _port_guard) = closed_url();
    let mut c = devices(&["--mgmt-url", &url]);
    with_creds(&mut c);
    c.assert()
        .code(3)
        .stdout("")
        .stderr(predicate::str::contains(format!(
            "fleet backend is not reachable at {url}"
        )))
        .stderr(predicate::str::contains(
            "is the Management API reachable at",
        ));
}

#[test]
fn devices_rejected_credentials_exit_4_and_never_echo_them() {
    let server = devices_lab(ids(&["dev-one"]));
    let mut c = devices(&["--mgmt-url", &server.url()]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", "wrong-password-xyz-0123");
    with_root(&mut c);
    c.assert()
        .code(4)
        .stdout("")
        .stderr(predicate::str::contains("rejected the credentials"))
        .stderr(predicate::str::contains("wrong-password-xyz-0123").not())
        .stderr(predicate::str::contains(PASSWORD).not());
}

#[test]
fn devices_a_failing_lookup_ends_the_run_with_exit_1() {
    let server = devices_lab(ids(&["dev-one", "dev-boom"]));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("HTTP 500"))
        .stderr(predicate::str::contains("dev-boom"));
}

#[test]
fn devices_a_rejected_lookup_ends_the_run_with_exit_4() {
    // The list answers, then every per-device lookup is a 403.
    let server = serve(Box::new(|path, _| {
        if path.starts_with("/rest/v1/targets?") {
            (
                200,
                format!(
                    r#"{{"size":1,"total":1,"content":[{}]}}"#,
                    target_json("a1")
                ),
            )
        } else {
            (403, String::new())
        }
    }));
    let mut c = devices(&["--details", "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(4)
        .stdout("")
        .stderr(predicate::str::contains(
            "rejected the credentials (HTTP 403)",
        ));
}

#[test]
fn devices_detects_a_server_that_ignores_offset() {
    let server = serve(Box::new(|_, _| {
        (
            200,
            format!(
                r#"{{"size":1,"total":5,"content":[{}]}}"#,
                target_json("a1")
            ),
        )
    }));
    let mut c = devices(&["--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains("ignores \"offset\""))
        .stderr(predicate::str::contains("same first target"))
        .stderr(predicate::str::contains("module").not());
}

#[test]
fn devices_a_repeated_target_is_listed_once() {
    let server = serve(Box::new(|_, _| {
        (
            200,
            format!(
                r#"{{"size":2,"total":2,"content":[{},{}]}}"#,
                target_json("a1"),
                target_json("a1")
            ),
        )
    }));
    let mut c = devices(&["--mgmt-url", &server.url()]);
    with_creds(&mut c);
    assert!(stdout_of(&mut c).starts_with("devices: 1\n"));
}

#[test]
fn devices_hostile_ids_cannot_reach_the_terminal_raw() {
    let server = serve(Box::new(|_, _| {
        (
            200,
            r#"{"size":1,"total":1,"content":[{"controllerId":"evil\u001b[2J\nfake-row\u202e","updateStatus":"in_sync"}]}"#
                .into(),
        )
    }));
    let mut c = devices(&["--mgmt-url", &server.url()]);
    with_creds(&mut c);
    let out = stdout_of(&mut c);
    assert!(
        !out.contains('\u{1b}') && !out.contains('\u{202e}'),
        "{out:?}"
    );
    assert!(
        out.contains("evil\\u{1b}[2J\\u{a}fake-row\\u{202e}"),
        "{out:?}"
    );
    assert_eq!(out.lines().count(), 3);
}

#[test]
fn devices_watch_outside_10_to_9999_or_without_a_value_is_a_usage_error() {
    for args in [
        vec!["--watch", "9"],
        vec!["--watch", "10000"],
        vec!["--watch", "abc"],
        vec!["--watch"],
    ] {
        let mut c = devices(&args);
        c.assert()
            .code(2)
            .stdout("")
            .stderr(predicate::str::contains("--watch"));
    }
}

#[test]
fn devices_help_documents_watch_details_and_the_exit_codes() {
    cargo_bin_cmd!("rustyfarian-cli")
        .args(["fleet", "devices", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--watch <SECS>"))
        .stdout(predicate::str::contains("--details"))
        .stdout(predicate::str::contains("HEALTH"))
        .stdout(predicate::str::contains("https only (TLS 1.3)"))
        .stdout(predicate::str::contains("3 backend not reachable"));
}

// --- FLEET_ROOT_CERT ---

const ROOT_VAR: &str = "FLEET_ROOT_CERT";

/// An empty file in a sandbox: set, readable, and holding no certificate.
fn bad_root(name: &str) -> PathBuf {
    let path = sandbox(name).join("empty-root.crt");
    std::fs::write(&path, "").expect("empty root");
    path
}

fn root_error(path: &Path) -> impl predicates::Predicate<str> {
    predicate::str::contains("FLEET_ROOT_CERT").and(predicate::str::contains(
        path.to_string_lossy().into_owned(),
    ))
}

#[test]
fn root_cert_bad_file_fails_next_version_before_any_request() {
    let server = lab();
    let root = bad_root("root-nv");
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.env(ROOT_VAR, &root)
        .assert()
        .code(1)
        .stdout("")
        .stderr(root_error(&root));
    assert!(server.paths().is_empty());
}

#[test]
fn root_cert_garbage_der_fails_before_any_request() {
    let server = lab();
    let path = sandbox("root-garbage").join("garbage-root.crt");
    // base64 of "not a certificate": valid PEM framing, not a DER SEQUENCE.
    std::fs::write(
        &path,
        "-----BEGIN CERTIFICATE-----\nbm90IGEgY2VydGlmaWNhdGU=\n-----END CERTIFICATE-----\n",
    )
    .expect("garbage root");
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.env(ROOT_VAR, &path)
        .assert()
        .code(1)
        .stdout("")
        .stderr(root_error(&path).and(predicate::str::contains("not a usable certificate")));
    assert!(server.paths().is_empty());
}

#[test]
fn root_cert_bad_file_fails_devices_before_any_request() {
    let server = devices_lab(ids(&["dev-one"]));
    let root = bad_root("root-dev");
    let mut c = devices(&["--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.env(ROOT_VAR, &root)
        .assert()
        .code(1)
        .stdout("")
        .stderr(root_error(&root));
    assert!(server.paths().is_empty());
}

#[test]
fn root_cert_bad_file_fails_bundle_unless_offline() {
    let root = bad_root("root-bundle");
    let mut w = bundle_cmd("root-bundle-online", &[BIN, "0.2.1"]);
    w.cmd.env(ROOT_VAR, &root);
    w.cmd.assert().code(1).stderr(root_error(&root));
    assert_eq!(w.read("cargo.log"), "");

    let mut w = bundle_cmd("root-bundle-offline", &[BIN, "0.2.1", "--offline"]);
    w.cmd.env(ROOT_VAR, &root);
    w.cmd.assert().success().stderr("");
}

#[test]
fn root_cert_bad_file_fails_before_credential_prompt() {
    // No credentials set: reaching the credential step would be exit 4, not the root error.
    let server = lab();
    let root = bad_root("root-noprompt");
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    c.env(ROOT_VAR, &root)
        .assert()
        .code(1)
        .stderr(root_error(&root));
    assert!(server.paths().is_empty());
}

#[test]
fn root_cert_directory_and_missing_path_fail_naming_the_path() {
    let server = lab();
    let dir = sandbox("root-dir");
    let missing = dir.join("missing-root.crt");
    for path in [&dir, &missing] {
        let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
        with_creds(&mut c);
        c.env(ROOT_VAR, path)
            .assert()
            .code(1)
            .stderr(root_error(path).and(predicate::str::contains("cannot read")));
    }
    assert!(server.paths().is_empty());
}

#[test]
fn root_cert_empty_value_fails() {
    let server = lab();
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.env(ROOT_VAR, "")
        .assert()
        .code(1)
        .stderr(predicate::str::contains("FLEET_ROOT_CERT is empty"));
    assert!(server.paths().is_empty());
}

/// A root file holding the shared root `n` times (n = 2 widens trust, which is refused).
fn root_with_copies(name: &str, n: usize) -> PathBuf {
    let one = std::fs::read_to_string(shared_root_cert_path()).expect("shared root");
    let path = sandbox(name).join("copies-root.crt");
    std::fs::write(&path, one.repeat(n)).expect("write root");
    path
}

#[test]
fn root_cert_with_two_certificates_is_refused_before_any_request() {
    let server = lab();
    let path = root_with_copies("root-two", 2);
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.env(ROOT_VAR, &path)
        .assert()
        .code(1)
        .stdout("")
        .stderr(root_error(&path).and(predicate::str::contains("2 certificates")));
    assert!(server.paths().is_empty());
}

#[test]
fn root_cert_with_zero_certificates_is_refused_before_any_request() {
    let server = lab();
    let path = sandbox("root-zero").join("key-only-root.crt");
    std::fs::write(
        &path,
        "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
    )
    .expect("write root");
    let mut c = devices(&["--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.env(ROOT_VAR, &path)
        .assert()
        .code(1)
        .stdout("")
        .stderr(root_error(&path).and(predicate::str::contains("no PEM certificate")));
    assert!(server.paths().is_empty());
}

#[test]
fn root_cert_one_certificate_is_accepted() {
    let server = lab();
    let path = root_with_copies("root-one", 1);
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    with_creds(&mut c);
    c.env(ROOT_VAR, &path).assert().success().stdout("0.2.1\n");
}

#[test]
fn root_cert_unset_fails_every_networked_command_naming_the_variable() {
    let server = lab();
    let expect = predicate::str::contains("FLEET_ROOT_CERT is not set");
    let mut c = next_version(&[BIN, "--mgmt-url", &server.url()]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD);
    c.assert().code(1).stdout("").stderr(expect.clone());
    let mut c = devices(&["--mgmt-url", &server.url()]);
    c.env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD);
    c.assert().code(1).stdout("").stderr(expect.clone());
    assert!(server.paths().is_empty());
}

#[test]
fn bundle_without_a_root_fails_before_building_unless_offline() {
    let server = lab();
    let mut w = bundle_cmd(
        "root-unset-online",
        &[BIN, "0.2.1", "--mgmt-url", &server.url()],
    );
    w.cmd
        .env("FLEET_MGMT_USER", USER)
        .env("FLEET_MGMT_PASSWORD", PASSWORD);
    w.cmd
        .assert()
        .code(1)
        .stderr(predicate::str::contains("FLEET_ROOT_CERT is not set"));
    assert_eq!(w.read("cargo.log"), "");
    assert!(server.paths().is_empty());

    let mut w = bundle_cmd("root-unset-offline", &[BIN, "0.2.1", "--offline"]);
    w.cmd.assert().success().stderr("");
}

#[test]
fn root_cert_is_named_in_the_help_of_all_three_commands() {
    for args in [
        ["fleet", "next-version", "--help"],
        ["fleet", "bundle", "--help"],
        ["fleet", "devices", "--help"],
    ] {
        let mut c = cargo_bin_cmd!("rustyfarian-cli");
        scrub(&mut c);
        c.args(args)
            .assert()
            .success()
            .stdout(predicate::str::contains("FLEET_ROOT_CERT is required"))
            .stdout(predicate::str::contains("no public CA"));
    }
}

//! `portal open` and `portal submit` against fake portals (plain TCP servers on 127.0.0.1) and
//! fake `networksetup` / `nmcli` scripts on PATH. The real Wi-Fi is never touched, the binary runs
//! with a cleared environment and without a controlling terminal (so a prompt cannot hang a run).

#![cfg(any(target_os = "macos", target_os = "linux"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use tempfile::TempDir;

/// Listeners are bound under this lock, and `closed_url` keeps it for the whole test, so the
/// free port it hands out cannot be taken by another test meanwhile.
static PORTS: Mutex<()> = Mutex::new(());

const MIDWAY_FORM: &str = r#"<html><h1>Setup</h1><form method="post" action="/save">
<input type="hidden" name="_nonce" value="nonce-1">
<input name="wifi_ssid" value="">
<input type="password" name="wifi_pass">
<input name="mqtt_uri" value="">
<input name="mqtt_user" value="">
<input type="password" name="mqtt_pass">
<input name="mqtt_client" value="">
<input name="ota_url" value="http://ota.example/fw">
<input name="dev_name" value="watch-1">
<input type="submit" value="Save"></form></html>"#;

const RGB_FORM: &str = r#"<html><h1>Setup</h1><form method="post" action="/save">
<input type="hidden" name="_nonce" value="nonce-2">
<input name="wifi_ssid" value="HomeNet">
<input type="password" name="wifi_pass">
<input name="ddi_token" value="">
<input name="ota_url" value="http://ota.example/rgb">
<input name="dev_name" value="rgb-1">
</form></html>"#;

// ---- fake portal ----------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    body: String,
}

enum Reply {
    Answer(u16, String),
    /// Read the request, then close the connection without answering.
    Hang,
}

struct Fake {
    url: String,
    seen: Arc<Mutex<Vec<Req>>>,
}

impl Fake {
    fn posts(&self) -> Vec<Req> {
        let seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.iter()
            .filter(|r| r.method == "POST")
            .cloned()
            .collect()
    }
}

fn read_request(stream: &TcpStream) -> Option<Req> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next()?.to_string(), parts.next()?.to_string());
    let mut len = 0usize;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        if header.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = header.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(Req {
        method,
        path,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn serve(handler: impl Fn(&Req) -> Reply + Send + Sync + 'static) -> Fake {
    let _creation = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (handler, log) = (Arc::new(handler), seen.clone());
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (handler, log) = (handler.clone(), log.clone());
            thread::spawn(move || {
                let Some(req) = read_request(&stream) else {
                    return;
                };
                let reply = handler(&req);
                log.lock().unwrap_or_else(|e| e.into_inner()).push(req);
                if let Reply::Answer(status, body) = reply {
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let mut stream = &stream;
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                }
            });
        }
    });
    Fake { url, seen }
}

/// A portal that serves `form` on GET / and answers POST /save with `status` and `body`.
fn portal(form: &'static str, status: u16, body: &'static str) -> Fake {
    serve(move |req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => Reply::Answer(200, form.to_string()),
        ("POST", "/save") => Reply::Answer(status, body.to_string()),
        _ => Reply::Answer(404, String::new()),
    })
}

fn closed_url() -> (String, MutexGuard<'static, ()>) {
    let guard = PORTS.lock().unwrap_or_else(|e| e.into_inner());
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener);
    (url, guard)
}

// ---- running the binary ---------------------------------------------------------------------

struct Out {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Out {
    /// Nothing the run printed may contain any of `secrets`.
    fn assert_clean(&self, secrets: &[&str]) {
        for s in secrets {
            assert!(
                !self.stdout.contains(s),
                "stdout shows a secret: {}",
                self.stdout
            );
            assert!(
                !self.stderr.contains(s),
                "stderr shows a secret: {}",
                self.stderr
            );
        }
    }
}

struct Fixture {
    _root: TempDir,
    bin: PathBuf,
    log: PathBuf,
}

/// A fake tool: logs its argv, prints `$FAKE_OUT` (and its argv when `$FAKE_ECHO_ARGS` is set),
/// exits with `$FAKE_EXIT`. `networksetup` also answers the hardware-port listing.
const FAKE_TOOL: &str = "#!/bin/sh\n\
if [ \"$1\" = -listallhardwareports ]; then\n\
printf 'Hardware Port: Ethernet\\nDevice: en0\\n\\nHardware Port: Wi-Fi\\nDevice: en7\\n'\n\
exit 0\n\
fi\n\
echo \"$*\" >> \"$FAKE_LOG\"\n\
[ -z \"$FAKE_OUT\" ] || echo \"$FAKE_OUT\"\n\
[ -z \"$FAKE_ECHO_ARGS\" ] || echo \"args: $*\"\n\
exit ${FAKE_EXIT:-0}\n";

impl Fixture {
    fn new() -> Fixture {
        let root = TempDir::new().expect("tempdir");
        let dir = std::fs::canonicalize(root.path()).expect("canonicalize");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        for tool in ["networksetup", "nmcli"] {
            let path = bin.join(tool);
            std::fs::write(&path, FAKE_TOOL).expect("fake tool");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        Fixture {
            log: dir.join("tool.log"),
            bin,
            _root: root,
        }
    }

    /// The argv lines the fake join tool logged.
    fn joined(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// `portal <args>` with a cleared environment plus `envs`, no terminal, no stdin.
    fn run(&self, args: &[&str], envs: &[(&str, &str)]) -> Out {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rustyfarian-cli"));
        cmd.arg("portal")
            .args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("FAKE_LOG", &self.log)
            .envs(envs.iter().copied())
            .stdin(Stdio::null());
        // SAFETY: setsid is async-signal-safe; it only drops the controlling terminal.
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let out = cmd.output().expect("run the binary");
        Out {
            code: out.status.code().expect("exit code"),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}

fn submit(args: &[&str], envs: &[(&str, &str)], url: &str) -> Out {
    let mut all = vec!["submit", "--url", url];
    all.extend_from_slice(args);
    Fixture::new().run(&all, envs)
}

// ---- submit ---------------------------------------------------------------------------------

#[test]
fn a_midway_shaped_form_is_posted_in_order_with_only_its_fields() {
    let fake = portal(MIDWAY_FORM, 200, "ok");
    let out = submit(
        &[
            "--wifi-ssid",
            "Home Net",
            "--mqtt-uri",
            "mqtt://10.0.0.2:1883",
            "--mqtt-user-from-dev-name",
        ],
        &[
            ("PORTAL_WIFI_PASS", "w pass&1"),
            ("PORTAL_MQTT_PASS", "m=pw/9"),
        ],
        &fake.url,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "saved: the device restarts and joins \"Home Net\"\n"
    );
    let posts = fake.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].body,
        "_nonce=nonce-1&wifi_ssid=Home+Net&wifi_pass=w+pass%261\
         &mqtt_uri=mqtt%3A%2F%2F10.0.0.2%3A1883&mqtt_user=watch-1&mqtt_pass=m%3Dpw%2F9\
         &mqtt_client=&ota_url=http%3A%2F%2Fota.example%2Ffw&dev_name=watch-1"
    );
    assert!(out.stderr.contains(
        "wifi_ssid=\"Home Net\" mqtt_uri=\"mqtt://10.0.0.2:1883\" mqtt_user=\"watch-1\" mqtt_client=\"\" dev_name=\"watch-1\""
    ), "{}", out.stderr);
    out.assert_clean(&["w pass", "m=pw", "nonce-1"]);
}

#[test]
fn a_password_inside_the_mqtt_uri_is_posted_but_never_shown() {
    let fake = portal(MIDWAY_FORM, 200, "ok");
    let out = submit(
        &[
            "--wifi-ssid",
            "Net",
            "--mqtt-uri",
            "mqtt://bob:uripw9@10.0.0.2:1883",
        ],
        &[
            ("PORTAL_WIFI_PASS", "wpass123"),
            ("PORTAL_MQTT_PASS", "mpass123"),
        ],
        &fake.url,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stderr.contains("mqtt_uri=\"mqtt://***@10.0.0.2:1883\""),
        "{}",
        out.stderr
    );
    assert!(fake.posts()[0].body.contains("bob%3Auripw9%4010.0.0.2"));
    out.assert_clean(&["uripw9", "bob:"]);
}

#[test]
fn an_rgb_clock_shaped_form_posts_the_token_and_nothing_it_lacks() {
    let fake = portal(RGB_FORM, 200, "ok");
    let out = submit(
        &["--mqtt-uri", "mqtt://x", "--mqtt-user", "u"],
        &[
            ("PORTAL_WIFI_PASS", "home-pass"),
            ("PORTAL_DDI_TOKEN", "abcd1234"),
        ],
        &fake.url,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        fake.posts()[0].body,
        "_nonce=nonce-2&wifi_ssid=HomeNet&wifi_pass=home-pass&ddi_token=abcd1234\
         &ota_url=http%3A%2F%2Fota.example%2Frgb&dev_name=rgb-1"
    );
    assert!(
        out.stderr.contains("--mqtt-uri is ignored"),
        "{}",
        out.stderr
    );
    assert!(!out.stderr.contains("mqtt_uri=\""), "{}", out.stderr);
    out.assert_clean(&["home-pass", "abcd1234", "nonce-2"]);
}

#[test]
fn flag_beats_variable_beats_prefill_and_a_set_empty_variable_counts() {
    let fake = portal(RGB_FORM, 200, "ok");
    let out = submit(
        &["--dev-name", "from-flag"],
        &[
            ("PORTAL_DEV_NAME", "from-env"),
            ("PORTAL_WIFI_SSID", "EnvNet"),
            ("PORTAL_OTA_URL", ""),
            ("PORTAL_WIFI_PASS", ""),
            ("PORTAL_DDI_TOKEN", "t"),
        ],
        &fake.url,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        fake.posts()[0].body,
        "_nonce=nonce-2&wifi_ssid=EnvNet&wifi_pass=&ddi_token=t&ota_url=&dev_name=from-flag"
    );
}

#[test]
fn an_unset_secret_without_a_terminal_names_the_variable_and_posts_nothing() {
    let fake = portal(MIDWAY_FORM, 200, "ok");
    let out = submit(
        &["--wifi-ssid", "Net", "--mqtt-uri", "mqtt://x"],
        &[("PORTAL_MQTT_PASS", "pw")],
        &fake.url,
    );
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("PORTAL_WIFI_PASS"), "{}", out.stderr);
    assert!(fake.posts().is_empty());
    out.assert_clean(&["nonce-1"]);
}

#[test]
fn a_page_without_a_nonce_is_not_the_portal() {
    let fake = portal("<html><input name=\"wifi_ssid\"></html>", 200, "ok");
    let out = submit(&["--wifi-ssid", "Net"], &[], &fake.url);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("not the setup portal"),
        "{}",
        out.stderr
    );
    assert!(fake.posts().is_empty());
}

#[test]
fn a_page_that_is_not_200_is_not_the_portal() {
    let missing = serve(|_| Reply::Answer(404, "nope".into()));
    let out = submit(&[], &[], &missing.url);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("HTTP 404"), "{}", out.stderr);
}

#[test]
fn required_values_must_end_non_empty_and_name_flag_and_variable() {
    let fake = portal(MIDWAY_FORM, 200, "ok");
    let secrets = [("PORTAL_WIFI_PASS", "a"), ("PORTAL_MQTT_PASS", "b")];
    let out = submit(&["--mqtt-uri", "mqtt://x"], &secrets, &fake.url);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("--wifi-ssid") && out.stderr.contains("PORTAL_WIFI_SSID"),
        "{}",
        out.stderr
    );
    let out = submit(&["--wifi-ssid", "Net"], &secrets, &fake.url);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("--mqtt-uri") && out.stderr.contains("PORTAL_MQTT_URI"),
        "{}",
        out.stderr
    );
    assert!(fake.posts().is_empty());
}

#[test]
fn without_the_opt_in_an_empty_mqtt_user_stays_empty() {
    let fake = portal(MIDWAY_FORM, 200, "ok");
    let out = submit(
        &["--wifi-ssid", "Net", "--mqtt-uri", "mqtt://x"],
        &[("PORTAL_WIFI_PASS", ""), ("PORTAL_MQTT_PASS", "")],
        &fake.url,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(fake.posts()[0].body.contains("&mqtt_user=&mqtt_pass=&"));
}

#[test]
fn a_hostile_400_is_escaped_and_redacted() {
    let fake = portal(
        MIDWAY_FORM,
        400,
        "<h1>Rejected \x1b[31mred</h1><p>bad: hunter2-pw and nonce-1 &amp; more</p><form><input value=\"hunter2-pw\"></form>",
    );
    let out = submit(
        &["--wifi-ssid", "Net", "--mqtt-uri", "mqtt://x"],
        &[
            ("PORTAL_WIFI_PASS", "hunter2-pw"),
            ("PORTAL_MQTT_PASS", "other"),
        ],
        &fake.url,
    );
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("the portal rejected the form"),
        "{}",
        out.stderr
    );
    assert!(
        out.stderr.contains("bad: *** and *** & more"),
        "{}",
        out.stderr
    );
    assert!(!out.stderr.contains('\x1b'));
    out.assert_clean(&["hunter2-pw", "nonce-1"]);
}

#[test]
fn other_answers_map_to_their_exit_codes() {
    for (status, code, text) in [
        (403, 1, "nonce"),
        (409, 3, "already finished"),
        (500, 1, "HTTP 500"),
        (302, 1, "HTTP 302"),
    ] {
        let fake = portal(MIDWAY_FORM, status, "");
        let out = submit(
            &["--wifi-ssid", "Net", "--mqtt-uri", "mqtt://x"],
            &[("PORTAL_WIFI_PASS", "pw-a"), ("PORTAL_MQTT_PASS", "pw-b")],
            &fake.url,
        );
        assert_eq!(out.code, code, "{status}: {}", out.stderr);
        assert!(out.stderr.contains(text), "{status}: {}", out.stderr);
        out.assert_clean(&["pw-a", "pw-b"]);
    }
}

#[test]
fn a_post_that_is_accepted_and_then_dropped_is_exit_3_and_never_retried() {
    let fake = serve(|req| match req.method.as_str() {
        "GET" => Reply::Answer(200, RGB_FORM.to_string()),
        _ => Reply::Hang,
    });
    let out = submit(
        &[],
        &[("PORTAL_WIFI_PASS", "pw-a"), ("PORTAL_DDI_TOKEN", "tok")],
        &fake.url,
    );
    assert_eq!(out.code, 3, "{}", out.stderr);
    assert!(out.stderr.contains("may have saved"), "{}", out.stderr);
    assert_eq!(fake.posts().len(), 1, "never retried");
    out.assert_clean(&["pw-a", "tok", "nonce-2"]);
}

#[test]
fn an_unreachable_portal_is_exit_1_with_the_join_hint() {
    let (url, _guard) = closed_url();
    let out = submit(&[], &[], &url);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("portal open"), "{}", out.stderr);
    assert!(out.stderr.contains("Local Network"), "{}", out.stderr);
}

#[test]
fn a_url_that_is_not_a_private_http_ipv4_address_is_a_usage_error() {
    let fx = Fixture::new();
    for bad in [
        "https://192.168.4.1",
        "http://portal.local",
        "http://8.8.8.8",
        "http://192.168.4.1/save",
        "192.168.4.1",
    ] {
        for args in [
            vec!["submit", "--url", bad],
            vec!["open", "c4f4", "--url", bad],
        ] {
            let out = fx.run(&args, &[]);
            assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        }
    }
    assert!(fx.joined().is_empty());
}

// ---- open -----------------------------------------------------------------------------------

/// The argv the host's tool is expected to get for joining `ssid` (no passphrase).
fn expected_join(ssid: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("-setairportnetwork en7 {ssid}")
    } else {
        format!("--wait 20 device wifi connect {ssid}")
    }
}

#[test]
fn a_silent_join_then_an_answering_portal_succeeds() {
    let fake = serve(|_| Reply::Answer(200, "hello".into()));
    let fx = Fixture::new();
    let out = fx.run(&["open", "c4f4", "--url", &fake.url], &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        format!("portal of Rustyfarian-C4F4 is open at {}\n", fake.url)
    );
    assert_eq!(fx.joined(), [expected_join("Rustyfarian-C4F4")]);
}

#[test]
fn the_ssid_comes_from_the_prefix_or_verbatim_from_ssid() {
    let fake = serve(|_| Reply::Answer(200, String::new()));
    let fx = Fixture::new();
    let out = fx.run(
        &["open", "--prefix", "Foo", "00ff", "--url", &fake.url],
        &[],
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = fx.run(&["open", "--ssid", "My Net", "--url", &fake.url], &[]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        fx.joined(),
        [expected_join("Foo-00FF"), expected_join("My Net")]
    );
}

#[test]
fn a_bad_suffix_ssid_or_prefix_is_a_usage_error() {
    let fx = Fixture::new();
    let long = "x".repeat(28);
    let long_ssid = "x".repeat(33);
    for args in [
        vec!["open"],
        vec!["open", "c4f"],
        vec!["open", "c4fg"],
        vec!["open", "c4f4", "--ssid", "x"],
        vec!["open", "--ssid", ""],
        vec!["open", "--ssid", &long_ssid],
        vec!["open", "c4f4", "--prefix", ""],
        vec!["open", "c4f4", "--prefix", &long],
        vec!["open", "--ssid=-h"],
        vec!["open", "c4f4", "--prefix=-h"],
    ] {
        assert_eq!(fx.run(&args, &[]).code, 2, "{args:?}");
    }
    assert!(fx.joined().is_empty());
}

#[test]
fn a_failed_join_is_exit_1() {
    let fx = Fixture::new();
    let (url, _guard) = closed_url();
    let out = fx.run(
        &["open", "c4f4", "--url", &url],
        &[("FAKE_EXIT", "1"), ("FAKE_OUT", "no such network")],
    );
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("could not join"), "{}", out.stderr);
    assert!(out.stderr.contains("no such network"), "{}", out.stderr);
}

#[test]
fn networksetup_output_on_exit_0_is_a_failure_but_nmcli_output_is_not() {
    let fake = serve(|_| Reply::Answer(200, String::new()));
    let fx = Fixture::new();
    let out = fx.run(
        &["open", "c4f4", "--url", &fake.url],
        &[("FAKE_OUT", "Failed to join network.")],
    );
    if cfg!(target_os = "macos") {
        assert_eq!(out.code, 1);
        assert!(
            out.stderr.contains("Failed to join network."),
            "{}",
            out.stderr
        );
    } else {
        assert_eq!(out.code, 0, "{}", out.stderr);
    }
}

#[test]
fn a_portal_that_never_answers_is_exit_1_after_the_polls() {
    let fx = Fixture::new();
    let (url, _guard) = closed_url();
    let out = fx.run(
        &["open", "c4f4", "--url", &url],
        &[("RUSTYFARIAN_PORTAL_POLL_MS", "1")],
    );
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains(&format!(
            "joined Rustyfarian-C4F4, but the portal at {url} does not answer"
        )),
        "{}",
        out.stderr
    );
    assert!(out.stdout.is_empty());
}

#[test]
fn the_passphrase_goes_to_the_tool_but_never_to_stdout_or_stderr() {
    let fake = serve(|_| Reply::Answer(200, String::new()));
    let fx = Fixture::new();
    let psk = "s3cret-passphrase";
    let ok = fx.run(
        &["open", "c4f4", "--psk", "--url", &fake.url],
        &[("PORTAL_PSK", psk), ("FAKE_ECHO_ARGS", "1")],
    );
    ok.assert_clean(&[psk]);
    let argv = fx.joined();
    assert!(argv[0].ends_with(psk), "{argv:?}");
    // A tool that echoes its argv on failure is scrubbed.
    let failed = fx.run(
        &["open", "c4f4", "--psk", "--url", &fake.url],
        &[
            ("PORTAL_PSK", psk),
            ("FAKE_ECHO_ARGS", "1"),
            ("FAKE_EXIT", "1"),
        ],
    );
    assert_eq!(failed.code, 1);
    assert!(failed.stderr.contains("***"), "{}", failed.stderr);
    failed.assert_clean(&[psk]);
}

#[test]
fn an_unset_psk_without_a_terminal_names_the_variable_and_joins_nothing() {
    let fx = Fixture::new();
    let out = fx.run(&["open", "c4f4", "--psk"], &[]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("PORTAL_PSK"), "{}", out.stderr);
    assert!(fx.joined().is_empty());
}

#[test]
fn an_invalid_psk_is_refused_without_echoing_it() {
    let fx = Fixture::new();
    let out = fx.run(&["open", "c4f4", "--psk"], &[("PORTAL_PSK", "shrt")]);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("8 to 63"), "{}", out.stderr);
    out.assert_clean(&["shrt"]);
    assert!(fx.joined().is_empty());
}

#[test]
fn the_portal_secrets_do_not_reach_the_join_tool() {
    let fake = serve(|_| Reply::Answer(200, String::new()));
    let fx = Fixture::new();
    // This tool logs how many PORTAL_* variables it sees.
    let tool = if cfg!(target_os = "macos") {
        "networksetup"
    } else {
        "nmcli"
    };
    std::fs::write(
        fx.bin.join(tool),
        "#!/bin/sh\n\
         [ \"$1\" = -listallhardwareports ] && { printf 'Hardware Port: Wi-Fi\\nDevice: en7\\n'; exit 0; }\n\
         env | grep -c '^PORTAL_' >> \"$FAKE_LOG\"\n\
         exit 0\n",
    )
    .expect("spy tool");
    let out = fx.run(
        &["open", "c4f4", "--url", &fake.url],
        &[
            ("PORTAL_WIFI_PASS", "a"),
            ("PORTAL_MQTT_PASS", "b"),
            ("PORTAL_DDI_TOKEN", "c"),
            ("PORTAL_PSK", "d"),
            ("PORTAL_WIFI_SSID", "e"),
        ],
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    // Only the non-secret PORTAL_WIFI_SSID is left.
    assert_eq!(fx.joined(), ["1"]);
}

//! `portal`: provisioning through a device's setup portal (ADR-013).
//!
//! `open` joins the device's access point and waits for the portal; `submit` reads the portal's
//! form and posts it. The portal speaks plain http on a private network, so the URL is checked
//! (`PortalUrl`) and the HTTP agent here is its own: no TLS, no proxy, no redirects.
//!
//! Secrets come from the environment or a no-echo prompt, never from flags or files, and never
//! appear in an error, a log line or output: their holders redact in `Debug`.

mod form;
mod psk;
mod wifi;

use std::fmt;
use std::io::{Read as _, Write as _};
use std::net::Ipv4Addr;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, bail};

use crate::bench_http::safe;
use crate::board::Os;
use crate::cli::{PortalOpenArgs, PortalSubmitArgs};
use crate::fleet::StdoutWrite;
use crate::ui;
use form::{Form, Secrets};
pub use psk::run as run_psk;
pub use wifi::{parse_prefix, parse_psk, parse_ssid, parse_suffix};

pub const ENV_PSK: &str = "PORTAL_PSK";
pub const ENV_WIFI_PASS: &str = "PORTAL_WIFI_PASS";
pub const ENV_MQTT_PASS: &str = "PORTAL_MQTT_PASS";
pub const ENV_DDI_TOKEN: &str = "PORTAL_DDI_TOKEN";
/// The variables `proc::command` keeps from every child process.
pub const SECRET_ENV: [&str; 4] = [ENV_PSK, ENV_WIFI_PASS, ENV_MQTT_PASS, ENV_DDI_TOKEN];

/// Test hook (like `RUSTYFARIAN_DEV_DIR`): the pause between two polls of `open`, in ms.
const ENV_POLL_MS: &str = "RUSTYFARIAN_PORTAL_POLL_MS";
const POLL_ATTEMPTS: u32 = 15;
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const POLL_TIMEOUT: Duration = Duration::from_secs(2);
const GET_TIMEOUT: Duration = Duration::from_secs(10);
const POST_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// A portal page is small; anything beyond this is cut off.
const MAX_BODY: u64 = 1 << 20;

// ---- errors ---------------------------------------------------------------------------------

/// A failure of `submit` that carries its exit class: 1 nothing was changed or the portal said
/// no, 3 the outcome is unknown (the request may have been applied). `main` downcasts it.
#[derive(Debug)]
pub struct PortalError {
    code: u8,
    message: String,
}

impl PortalError {
    pub(crate) fn refused(message: impl Into<String>) -> PortalError {
        PortalError {
            code: 1,
            message: message.into(),
        }
    }

    pub(crate) fn unknown_outcome(message: impl Into<String>) -> PortalError {
        PortalError {
            code: 3,
            message: message.into(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        self.code
    }
}

impl fmt::Display for PortalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PortalError {}

// ---- the portal's address -------------------------------------------------------------------

/// `http://<private IPv4>[:port]`, nothing else: the form carries a nonce and, maybe, secrets,
/// so it only goes to an address on this machine's own network, in the clear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalUrl {
    /// `http://host[:port]`, no trailing slash.
    text: String,
    host: Ipv4Addr,
}

impl PortalUrl {
    pub fn parse(text: &str) -> Result<PortalUrl, String> {
        let rest = text
            .strip_prefix("http://")
            .ok_or("only plain http:// is accepted (the portal has no TLS)")?;
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        if !path.is_empty() {
            return Err("no path is allowed, only the portal's address".to_string());
        }
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        let ip: Ipv4Addr = host
            .parse()
            .map_err(|_| "the host must be an IPv4 address (no name, no IPv6)".to_string())?;
        if !(ip.is_private() || ip.is_link_local() || ip.is_loopback()) {
            return Err(format!(
                "{ip} is not a private, link-local or loopback address; the portal is never on a public one"
            ));
        }
        if let Some(port) = port {
            let valid = !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|p| p != 0);
            if !valid {
                return Err("the port must be a number from 1 to 65535".to_string());
            }
        }
        Ok(PortalUrl {
            text: format!("http://{authority}"),
            host: ip,
        })
    }

    fn join(&self, path: &str) -> String {
        format!("{}{path}", self.text)
    }
}

impl fmt::Display for PortalUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

pub fn parse_url(text: &str) -> Result<PortalUrl, String> {
    PortalUrl::parse(text)
}

// ---- http -----------------------------------------------------------------------------------

struct Reply {
    status: u16,
    body: String,
}

/// A failed request, reduced to what is safe to show: whether anything could have reached the
/// portal, and a class. Never the ureq error itself (its text may carry the URL or more).
struct Transport {
    nothing_sent: bool,
    class: &'static str,
}

impl Transport {
    fn from_ureq(e: &ureq::Error) -> Transport {
        use std::io::ErrorKind as K;
        let (nothing_sent, class) = match e {
            ureq::Error::HostNotFound
            | ureq::Error::ConnectionFailed
            | ureq::Error::ConnectProxyFailed(_) => (true, "no connection could be made"),
            ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) => {
                (true, "the connection attempt timed out")
            }
            ureq::Error::Timeout(_) => (false, "timed out"),
            ureq::Error::Io(io) => match io.kind() {
                K::ConnectionRefused
                | K::HostUnreachable
                | K::NetworkUnreachable
                | K::AddrNotAvailable => (true, "connection refused or unreachable"),
                K::TimedOut | K::WouldBlock => (false, "timed out"),
                _ => (false, "connection lost"),
            },
            _ => (false, "unexpected transport error"),
        };
        Transport {
            nothing_sent,
            class,
        }
    }

    fn lost() -> Transport {
        Transport {
            nothing_sent: false,
            class: "connection lost",
        }
    }
}

/// A fresh agent per request (no pooled connection to go stale): plain http, no proxy, no
/// redirect, statuses are answers and not errors.
fn agent(timeout: Duration) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_resolve(Some(CONNECT_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(timeout))
        .user_agent(concat!("rustyfarian-cli/", env!("CARGO_PKG_VERSION")))
        .build();
    ureq::Agent::new_with_config(config)
}

fn reply(response: ureq::http::Response<ureq::Body>) -> Result<Reply, Transport> {
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_BODY)
        .read_to_end(&mut bytes)
        .map_err(|_| Transport::lost())?;
    Ok(Reply {
        status,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

fn get(url: &PortalUrl, path: &str, timeout: Duration) -> Result<Reply, Transport> {
    let response = agent(timeout)
        .get(url.join(path))
        .call()
        .map_err(|e| Transport::from_ureq(&e))?;
    reply(response)
}

fn post_form(
    url: &PortalUrl,
    path: &str,
    body: String,
    timeout: Duration,
) -> Result<Reply, Transport> {
    let response = agent(timeout)
        .post(url.join(path))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .send(body)
        .map_err(|e| Transport::from_ureq(&e))?;
    reply(response)
}

// ---- environment ----------------------------------------------------------------------------

/// A variable that is set counts, even empty. The value of a bad one is never named.
fn env_text(name: &str) -> anyhow::Result<Option<String>> {
    match std::env::var(name) {
        Ok(v) => Ok(Some(v)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => bail!("{name} is not valid UTF-8"),
    }
}

/// A secret: its variable if set (even empty), else a no-echo prompt.
fn secret(env_name: &str, prompt: &str) -> anyhow::Result<String> {
    match env_text(env_name)? {
        Some(value) => Ok(value),
        None => ui::prompt_secret(prompt, env_name),
    }
}

// ---- open -----------------------------------------------------------------------------------

pub fn open(args: PortalOpenArgs) -> anyhow::Result<ExitCode> {
    let ssid = match (args.ssid, args.suffix) {
        (Some(ssid), _) => ssid,
        (None, Some(suffix)) => format!("{}-{suffix}", args.prefix),
        (None, None) => bail!("name the access point: a SUFFIX or --ssid"),
    };
    let shown = safe(&ssid);
    let psk = if args.psk {
        let prompt = format!("Wi-Fi passphrase for \"{shown}\": ");
        let psk = secret(ENV_PSK, &prompt)?;
        parse_psk(&psk).map_err(|e| anyhow::anyhow!("the passphrase of \"{shown}\" {e}"))?;
        Some(psk)
    } else {
        None
    };

    eprintln!("Joining the access point {shown} (this machine leaves its current Wi-Fi)...");
    wifi::join(
        Os::current(),
        &ssid,
        psk.as_deref(),
        args.wifi_device.as_deref(),
    )?;
    drop(psk);

    wait_for_portal(&args.url, &shown)?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "portal of {shown} is open at {}", args.url)
        .context(StdoutWrite("failed to write to stdout"))?;
    Ok(ExitCode::SUCCESS)
}

fn poll_interval() -> Duration {
    std::env::var(ENV_POLL_MS)
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(POLL_INTERVAL, Duration::from_millis)
}

/// The address arrives a moment after the join, so ask a few times.
fn wait_for_portal(url: &PortalUrl, ssid: &str) -> anyhow::Result<()> {
    let interval = poll_interval();
    for attempt in 1..=POLL_ATTEMPTS {
        if get(url, "/", POLL_TIMEOUT).is_ok() {
            return Ok(());
        }
        if attempt < POLL_ATTEMPTS {
            eprintln!("waiting for the portal at {url} ({attempt}/{POLL_ATTEMPTS})...");
            std::thread::sleep(interval);
        }
    }
    bail!("joined {ssid}, but the portal at {url} does not answer")
}

// ---- submit ---------------------------------------------------------------------------------

/// The non-secret fields, looked up by form field name: field, flag, variable.
const PLAIN: [(&str, &str, &str); 6] = [
    ("wifi_ssid", "--wifi-ssid", "PORTAL_WIFI_SSID"),
    ("mqtt_uri", "--mqtt-uri", "PORTAL_MQTT_URI"),
    ("mqtt_user", "--mqtt-user", "PORTAL_MQTT_USER"),
    ("mqtt_client", "--mqtt-client", "PORTAL_MQTT_CLIENT"),
    ("ota_url", "--ota-url", "PORTAL_OTA_URL"),
    ("dev_name", "--dev-name", "PORTAL_DEV_NAME"),
];

/// The value of a non-secret field the form has: flag, else variable (set counts, even empty),
/// else the form's prefill. `None` when the form lacks the field.
fn plain_value(form: &Form, name: &str, flag: Option<String>) -> anyhow::Result<Option<String>> {
    let Some(&(_, flag_name, env_name)) = PLAIN.iter().find(|(n, _, _)| *n == name) else {
        return Ok(None);
    };
    if !form.has(name) {
        if flag.is_some() {
            eprintln!("note: the portal's form has no {name} field; {flag_name} is ignored");
        }
        return Ok(None);
    }
    if flag.is_some() {
        return Ok(flag);
    }
    if let Some(value) = env_text(env_name)? {
        return Ok(Some(value));
    }
    Ok(Some(form.prefill(name).unwrap_or_default().to_string()))
}

/// The `user:pass` part of `scheme://user:pass@host/...`, as a byte range into `uri`.
fn userinfo_range(uri: &str) -> Option<std::ops::Range<usize>> {
    let start = uri.find("://")? + "://".len();
    let authority = &uri[start..];
    let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let at = authority[..end].rfind('@')?;
    Some(start..start + at)
}

/// The URI with any `user:pass@` replaced by `***@`, for the line that is shown.
fn hide_userinfo(uri: &str) -> String {
    match userinfo_range(uri) {
        Some(r) => format!("{}***{}", &uri[..r.start], &uri[r.end..]),
        None => uri.to_string(),
    }
}

/// The password inside the URI's userinfo, if there is one.
fn userinfo_password(uri: &str) -> Option<String> {
    let info = &uri[userinfo_range(uri)?];
    info.split_once(':')
        .map(|(_, pass)| pass.to_string())
        .filter(|p| !p.is_empty())
}

fn fetch_form(url: &PortalUrl) -> anyhow::Result<Form> {
    let reply = get(url, "/", GET_TIMEOUT).map_err(|t| {
        anyhow::anyhow!(
            "could not read the portal at {url}/: {}.\n\
             Join the device's access point first (`portal open`). On macOS, a terminal needs \
             Local Network permission (System Settings > Privacy & Security > Local Network). \
             If a captive-portal pop-up shows, choose Cancel > Use Without Internet.",
            t.class
        )
    })?;
    if reply.status != 200 {
        bail!(
            "{url}/ answered HTTP {}: this is not the setup portal",
            reply.status
        );
    }
    Form::parse(&reply.body)
}

pub fn submit(args: PortalSubmitArgs) -> anyhow::Result<ExitCode> {
    let url = args.url;
    let form = fetch_form(&url)?;
    let nonce = form.nonce()?.to_string();
    if !form.has("wifi_ssid") {
        bail!("{url}/ has a nonce but no wifi_ssid field: this is not the setup portal");
    }

    let wifi_ssid = plain_value(&form, "wifi_ssid", args.wifi_ssid)?;
    let mqtt_uri = plain_value(&form, "mqtt_uri", args.mqtt_uri)?;
    let mut mqtt_user = plain_value(&form, "mqtt_user", args.mqtt_user)?;
    let mqtt_client = plain_value(&form, "mqtt_client", args.mqtt_client)?;
    let ota_url = plain_value(&form, "ota_url", args.ota_url)?;
    let dev_name = plain_value(&form, "dev_name", args.dev_name)?;

    let wifi_ssid = wifi_ssid.unwrap_or_default();
    if wifi_ssid.is_empty() {
        bail!("wifi_ssid is empty: pass --wifi-ssid or set PORTAL_WIFI_SSID");
    }
    if mqtt_uri.as_deref() == Some("") {
        bail!("mqtt_uri is empty: pass --mqtt-uri or set PORTAL_MQTT_URI");
    }
    if args.mqtt_user_from_dev_name && mqtt_user.as_deref() == Some("") {
        mqtt_user = dev_name.clone().filter(|d| !d.is_empty()).or(mqtt_user);
    }

    let ssid_shown = safe(&wifi_ssid);
    let wifi_pass = match form.has("wifi_pass") {
        true => Some(secret(
            ENV_WIFI_PASS,
            &format!("Wi-Fi password for \"{ssid_shown}\" (empty for an open network): "),
        )?),
        false => None,
    };
    let mqtt_pass = match form.has("mqtt_pass") {
        true => Some(secret(
            ENV_MQTT_PASS,
            &format!(
                "MQTT password for user \"{}\": ",
                safe(mqtt_user.as_deref().unwrap_or_default())
            ),
        )?),
        false => None,
    };
    let ddi_token = match form.has("ddi_token") {
        true => Some(secret(
            ENV_DDI_TOKEN,
            "DDI token (32 to 64 lowercase hex): ",
        )?),
        false => None,
    };

    // Only the allowlisted non-secrets are ever shown.
    let mut shown = String::new();
    let uri_shown = mqtt_uri.as_deref().map(hide_userinfo);
    for (name, value) in [
        ("wifi_ssid", Some(&wifi_ssid)),
        ("mqtt_uri", uri_shown.as_ref()),
        ("mqtt_user", mqtt_user.as_ref()),
        ("mqtt_client", mqtt_client.as_ref()),
        ("dev_name", dev_name.as_ref()),
    ] {
        if let Some(v) = value {
            shown.push_str(&format!(" {name}=\"{}\"", safe(v)));
        }
    }
    eprintln!("submitting to {url}:{shown}");

    // The order of the portal's own form.
    let fields: [(&str, Option<&String>); 10] = [
        ("_nonce", Some(&nonce)),
        ("wifi_ssid", Some(&wifi_ssid)),
        ("wifi_pass", wifi_pass.as_ref()),
        ("mqtt_uri", mqtt_uri.as_ref()),
        ("mqtt_user", mqtt_user.as_ref()),
        ("mqtt_pass", mqtt_pass.as_ref()),
        ("mqtt_client", mqtt_client.as_ref()),
        ("ddi_token", ddi_token.as_ref()),
        ("ota_url", ota_url.as_ref()),
        ("dev_name", dev_name.as_ref()),
    ];
    let body = form::encode(
        fields
            .iter()
            .filter_map(|(k, v)| v.map(|v| (*k, v.as_str()))),
    );
    // Kept only to scrub the portal's answer, which may reflect them; gone after this function.
    // A password inside the MQTT URI (`mqtt://user:pass@host`) is a secret too.
    let uri_pass = mqtt_uri.as_deref().and_then(userinfo_password);
    let secrets = Secrets::new([Some(nonce), wifi_pass, mqtt_pass, ddi_token, uri_pass]);

    let host = url.host;
    let reply = post_form(&url, "/save", body, POST_TIMEOUT).map_err(|t| {
        if t.nothing_sent {
            PortalError::refused(format!(
                "could not reach the portal at {host}: {}; nothing was sent",
                t.class
            ))
        } else {
            PortalError::unknown_outcome(format!(
                "no answer from the portal at {host} after the form was sent ({}): the device \
                 may have saved and restarted; check that it joined \"{ssid_shown}\" before \
                 running `portal submit` again",
                t.class
            ))
        }
    })?;

    let message = form::outcome(reply.status, &reply.body, &wifi_ssid, &secrets)?;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{message}").context(StdoutWrite("failed to write to stdout"))?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_plain_http_to_a_private_ipv4_literal() {
        for ok in [
            "http://192.168.4.1",
            "http://192.168.4.1/",
            "http://10.1.2.3:8080",
            "http://172.16.0.1",
            "http://172.31.255.255",
            "http://169.254.1.1",
            "http://127.0.0.1:9",
        ] {
            assert!(PortalUrl::parse(ok).is_ok(), "{ok}");
        }
        assert_eq!(
            PortalUrl::parse("http://192.168.4.1/")
                .expect("url")
                .to_string(),
            "http://192.168.4.1"
        );
        for bad in [
            "https://192.168.4.1",
            "192.168.4.1",
            "http://portal.local",
            "http://8.8.8.8",
            "http://172.32.0.1",
            "http://[::1]",
            "http://192.168.4.1/save",
            "http://192.168.4.1//",
            "http://192.168.4.1:0",
            "http://192.168.4.1:+80",
            "http://192.168.4.1:99999",
            "http://192.168.4.1:",
            "http://user@192.168.4.1",
            "http://192.168.4.1?x=1",
            "http://192.168.4.1#x",
            "http://",
        ] {
            assert!(PortalUrl::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_userinfo_of_an_mqtt_uri_is_hidden_and_its_password_is_a_secret() {
        assert_eq!(
            hide_userinfo("mqtt://bob:s3cret@host:1883/x@y"),
            "mqtt://***@host:1883/x@y"
        );
        assert_eq!(hide_userinfo("mqtt://host:1883"), "mqtt://host:1883");
        assert_eq!(hide_userinfo("mqtt://host/p@q"), "mqtt://host/p@q");
        assert_eq!(
            userinfo_password("mqtt://bob:s3cret@host").as_deref(),
            Some("s3cret")
        );
        assert_eq!(userinfo_password("mqtt://bob@host"), None);
        assert_eq!(userinfo_password("mqtt://host"), None);
    }

    #[test]
    fn a_portal_error_carries_its_exit_class() {
        assert_eq!(PortalError::refused("x").exit_code(), 1);
        assert_eq!(PortalError::unknown_outcome("x").exit_code(), 3);
    }
}

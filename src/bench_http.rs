//! The bench client's transport: JSON over http(s) to the bench host's `serve`, the way
//! `rustyfarian_bench/client.py` does it (ADR-010). A client only; nothing here serves anything.
//!
//! The rules: https trusts exactly the one certificate of `RUSTYFARIAN_BENCH_CA` (TLS 1.3, the
//! connector of the fleet client), plain http is allowed; a redirect is never followed, so the
//! bearer token goes to the URL the operator named and nowhere else; a loopback target never
//! goes through a proxy; the token appears in no message and no `Debug`. Errors read
//! `<url>: <code> <detail>`, with a hint for a 401 and for a certificate that did not verify.

use std::ffi::OsStr;
use std::fmt;
use std::io::Read as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::fleet::host_is_loopback;
use crate::fleet::text::is_hostile;
use crate::fleet::tls::{self, FleetTlsConnector, Policy};

pub const ENV_TOKEN: &str = "RUSTYFARIAN_BENCH_TOKEN";
pub const ENV_CA: &str = "RUSTYFARIAN_BENCH_CA";

/// An upload of a whole image gets this long for every single read or write (not in total).
pub const POST_TIMEOUT: Duration = Duration::from_secs(120);
pub const GET_TIMEOUT: Duration = Duration::from_secs(30);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The largest reply read. A job log is text; this is far above any real one.
const REPLY_MAX: u64 = 8 * 1024 * 1024;
/// How much of an error body is read to find its `detail`.
const ERROR_BODY_MAX: u64 = 64 * 1024;
/// Largest CA file read; one certificate is a kilobyte or two.
const CA_FILE_MAX: u64 = 1 << 20;
/// How often a request waits for the interrupt flag between looks at its answer.
const INTERRUPT_POLL: Duration = Duration::from_millis(100);

/// Why a request produced no answer. Callers branch on it: a failure exits 2, an interrupt 130.
#[derive(Debug, PartialEq, Eq)]
pub enum RemoteError {
    /// The full line to print, `<url>: ...`, already safe for a terminal.
    Failed(String),
    /// The interrupt flag was set while the request was in flight.
    Interrupted,
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RemoteError::Failed(msg) => f.write_str(msg),
            RemoteError::Interrupted => f.write_str("interrupted"),
        }
    }
}

impl std::error::Error for RemoteError {}

/// Text from the bench host or the network, with control and invisible characters shown as `?`.
pub fn safe(text: &str) -> String {
    text.chars()
        .map(|c| if is_hostile(c) { '?' } else { c })
        .collect()
}

/// Longest ANSI CSI sequence (ESC, `[`, parameters, final byte) that is removed; a longer run is
/// not taken for a sequence and its ESC is shown as `?`.
const MAX_CSI: usize = 32;

/// A whole log in one piece, through `LogFilter` (the streaming code uses the filter directly).
#[cfg(test)]
pub fn safe_log(text: &str) -> String {
    let mut filter = LogFilter::default();
    let mut out = filter.push(text);
    out.push_str(&filter.finish());
    out
}

/// Cleans a job log that arrives in arbitrary chunks. Complete ANSI CSI sequences (colours, erase
/// line, ...) are removed; `\n` and `\t` stay; `\r\n` becomes `\n`; every other control or
/// invisible character (a lone ESC, ESC without `[`, C1 such as 0x9B, a lone `\r`) is shown as
/// `?`. A sequence cut off at the end of a chunk, or a trailing `\r`, is held back and prepended
/// to the next chunk (display only; the server's byte offsets are untouched); `finish` flushes it
/// with the normal rules, so an incomplete sequence becomes `?` followed by its remaining text.
#[derive(Debug, Default)]
pub struct LogFilter {
    pending: String,
}

impl LogFilter {
    pub fn push(&mut self, chunk: &str) -> String {
        let text = std::mem::take(&mut self.pending) + chunk;
        let (out, held) = filter(&text, false);
        self.pending = text[held..].to_string();
        out
    }

    pub fn finish(&mut self) -> String {
        let text = std::mem::take(&mut self.pending);
        filter(&text, true).0
    }
}

/// The cleaned text and the byte index where an undecided tail starts (`text.len()` if none).
/// With `at_end` the tail is decided as if no more text follows.
fn filter(text: &str, at_end: bool) -> (String, usize) {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let (at, c) = chars[i];
        match c {
            '\n' | '\t' => out.push(c),
            '\r' => match chars.get(i + 1) {
                Some((_, '\n')) => {}
                None if !at_end => return (out, at),
                _ => out.push('?'),
            },
            '\u{1b}' => match csi_end(&chars[i..]) {
                Csi::Complete(len) => {
                    i += len;
                    continue;
                }
                Csi::Incomplete if !at_end => return (out, at),
                Csi::Incomplete | Csi::Not => out.push('?'),
            },
            c if is_hostile(c) => out.push('?'),
            c => out.push(c),
        }
        i += 1;
    }
    (out, text.len())
}

enum Csi {
    /// A whole sequence of this many characters.
    Complete(usize),
    /// A valid start that the text ends in the middle of.
    Incomplete,
    Not,
}

/// Reads the sequence starting at the ESC in `rest[0]`.
fn csi_end(rest: &[(usize, char)]) -> Csi {
    match rest.get(1) {
        None => return Csi::Incomplete,
        Some((_, '[')) => {}
        Some(_) => return Csi::Not,
    }
    for (n, (_, c)) in rest.iter().enumerate().skip(2) {
        if n + 1 > MAX_CSI {
            return Csi::Not;
        }
        match c {
            '\u{20}'..='\u{3F}' => {}
            '\u{40}'..='\u{7E}' => return Csi::Complete(n + 1),
            _ => return Csi::Not,
        }
    }
    if rest.len() >= MAX_CSI {
        Csi::Not
    } else {
        Csi::Incomplete
    }
}

fn failed(url: &str, what: &str, hint: &str) -> RemoteError {
    RemoteError::Failed(safe(&format!("{url}: {what}{hint}")))
}

/// The bearer token from `RUSTYFARIAN_BENCH_TOKEN`; empty counts as unset. The error never shows
/// the value.
pub fn token() -> Result<Option<String>, String> {
    parse_token(std::env::var_os(ENV_TOKEN).as_deref())
}

fn parse_token(value: Option<&OsStr>) -> Result<Option<String>, String> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let printable = value
        .to_str()
        .filter(|t| t.bytes().all(|b| b.is_ascii_graphic() || b == b' '));
    match printable {
        Some(t) => Ok(Some(t.to_string())),
        None => Err(format!(
            "${ENV_TOKEN}: expected printable ASCII; look for a stray newline or carriage return"
        )),
    }
}

/// The TLS rules with the one certificate of `RUSTYFARIAN_BENCH_CA` (`value` is its content).
/// Unset or empty is an error: https has no other source of trust.
pub fn ca_connector(value: Option<&OsStr>) -> Result<Arc<rustls::ClientConfig>, String> {
    let hint = "point it at the PEM file with the CA that signed the bench's certificate";
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Err(format!(
            "${ENV_CA} is not set; https trusts exactly one private CA and no public one. Point it at the PEM file with the CA that signed the bench's certificate"
        ));
    };
    let path = value.to_string_lossy();
    let mut bytes = Vec::new();
    std::fs::File::open(value)
        .and_then(|f| f.take(CA_FILE_MAX + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("${ENV_CA}: cannot read {path:?} ({e}); check the path"))?;
    if bytes.len() as u64 > CA_FILE_MAX {
        return Err(format!(
            "${ENV_CA}: {path:?} is larger than {CA_FILE_MAX} bytes; {hint}"
        ));
    }
    let wrap = |what: String| format!("${ENV_CA}: {path:?} {what}; {hint}");
    let der = tls::single_certificate(&bytes, "the bench CA").map_err(wrap)?;
    let config = tls::client_config(der).map_err(wrap)?;
    Ok(Arc::new(config))
}

/// A loopback target never uses a proxy (it would see the token); any other may use the one
/// from the environment.
fn proxy_for(host: &str, from_env: Option<ureq::Proxy>) -> Option<ureq::Proxy> {
    if host_is_loopback(host) {
        None
    } else {
        from_env
    }
}

fn host_of(base: &str) -> String {
    base.parse::<ureq::http::Uri>()
        .ok()
        .and_then(|u| u.host().map(str::to_string))
        .unwrap_or_default()
}

/// One bench host: its base URL (no trailing slash), the token if any, a connection agent.
#[derive(Clone)]
pub struct BenchClient {
    agent: ureq::Agent,
    base: String,
    token: Option<String>,
    /// Set by the caller's Ctrl-C handler; the request then ends as `Interrupted`.
    interrupt: Option<Arc<AtomicBool>>,
    reply_max: u64,
    post_timeout: Duration,
    get_timeout: Duration,
}

/// The token is a secret: Debug says only whether there is one.
impl fmt::Debug for BenchClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BenchClient")
            .field("base", &self.base)
            .field("token", &self.token.as_ref().map(|_| "<set>"))
            .finish()
    }
}

impl BenchClient {
    /// `tls` is the root for an https `base`; plain http needs none.
    pub fn new(
        base: &str,
        token: Option<String>,
        tls: Option<Arc<rustls::ClientConfig>>,
    ) -> BenchClient {
        BenchClient::with_proxy(base, token, tls, ureq::Proxy::try_from_env())
    }

    fn with_proxy(
        base: &str,
        token: Option<String>,
        tls: Option<Arc<rustls::ClientConfig>>,
        env_proxy: Option<ureq::Proxy>,
    ) -> BenchClient {
        BenchClient {
            agent: build_agent(base, tls, env_proxy),
            base: base.trim_end_matches('/').to_string(),
            token,
            interrupt: None,
            reply_max: REPLY_MAX,
            post_timeout: POST_TIMEOUT,
            get_timeout: GET_TIMEOUT,
        }
    }

    /// Requests then run on a worker thread and end as `Interrupted` within 100 ms of `flag`
    /// being set; the abandoned request finishes or times out in the background.
    pub fn with_interrupt(mut self, flag: Arc<AtomicBool>) -> BenchClient {
        self.interrupt = Some(flag);
        self
    }

    /// POST `body`, JSON text the caller has encoded, to `path` (e.g. `/jobs`); the reply must be
    /// a JSON object.
    pub fn post_json(&self, path: &str, body: &str) -> Result<Map<String, Value>, RemoteError> {
        let url = format!("{}{path}", self.base);
        self.run(url, Some(body.as_bytes().to_vec()), self.post_timeout)
    }

    /// GET `path`; the reply must be a JSON object.
    pub fn get_json(&self, path: &str) -> Result<Map<String, Value>, RemoteError> {
        self.run(format!("{}{path}", self.base), None, self.get_timeout)
    }

    fn run(
        &self,
        url: String,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Map<String, Value>, RemoteError> {
        let exchange = Exchange {
            agent: self.agent.clone(),
            url,
            body,
            token: self.token.clone(),
            timeout,
            reply_max: self.reply_max,
        };
        let Some(flag) = &self.interrupt else {
            return exchange.send();
        };
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // The receiver is gone after an interrupt; nobody wants the answer then.
            let _ = tx.send(exchange.send());
        });
        loop {
            if flag.load(Ordering::SeqCst) {
                return Err(RemoteError::Interrupted);
            }
            match rx.recv_timeout(INTERRUPT_POLL) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(RemoteError::Failed("the request ended unexpectedly".into()));
                }
            }
        }
    }
}

fn build_agent(
    base: &str,
    tls: Option<Arc<rustls::ClientConfig>>,
    env_proxy: Option<ureq::Proxy>,
) -> ureq::Agent {
    use ureq::unversioned::resolver::DefaultResolver;
    use ureq::unversioned::transport::{ConnectProxyConnector, Connector as _, TcpConnector};
    let proxy = proxy_for(&host_of(base), env_proxy);
    let proxy_hop = proxy.as_ref().map(|p| (p.host().to_string(), p.port()));
    let config = ureq::Agent::config_builder()
        .timeout_resolve(Some(CONNECT_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        // No overall limit: a request lives as long as bytes keep moving (per read and write).
        .timeout_global(None)
        .proxy(proxy)
        // Statuses are classified here, with the server's `detail`.
        .http_status_as_error(false)
        // Never follow a redirect: it could carry the token to another host.
        .max_redirects(0)
        .max_redirects_will_error(false)
        .user_agent(concat!("rustyfarian-cli/", env!("CARGO_PKG_VERSION")))
        .build();
    let policy = Policy {
        allow_plain: true,
        root_var: ENV_CA,
    };
    let connector =
        ().chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(FleetTlsConnector::new(tls, proxy_hop, policy));
    ureq::Agent::with_parts(config, connector, DefaultResolver::default())
}

/// One request with everything it needs owned, so it can run on a worker thread.
struct Exchange {
    agent: ureq::Agent,
    url: String,
    body: Option<Vec<u8>>,
    token: Option<String>,
    timeout: Duration,
    reply_max: u64,
}

impl Exchange {
    fn send(self) -> Result<Map<String, Value>, RemoteError> {
        let url = self.url.as_str();
        let t = Some(self.timeout);
        let auth = self.token.as_ref().map(|t| format!("Bearer {t}"));
        // The header goes onto this one request only; there are no redirects to carry it on.
        let result = match &self.body {
            Some(bytes) => {
                let mut req = self
                    .agent
                    .post(url)
                    .config()
                    .timeout_per_read(t)
                    .timeout_per_write(t)
                    .build()
                    .header("Accept", "application/json")
                    .header("Content-Type", "application/json");
                if let Some(a) = &auth {
                    req = req.header("Authorization", a.as_str());
                }
                req.send(bytes.as_slice())
            }
            None => {
                let mut req = self
                    .agent
                    .get(url)
                    .config()
                    .timeout_per_read(t)
                    .timeout_per_write(t)
                    .build()
                    .header("Accept", "application/json");
                if let Some(a) = &auth {
                    req = req.header("Authorization", a.as_str());
                }
                req.call()
            }
        };
        let mut resp = result.map_err(|e| transport_error(url, &e))?;
        let status = resp.status();
        if !status.is_success() {
            let detail = if status.as_u16() >= 400 {
                resp.body_mut()
                    .with_config()
                    .limit(ERROR_BODY_MAX)
                    .read_to_string()
                    .ok()
                    .and_then(|text| detail_of(&text))
            } else {
                None
            };
            let detail = detail.unwrap_or_else(|| status.canonical_reason().unwrap_or("").into());
            let hint = if status.as_u16() == 401 {
                format!("; set ${ENV_TOKEN} to a token the bench knows")
            } else {
                String::new()
            };
            return Err(failed(url, &format!("{} {detail}", status.as_u16()), &hint));
        }
        let text = resp
            .body_mut()
            .with_config()
            .limit(self.reply_max)
            .read_to_string()
            .map_err(|e| match e {
                ureq::Error::BodyExceedsLimit(_) => failed(url, "reply too large", ""),
                other => transport_error(url, &other),
            })?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| failed(url, &format!("invalid JSON reply ({e})"), ""))?;
        match value {
            Value::Object(map) => Ok(map),
            _ => Err(failed(url, "unexpected reply", "")),
        }
    }
}

/// The server's `detail` of an error body: a string as it is, anything else as JSON. `None`
/// (use the status phrase) when the body is not a JSON object.
fn detail_of(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let object = value.as_object()?;
    Some(match object.get("detail") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    })
}

/// A failure before an answer: unreachable, timed out, a certificate that did not verify, a
/// reply cut short.
fn transport_error(url: &str, e: &ureq::Error) -> RemoteError {
    if let Some(reason) = tls::handshake_failure(e) {
        // The certificate problems all start this way; a protocol mismatch has no CA fix.
        let hint = if reason.starts_with("the server certificate") {
            format!("; point ${ENV_CA} at the CA that signed the bench's certificate")
        } else {
            String::new()
        };
        return failed(url, reason, &hint);
    }
    failed(url, &e.to_string(), "")
}

#[cfg(test)]
mod tests {
    fn run_chunks(chunks: &[&str]) -> String {
        let mut f = LogFilter::default();
        let mut out: String = chunks.iter().map(|c| f.push(c)).collect();
        out.push_str(&f.finish());
        out
    }

    #[test]
    fn colour_and_other_csi_sequences_are_removed() {
        assert_eq!(safe_log("\x1b[0;32mI (1) x\x1b[0m"), "I (1) x");
        assert_eq!(safe_log("a\x1b[2Kb\x1b[?25lc"), "abc");
    }

    #[test]
    fn a_lone_esc_or_esc_without_bracket_is_a_question_mark() {
        assert_eq!(safe_log("a\x1bb"), "a?b");
        assert_eq!(safe_log("a\x1b"), "a?");
        assert_eq!(safe_log("\x1b]0;t"), "?]0;t");
    }

    #[test]
    fn an_overlong_csi_is_not_a_sequence() {
        let long = format!("\x1b[{}m", "1;".repeat(20));
        assert_eq!(safe_log(&long), format!("?[{}m", "1;".repeat(20)));
        let max = format!("\x1b[{}m", "1".repeat(MAX_CSI - 3));
        assert_eq!(safe_log(&max), "");
        let over = format!("\x1b[{}m", "1".repeat(MAX_CSI - 2));
        assert!(safe_log(&over).starts_with('?'));
    }

    #[test]
    fn c1_csi_and_a_lone_cr_are_question_marks() {
        assert_eq!(safe_log("a\u{9b}31mb"), "a?31mb");
        assert_eq!(safe_log("a\rb\r"), "a?b?");
    }

    #[test]
    fn a_csi_split_at_every_point_reads_as_unsplit() {
        let text = "x\x1b[0;32mI (1) y\x1b[2K\x1b[0m\r\nz";
        let whole = safe_log(text);
        assert_eq!(whole, "xI (1) y\nz");
        for at in 0..=text.len() {
            let (a, b) = text.split_at(at);
            assert_eq!(run_chunks(&[a, b]), whole, "split at {at}");
        }
    }

    #[test]
    fn a_cr_and_its_lf_in_two_chunks_make_one_newline() {
        assert_eq!(run_chunks(&["a\r", "\nb"]), "a\nb");
    }

    #[test]
    fn a_trailing_incomplete_csi_is_flushed_as_a_question_mark() {
        let mut f = LogFilter::default();
        assert_eq!(f.push("ok\x1b[0;3"), "ok");
        assert_eq!(f.finish(), "?[0;3");
        assert_eq!(f.finish(), "");
        assert_eq!(run_chunks(&["a\r"]), "a?");
    }

    #[test]
    fn a_log_keeps_its_lines_but_loses_escape_sequences() {
        assert_eq!(
            super::safe_log("a\tb\r\nc\x1b]0;x\x07\u{202e}d\n"),
            "a\tb\nc?]0;x??d\n"
        );
    }

    use std::time::Instant;

    use super::*;
    use crate::fleet::tls_fake::{Options, Reply, TlsFake};

    const TOKEN: &str = "tok-0123456789-abcdefghijklmnopqrstuvwxyz";

    fn plain() -> Options {
        Options {
            plain_http: true,
            ..Options::default()
        }
    }

    fn client(fake: &TlsFake, token: Option<&str>) -> BenchClient {
        let tls = fake
            .url()
            .starts_with("https")
            .then(|| ca_connector(Some(fake.root_cert_path().as_os_str())).expect("ca"));
        BenchClient::new(&fake.url(), token.map(str::to_string), tls)
    }

    fn json_ok(body: &str) -> impl Fn(&crate::fleet::tls_fake::Recorded) -> Reply + use<'_> {
        move |_| Reply::ok(body)
    }

    fn msg(e: RemoteError) -> String {
        match e {
            RemoteError::Failed(m) => m,
            RemoteError::Interrupted => panic!("interrupted"),
        }
    }

    #[test]
    fn https_with_the_right_root_carries_the_token_and_the_body() {
        let fake = TlsFake::with(Options::default(), json_ok(r#"{"id": 7}"#));
        let c = client(&fake, Some(TOKEN));
        let reply = c.post_json("/jobs", r#"{"check":"smoke"}"#).expect("posts");
        assert_eq!(reply["id"], 7);
        let got = &fake.requests()[0];
        assert_eq!(got.method, "POST");
        assert_eq!(got.target, "/jobs");
        assert_eq!(
            got.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        assert_eq!(got.header("content-type"), Some("application/json"));
        assert_eq!(got.body, br#"{"check":"smoke"}"#);
        let h = &fake.handshakes()[0];
        assert_eq!(h.version, Some(rustls::ProtocolVersion::TLSv1_3));
    }

    #[test]
    fn a_get_without_a_token_sends_no_authorization() {
        let fake = TlsFake::with(Options::default(), json_ok("{}"));
        client(&fake, None).get_json("/boards").expect("gets");
        let got = &fake.requests()[0];
        assert_eq!(got.method, "GET");
        assert!(got.header("authorization").is_none());
    }

    #[test]
    fn the_wrong_ca_names_the_variable() {
        let served = TlsFake::start();
        let other = TlsFake::start();
        let tls = ca_connector(Some(other.root_cert_path().as_os_str())).expect("ca");
        let c = BenchClient::new(&served.url(), None, Some(tls));
        let m = msg(c.get_json("/x").expect_err("untrusted"));
        assert!(m.starts_with(&format!("{}/x: ", served.url())), "{m}");
        assert!(
            m.contains("not signed by the root in RUSTYFARIAN_BENCH_CA"),
            "{m}"
        );
        assert!(m.contains("; point $RUSTYFARIAN_BENCH_CA at the CA"), "{m}");
    }

    #[test]
    fn a_certificate_for_another_address_is_refused_with_the_ca_hint() {
        let fake = TlsFake::with(
            Options {
                wrong_name: true,
                ..Options::default()
            },
            json_ok("{}"),
        );
        let m = msg(client(&fake, None).get_json("/x").expect_err("wrong name"));
        assert!(m.contains("not valid for 127.0.0.1"), "{m}");
        assert!(m.contains("point $RUSTYFARIAN_BENCH_CA"), "{m}");
    }

    #[test]
    fn an_expired_certificate_is_refused() {
        let fake = TlsFake::with(
            Options {
                expired_leaf: true,
                ..Options::default()
            },
            json_ok("{}"),
        );
        let m = msg(client(&fake, None).get_json("/x").expect_err("expired"));
        assert!(m.contains("has expired"), "{m}");
    }

    #[test]
    fn a_tls12_only_server_is_refused_without_a_ca_hint() {
        let fake = TlsFake::with(
            Options {
                tls12_only: true,
                ..Options::default()
            },
            json_ok("{}"),
        );
        let m = msg(client(&fake, None).get_json("/x").expect_err("tls 1.2"));
        assert!(m.contains("TLS 1.3"), "{m}");
        assert!(!m.contains("point $RUSTYFARIAN_BENCH_CA"), "{m}");
    }

    #[test]
    fn https_without_a_root_is_refused_by_the_connector() {
        let fake = TlsFake::start();
        let c = BenchClient::new(&fake.url(), None, None);
        let m = msg(c.get_json("/x").expect_err("no root"));
        assert!(m.contains("set RUSTYFARIAN_BENCH_CA"), "{m}");
        assert!(fake.requests().is_empty());
    }

    #[test]
    fn plain_http_works_on_loopback_with_a_token() {
        let fake = TlsFake::with(plain(), json_ok(r#"{"ok": true}"#));
        let c = client(&fake, Some(TOKEN));
        assert_eq!(c.get_json("/jobs/1").expect("gets")["ok"], true);
        assert!(fake.requests()[0].header("authorization").is_some());
        assert!(fake.handshakes().is_empty());
    }

    #[test]
    fn a_loopback_target_skips_a_proxy_that_is_configured() {
        let fake = TlsFake::with(plain(), json_ok("{}"));
        // Nothing listens on the proxy port: a request that tried it would fail.
        let dead = ureq::Proxy::new("http://127.0.0.1:9").expect("proxy");
        let c = BenchClient::with_proxy(&fake.url(), None, None, Some(dead));
        c.get_json("/x").expect("went direct");
        assert_eq!(fake.requests().len(), 1);
    }

    #[test]
    fn only_loopback_drops_the_proxy() {
        let p = || ureq::Proxy::new("http://10.0.0.1:3128").ok();
        assert!(proxy_for("127.0.0.1", p()).is_none());
        assert!(proxy_for("localhost", p()).is_none());
        assert!(proxy_for("[::1]", p()).is_none());
        assert!(proxy_for("bench.example", p()).is_some());
    }

    #[test]
    fn a_redirect_is_reported_and_the_token_goes_nowhere_else() {
        let elsewhere = TlsFake::with(plain(), json_ok("{}"));
        let target = format!("{}/stolen", elsewhere.url());
        let fake = TlsFake::with(plain(), move |_| Reply::Answer {
            status: 302,
            headers: vec![("Location".into(), target.clone())],
            body: String::new(),
        });
        let m = msg(client(&fake, Some(TOKEN))
            .get_json("/jobs")
            .expect_err("302"));
        assert_eq!(m, format!("{}/jobs: 302 Found", fake.url()));
        assert!(elsewhere.requests().is_empty());
        assert!(!m.contains(TOKEN));
    }

    #[test]
    fn a_401_takes_the_detail_and_the_token_hint() {
        let fake = TlsFake::with(plain(), |_| {
            Reply::status(401, r#"{"detail": "bad token"}"#)
        });
        let m = msg(client(&fake, Some(TOKEN))
            .get_json("/jobs")
            .expect_err("401"));
        assert_eq!(
            m,
            format!(
                "{}/jobs: 401 bad token; set $RUSTYFARIAN_BENCH_TOKEN to a token the bench knows",
                fake.url()
            )
        );
        assert!(!m.contains(TOKEN));
    }

    #[test]
    fn a_non_string_detail_is_shown_as_json_and_a_plain_body_falls_back_to_the_phrase() {
        let fake = TlsFake::with(plain(), |r| match r.target.as_str() {
            "/a" => Reply::status(422, r#"{"detail": [{"loc": ["body"]}]}"#),
            "/b" => Reply::status(502, "<html>gateway</html>"),
            _ => Reply::status(400, r#"{"other": 1}"#),
        });
        let c = client(&fake, None);
        let a = msg(c.get_json("/a").expect_err("422"));
        assert!(a.ends_with(r#": 422 [{"loc":["body"]}]"#), "{a}");
        let b = msg(c.get_json("/b").expect_err("502"));
        assert!(b.ends_with(": 502 Bad Gateway"), "{b}");
        let o = msg(c.get_json("/c").expect_err("400"));
        assert!(o.ends_with(": 400 "), "{o}");
    }

    #[test]
    fn hostile_characters_from_the_server_become_question_marks() {
        let fake = TlsFake::with(plain(), |_| {
            Reply::status(400, "{\"detail\": \"a\\u001b[31mred\\u202eb\"}")
        });
        let m = msg(client(&fake, None).get_json("/x").expect_err("400"));
        assert!(m.ends_with(": 400 a?[31mred?b"), "{m}");
        assert!(!m.contains('\u{1b}'));
    }

    #[test]
    fn bad_json_and_non_objects_are_unexpected_replies() {
        let fake = TlsFake::with(plain(), |r| match r.target.as_str() {
            "/list" => Reply::ok("[1, 2]"),
            _ => Reply::ok("not json"),
        });
        let c = client(&fake, None);
        let m = msg(c.get_json("/list").expect_err("array"));
        assert_eq!(m, format!("{}/list: unexpected reply", fake.url()));
        let m = msg(c.get_json("/junk").expect_err("junk"));
        assert!(m.contains("invalid JSON reply"), "{m}");
    }

    #[test]
    fn a_truncated_reply_is_an_error() {
        let fake = TlsFake::with(plain(), |_| {
            Reply::Raw(b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n{\"a\":".to_vec())
        });
        let m = msg(client(&fake, None).get_json("/x").expect_err("cut"));
        assert!(m.starts_with(&format!("{}/x: ", fake.url())), "{m}");
    }

    #[test]
    fn a_dropped_connection_is_an_error() {
        let fake = TlsFake::with(plain(), |_| Reply::Drop);
        let m = msg(client(&fake, None).get_json("/x").expect_err("dropped"));
        assert!(m.starts_with(&format!("{}/x: ", fake.url())), "{m}");
    }

    #[test]
    fn a_silent_server_times_out_per_read() {
        let fake = TlsFake::with(plain(), |_| {
            std::thread::sleep(Duration::from_millis(1500));
            Reply::ok("{}")
        });
        let mut c = client(&fake, None);
        c.get_timeout = Duration::from_millis(300);
        let started = Instant::now();
        let m = msg(c.get_json("/x").expect_err("timeout"));
        assert!(started.elapsed() < Duration::from_millis(1400), "{m}");
        assert!(m.to_lowercase().contains("time"), "{m}");
    }

    #[test]
    fn an_oversized_reply_is_refused() {
        let fake = TlsFake::with(plain(), |_| {
            Reply::ok(&format!(r#"{{"log": "{}"}}"#, "x".repeat(4096)))
        });
        let mut c = client(&fake, None);
        c.reply_max = 1024;
        let m = msg(c.get_json("/x").expect_err("too large"));
        assert_eq!(m, format!("{}/x: reply too large", fake.url()));
    }

    #[test]
    fn the_token_is_in_no_debug_output() {
        let fake = TlsFake::with(plain(), json_ok("{}"));
        let c = client(&fake, Some(TOKEN));
        let shown = format!("{c:?}");
        assert!(!shown.contains(TOKEN), "{shown}");
        assert!(shown.contains("<set>"), "{shown}");
        let none = format!("{:?}", client(&fake, None));
        assert!(none.contains("None"), "{none}");
    }

    #[test]
    fn an_interrupt_ends_a_request_in_flight() {
        let fake = TlsFake::with(plain(), |_| {
            std::thread::sleep(Duration::from_millis(1500));
            Reply::ok("{}")
        });
        let flag = Arc::new(AtomicBool::new(false));
        let c = client(&fake, None).with_interrupt(flag.clone());
        let setter = {
            let flag = flag.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                flag.store(true, Ordering::SeqCst);
            })
        };
        let started = Instant::now();
        assert_eq!(
            c.get_json("/x").expect_err("interrupted"),
            RemoteError::Interrupted
        );
        assert!(started.elapsed() < Duration::from_millis(1200));
        setter.join().expect("setter");
    }

    #[test]
    fn an_interruptible_request_still_returns_its_answer() {
        let fake = TlsFake::with(plain(), json_ok(r#"{"n": 1}"#));
        let c = client(&fake, None).with_interrupt(Arc::new(AtomicBool::new(false)));
        assert_eq!(c.get_json("/x").expect("gets")["n"], 1);
    }

    #[test]
    fn the_token_rules_never_quote_the_value() {
        assert_eq!(parse_token(None), Ok(None));
        assert_eq!(parse_token(Some(OsStr::new(""))), Ok(None));
        assert_eq!(
            parse_token(Some(OsStr::new("abc def"))),
            Ok(Some("abc def".to_string()))
        );
        for bad in ["abc\ndef", "abc\r", "tök"] {
            let e = parse_token(Some(OsStr::new(bad))).expect_err(bad);
            assert!(e.contains("RUSTYFARIAN_BENCH_TOKEN") && e.contains("printable ASCII"));
            assert!(!e.contains("abc") && !e.contains("tök"), "{e}");
        }
    }

    #[test]
    fn the_ca_file_is_checked_before_any_request() {
        let e = ca_connector(None).expect_err("unset");
        assert!(e.contains("RUSTYFARIAN_BENCH_CA is not set"), "{e}");
        let e = ca_connector(Some(OsStr::new(""))).expect_err("empty");
        assert!(e.contains("is not set"), "{e}");
        let e = ca_connector(Some(OsStr::new("/no/such/ca.crt"))).expect_err("missing");
        assert!(
            e.contains("cannot read") && e.contains("/no/such/ca.crt"),
            "{e}"
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("two.crt");
        let one = TlsFake::start();
        let pem = std::fs::read_to_string(one.root_cert_path()).expect("pem");
        std::fs::write(&path, format!("{pem}{pem}")).expect("write");
        let e = ca_connector(Some(path.as_os_str())).expect_err("two");
        assert!(
            e.contains("2 certificates") && e.contains("the bench CA"),
            "{e}"
        );
        let junk = dir.path().join("junk.crt");
        std::fs::write(&junk, "hello").expect("write");
        let e = ca_connector(Some(junk.as_os_str())).expect_err("junk");
        assert!(e.contains("no PEM certificate"), "{e}");
    }

    /// The fleet client keeps its rules: plain http is refused on the wire, its texts unchanged.
    #[test]
    fn the_fleet_policy_still_refuses_plain_http() {
        use ureq::unversioned::resolver::DefaultResolver;
        use ureq::unversioned::transport::{Connector as _, TcpConnector};
        let fake = TlsFake::with(plain(), json_ok("{}"));
        let policy = Policy {
            allow_plain: false,
            root_var: "FLEET_ROOT_CERT",
        };
        let connector =
            ().chain(TcpConnector::default())
                .chain(FleetTlsConnector::new(None, None, policy));
        let agent = ureq::Agent::with_parts(
            ureq::Agent::config_builder().build(),
            connector,
            DefaultResolver::default(),
        );
        let e = agent
            .get(&format!("{}/x", fake.url()))
            .call()
            .expect_err("refused");
        assert_eq!(
            tls::handshake_failure(&e),
            Some("refusing plain http: the fleet client speaks https only")
        );
        assert!(fake.requests().is_empty());
    }
}

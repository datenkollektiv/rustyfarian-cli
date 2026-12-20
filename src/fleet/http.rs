//! `Client::send`: one request, one answer, one status classifier.
//!
//! Reads and writes share the path. A write is never retried (a second POST could create a
//! second thing), so a failure after the request was sent is a `FleetError::Lost` with a hint
//! that says how to find out what happened. A failure to connect or to complete the TLS
//! handshake is never a lost answer: nothing was sent, so it stays `Unreachable` or `Tls`.

use std::time::Duration;

use ureq::http;

use super::text::cell;
use super::{
    Client, FleetError, MAX_BODY, MgmtUrl, TOTAL_TIMEOUT, is_connect_failure, request_error,
    stage_timeout, tls,
};

/// A refusal text from the server is escaped and cut to this many characters.
const MESSAGE_CAP: usize = 200;
/// How much of a refusal body is read to find its `message`.
const REFUSAL_BODY_MAX: u64 = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    Get,
    Post,
    Put,
    Delete,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
        }
    }
}

/// A request body with its media type.
#[derive(Clone, Copy)]
pub(crate) struct Body<'a> {
    pub content_type: &'a str,
    pub bytes: &'a [u8],
}

/// The bytes may hold a token, so Debug shows the media type and the length only.
impl std::fmt::Debug for Body<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Body")
            .field("content_type", &self.content_type)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// What to send and what counts as success.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Request<'a> {
    method: Method,
    /// Path with its query, e.g. `/rest/v1/fleet/bundles?deleted=true`.
    path: &'a str,
    body: Option<Body<'a>>,
    /// The primary accepted status, the one an error quotes as "expected N".
    success: u16,
    /// Further statuses that count as success; see `success_any`.
    also_success: &'static [u16],
    /// Connect, request and answer together.
    timeout: Duration,
    max_body: u64,
    /// Only a write has one: what to do when its answer is lost.
    lost_hint: Option<&'a str>,
    /// Show the server's refusal `message`; off where it could echo a secret.
    quote_refusal: bool,
    /// One status with a fixed text of its own, e.g. a 409 that means "already exists".
    status_text: Option<(u16, &'a str)>,
}

impl<'a> Request<'a> {
    /// A read: 200 expected, the server's refusal text quoted.
    pub(crate) fn get(path: &'a str) -> Request<'a> {
        Request {
            method: Method::Get,
            path,
            body: None,
            success: 200,
            also_success: &[],
            timeout: TOTAL_TIMEOUT,
            max_body: MAX_BODY,
            lost_hint: None,
            quote_refusal: true,
            status_text: None,
        }
    }

    /// A write. `lost_hint` is mandatory: a write that may have happened must say what next.
    pub(crate) fn write(method: Method, path: &'a str, lost_hint: &'a str) -> Request<'a> {
        Request {
            method,
            lost_hint: Some(lost_hint),
            ..Request::get(path)
        }
    }

    pub(crate) fn with_body(self, content_type: &'a str, bytes: &'a [u8]) -> Request<'a> {
        Request {
            body: Some(Body {
                content_type,
                bytes,
            }),
            ..self
        }
    }

    /// The one status that counts as success (default 200).
    pub(crate) fn success(self, status: u16) -> Request<'a> {
        Request {
            success: status,
            also_success: &[],
            ..self
        }
    }

    /// Several statuses count as success: the first is the primary one (quoted in errors), the
    /// rest are accepted too. An empty set leaves the request as it was. A body is read only for
    /// the primary status; any other accepted status answers with an empty body.
    pub(crate) fn success_any(self, statuses: &'static [u16]) -> Request<'a> {
        match statuses.split_first() {
            Some((first, rest)) => Request {
                success: *first,
                also_success: rest,
                ..self
            },
            None => self,
        }
    }

    pub(crate) fn timeout(self, timeout: Duration) -> Request<'a> {
        Request { timeout, ..self }
    }

    /// The largest answer body read, in bytes.
    pub(crate) fn max_body(self, max_body: u64) -> Request<'a> {
        Request { max_body, ..self }
    }

    /// Never quote the server's refusal text: the status stands alone.
    pub(crate) fn without_refusal_text(self) -> Request<'a> {
        Request {
            quote_refusal: false,
            ..self
        }
    }

    /// Answer `status` with this fixed text as a refusal (exit 1), whatever the server said.
    pub(crate) fn refusal_for(self, status: u16, text: &'a str) -> Request<'a> {
        Request {
            status_text: Some((status, text)),
            ..self
        }
    }

    fn what(&self) -> String {
        format!("{} {}", self.method.as_str(), self.path)
    }
}

/// The one place a status that is not the expected one becomes an error. 401 and 403 are
/// "credentials rejected" (exit 4); everything else is a refusal (exit 1): with the server's
/// `message` when one is given, else with the status alone.
pub(crate) fn classify_status(
    base: &MgmtUrl,
    method: Method,
    path: &str,
    status: u16,
    expected: u16,
    message: Option<&str>,
) -> FleetError {
    match status {
        401 | 403 => FleetError::Rejected {
            url: base.as_str().to_string(),
            status,
        },
        _ => {
            let plain = || {
                format!(
                    "{} {path} answered HTTP {status}, expected {expected}",
                    method.as_str()
                )
            };
            FleetError::Request(match status {
                429 => format!(
                    "{}; the server asked to slow down, try again later",
                    plain()
                ),
                300..=399 => format!("{}; redirects are not followed", plain()),
                _ => match message {
                    Some(m) => format!("HTTP {status}: {m}"),
                    None => plain(),
                },
            })
        }
    }
}

/// The server's `message` of a refusal body: escaped and capped. Anything else is `None`.
fn refusal_message(body: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let message = value.get("message")?.as_str()?;
    (!message.is_empty()).then(|| cell(message, MESSAGE_CAP))
}

/// Nothing was sent: the connection could not be made, or the handshake failed. A timeout while
/// reading is not here; the request had gone out by then.
fn before_the_request(e: &ureq::Error) -> bool {
    let timed_out_io =
        matches!(e, ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut);
    tls::handshake_failure(e).is_some() || (is_connect_failure(e) && !timed_out_io)
}

impl Client {
    /// Sends `req` and returns the body of the answer of its expected status (empty for a 204 or
    /// a secondary success status).
    /// Never retries.
    ///
    /// Errors: `Tls` and `Unreachable` (exit 3) when nothing was sent, `Rejected` for 401 and
    /// 403, `Lost` for a write whose answer did not come, `Request` for every other status.
    pub(crate) fn send(&self, req: &Request<'_>) -> Result<String, FleetError> {
        self.send_status(req).map(|(_, body)| body)
    }

    /// As `send`, plus the status that was accepted, for a caller that accepts several and must
    /// tell them apart.
    pub(crate) fn send_status(&self, req: &Request<'_>) -> Result<(u16, String), FleetError> {
        let what = req.what();
        let url = format!("{}{}", self.base.as_str(), req.path);
        let mut builder = http::Request::builder()
            .method(req.method.as_str())
            .uri(url.as_str())
            .header("Authorization", self.auth.as_str())
            .header("Accept", "application/json");
        if let Some(body) = &req.body {
            builder = builder.header("Content-Type", body.content_type);
        }
        let malformed = |e: http::Error| FleetError::Request(format!("{what}: bad request ({e})"));
        let mut resp = match &req.body {
            Some(body) => self.run(builder.body(body.bytes).map_err(malformed)?, req),
            None => self.run(builder.body(()).map_err(malformed)?, req),
        }?;

        let status = resp.status().as_u16();
        if status != req.success && !req.also_success.contains(&status) {
            if let Some((_, text)) = req.status_text.filter(|(s, _)| *s == status) {
                return Err(FleetError::Request(text.to_string()));
            }
            let quotable = req.quote_refusal && !matches!(status, 300..=399 | 401 | 403 | 429);
            let message = quotable
                .then(|| {
                    resp.body_mut()
                        .with_config()
                        .limit(REFUSAL_BODY_MAX)
                        .read_to_string()
                        .ok()
                })
                .flatten()
                .and_then(|text| refusal_message(&text));
            return Err(classify_status(
                &self.base,
                req.method,
                req.path,
                status,
                req.success,
                message.as_deref(),
            ));
        }
        // A 204 has no body; a secondary success status is never read (its body may be large
        // and nothing here wants it).
        if status == 204 || status != req.success {
            return Ok((status, String::new()));
        }
        resp.body_mut()
            .with_config()
            .limit(req.max_body)
            .read_to_string()
            .map(|body| (status, body))
            .map_err(|e| self.after_the_request(req, &e))
    }

    fn run<S: ureq::AsSendBody>(
        &self,
        request: http::Request<S>,
        req: &Request<'_>,
    ) -> Result<http::Response<ureq::Body>, FleetError> {
        let request = self
            .agent
            .configure_request(request)
            .timeout_global(Some(req.timeout))
            // Per call, so a short timeout still leaves the connect stage a smaller one:
            // see `stage_timeout`.
            .timeout_resolve(Some(stage_timeout(req.timeout)))
            .timeout_connect(Some(stage_timeout(req.timeout)))
            .build();
        self.agent
            .run(request)
            .map_err(|e| self.after_the_request(req, &e))
    }

    /// A transport error in the client's terms. For a write, anything after the connection and
    /// the handshake is a lost answer.
    fn after_the_request(&self, req: &Request<'_>, e: &ureq::Error) -> FleetError {
        match req.lost_hint {
            Some(hint) if !before_the_request(e) => FleetError::Lost {
                what: req.what(),
                reason: e.to_string(),
                hint: hint.to_string(),
                answered: false,
            },
            _ => request_error(&self.base, &req.what(), e),
        }
    }
}

/// The in-process TLS fake the integration tests use, shared by path so the unit tests below
/// can prove the write rules on a real handshake.
#[cfg(test)]
#[path = "../../tests/support/tls_fake.rs"]
pub(crate) mod tls_fake;

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::fleet::{Credentials, PrivateRoot, load_root_cert};

    use super::tls_fake::{Options, Reply, TlsFake};

    const PW: &str = "pw-secret-0123456789";

    fn client_for(fake: &TlsFake) -> Client {
        let root: PrivateRoot =
            load_root_cert(Some(fake.root_cert_path().as_os_str())).expect("root loads");
        let base = crate::fleet::parse_mgmt_url(&fake.url()).expect("url");
        let creds = Credentials::new("tester".into(), PW.into()).expect("credentials");
        Client::new(base, &creds, root)
    }

    fn base() -> MgmtUrl {
        crate::fleet::parse_mgmt_url("https://127.0.0.1:8081").expect("url")
    }

    #[test]
    fn the_classifier_has_one_class_per_status() {
        let b = base();
        let c = |status, message| classify_status(&b, Method::Post, "/x", status, 201, message);
        assert!(matches!(
            c(401, None),
            FleetError::Rejected { status: 401, .. }
        ));
        assert!(matches!(
            c(403, Some("no")),
            FleetError::Rejected { status: 403, .. }
        ));
        for (status, needle) in [
            (429, "slow down"),
            (302, "redirects are not followed"),
            (409, "POST /x answered HTTP 409, expected 201"),
            (500, "POST /x answered HTTP 500, expected 201"),
        ] {
            let e = c(status, None);
            assert_eq!(e.exit_code(), 1, "{status}");
            assert!(e.to_string().contains(needle), "{status}: {e}");
        }
        assert_eq!(
            c(400, Some("bad sidecar")).to_string(),
            "HTTP 400: bad sidecar"
        );
    }

    #[test]
    fn a_refusal_message_is_escaped_and_capped() {
        let msg = refusal_message(&format!(r#"{{"message":"a\u001b[2J{}"}}"#, "x".repeat(500)))
            .expect("message");
        assert!(msg.starts_with("a\\u{1b}[2J"));
        assert_eq!(msg.chars().count(), MESSAGE_CAP);
        assert_eq!(refusal_message("not json"), None);
        assert_eq!(refusal_message(r#"{"message":""}"#), None);
        assert_eq!(refusal_message(r#"{"message":7}"#), None);
    }

    #[test]
    fn a_write_sends_its_method_body_and_content_type_once() {
        let fake = TlsFake::with(Options::default(), |_| Reply::status(201, r#"{"id":1}"#));
        let client = client_for(&fake);
        let req = Request::write(Method::Post, "/rest/v1/things?x=1", "recover")
            .with_body("application/json", br#"{"a":1}"#)
            .success(201);
        assert_eq!(client.send(&req).expect("201"), r#"{"id":1}"#);
        let seen = fake.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].target, "/rest/v1/things?x=1");
        assert_eq!(seen[0].header("content-type"), Some("application/json"));
        assert_eq!(seen[0].body, br#"{"a":1}"#);
        assert!(seen[0].header("authorization").is_some());
    }

    #[test]
    fn a_lost_answer_is_reported_with_its_hint_and_never_retried() {
        let fake = TlsFake::with(Options::default(), |_| Reply::Drop);
        let client = client_for(&fake);
        let req = Request::write(Method::Post, "/rest/v1/targets", "the target may exist")
            .with_body("application/json", b"{}")
            .success(201);
        let e = client.send(&req).expect_err("no answer");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert_eq!(e.exit_code(), 1);
        assert!(e.to_string().contains("the target may exist"), "{e}");
        assert_eq!(fake.requests().len(), 1, "a write must not be retried");
    }

    #[test]
    fn a_write_that_times_out_is_a_lost_answer_too() {
        let fake = TlsFake::with(Options::default(), |_| {
            std::thread::sleep(Duration::from_millis(1500));
            Reply::status(201, "{}")
        });
        let client = client_for(&fake);
        let req = Request::write(Method::Put, "/rest/v1/targets/a", "check it")
            .timeout(Duration::from_millis(400))
            .success(200);
        let e = client.send(&req).expect_err("timeout");
        assert!(matches!(e, FleetError::Lost { .. }), "{e:?}");
        assert_eq!(fake.requests().len(), 1);
    }

    #[test]
    fn a_failed_handshake_is_never_a_lost_answer() {
        for options in [
            Options {
                wrong_name: true,
                ..Options::default()
            },
            Options {
                expired_leaf: true,
                ..Options::default()
            },
            Options {
                tls12_only: true,
                ..Options::default()
            },
        ] {
            let fake = TlsFake::with(options, |_| Reply::ok("{}"));
            let client = client_for(&fake);
            let req = Request::write(Method::Post, "/x", "hint").with_body("a/b", b"1");
            let e = client.send(&req).expect_err("handshake");
            assert!(matches!(e, FleetError::Tls { .. }), "{options:?}: {e:?}");
            assert_eq!(e.exit_code(), 3);
            assert!(fake.requests().is_empty(), "nothing may be sent");
        }
    }

    #[test]
    fn a_refused_connection_is_unreachable_not_a_lost_answer() {
        let fake = TlsFake::start();
        let client = client_for(&fake);
        drop(fake);
        let req = Request::write(Method::Delete, "/x", "hint").success(204);
        let e = client.send(&req).expect_err("nothing listens");
        assert!(matches!(e, FleetError::Unreachable { .. }), "{e:?}");
        assert_eq!(e.exit_code(), 3);
    }

    #[test]
    fn an_unusable_answer_is_not_called_a_missing_one() {
        let e = FleetError::Lost {
            what: "POST /x".into(),
            reason: "the 201 answer is not a usable target: no id".into(),
            hint: "check with `fleet devices`".into(),
            answered: true,
        };
        let text = e.to_string();
        assert!(
            text.contains("the server answered, but the answer is not usable"),
            "{text}"
        );
        assert!(text.contains("the write may have happened"), "{text}");
        assert!(!text.contains("no answer came"), "{text}");
        assert_eq!(e.exit_code(), 1);
    }

    #[test]
    fn a_connect_stage_always_times_out_before_the_whole_request() {
        for total in [Duration::from_millis(400), Duration::from_secs(30)] {
            assert!(stage_timeout(total) * 2 < total, "{total:?}");
        }
    }

    #[test]
    fn a_lost_read_is_a_plain_request_failure() {
        let fake = TlsFake::with(Options::default(), |_| Reply::Drop);
        let client = client_for(&fake);
        let e = client.send(&Request::get("/x")).expect_err("no answer");
        assert!(matches!(e, FleetError::Request(_)), "{e:?}");
    }

    #[test]
    fn statuses_become_errors_and_204_has_no_body() {
        let fake = TlsFake::with(Options::default(), |rec| match rec.target.as_str() {
            "/gone" => Reply::status(204, ""),
            "/bad" => Reply::status(400, r#"{"message":".sha256 does not match"}"#),
            "/echo" => Reply::status(400, r#"{"message":"token deadbeef"}"#),
            "/denied" => Reply::status(403, r#"{"message":"no"}"#),
            _ => Reply::ok("{}"),
        });
        let client = client_for(&fake);
        let body = client
            .send(&Request::write(Method::Delete, "/gone", "h").success(204))
            .expect("204");
        assert_eq!(body, "");
        let e = client
            .send(&Request::write(Method::Post, "/bad", "h").success(201))
            .expect_err("400");
        assert_eq!(e.to_string(), "HTTP 400: .sha256 does not match");
        let e = client
            .send(&Request::write(Method::Put, "/echo", "h").without_refusal_text())
            .expect_err("400");
        assert!(!e.to_string().contains("deadbeef"), "{e}");
        assert!(e.to_string().contains("answered HTTP 400"), "{e}");
        let e = client.send(&Request::get("/denied")).expect_err("403");
        assert_eq!(e.exit_code(), 4);
        // A 200 where 201 was expected is not the expected answer.
        let e = client
            .send(&Request::write(Method::Post, "/x", "h").success(201))
            .expect_err("200");
        assert!(e.to_string().contains("expected 201"), "{e}");
    }

    #[test]
    fn success_any_accepts_each_listed_status_and_quotes_the_first() {
        let fake = TlsFake::with(Options::default(), |rec| match rec.target.as_str() {
            "/a" => Reply::status(200, r#"{"x":1}"#),
            "/b" => Reply::status(202, r#"{"x":2}"#),
            "/c" => Reply::status(204, ""),
            _ => Reply::status(201, "{}"),
        });
        let client = client_for(&fake);
        let req = |path| Request::write(Method::Post, path, "h").success_any(&[200, 202, 204]);
        assert_eq!(
            client.send_status(&req("/a")).expect("200"),
            (200, r#"{"x":1}"#.to_string())
        );
        // A secondary status is accepted with an empty body.
        assert_eq!(
            client.send_status(&req("/b")).expect("202"),
            (202, String::new())
        );
        assert_eq!(
            client.send_status(&req("/c")).expect("204"),
            (204, String::new())
        );
        let e = client.send(&req("/d")).expect_err("201");
        assert!(e.to_string().contains("expected 200"), "{e}");
    }

    #[test]
    fn a_single_status_request_is_unchanged_by_success_any_support() {
        let fake = TlsFake::with(Options::default(), |_| Reply::status(202, "{}"));
        let client = client_for(&fake);
        let e = client
            .send(&Request::write(Method::Post, "/x", "h").success(201))
            .expect_err("202");
        assert!(e.to_string().contains("expected 201"), "{e}");
    }

    #[test]
    fn a_secondary_status_returns_an_empty_body_even_when_large() {
        let fake = TlsFake::with(Options::default(), |_| {
            Reply::status(405, &"m".repeat(64 * 1024))
        });
        let client = client_for(&fake);
        let req = Request::write(Method::Delete, "/x", "h")
            .success_any(&[204, 405])
            .max_body(16);
        assert_eq!(client.send_status(&req).expect("405"), (405, String::new()));
    }
}

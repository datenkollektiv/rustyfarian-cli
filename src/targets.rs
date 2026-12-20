//! `fleet targets create` and `fleet targets rotate`: the two commands that show a device
//! token. The token reaches a terminal once and nowhere else.
//!
//! Hygiene: the token lives in `Token` (no `Display`, no `Clone`, a redacted `Debug`). No error
//! text holds the token or any part of an answer body: parse failures are fixed words, and a
//! refused rotation shows its status only, since the server's message could echo the token.
//! A write is never retried, so a lost answer ends in a text that names the rotation.
//!
//! The local checks run in one order, before any prompt or connection: the arguments (a usage
//! error, exit 2), then `--confirm`, then whether stdout is a terminal.

use std::fmt;
use std::io::{self, IsTerminal as _, Write};
use std::process::ExitCode;

use clap::CommandFactory as _;

use crate::cli::Cli;
use crate::fleet::view::{Fields, parse_json};
use crate::fleet::{
    Access, Client, FleetError, Method, Request, encode_path_segment, valid_controller_id,
};

const TARGETS_PATH: &str = "/rest/v1/targets";
/// Bytes of a rotated token: 128 bits, as the backend generates.
const TOKEN_BYTES: usize = 16;
/// The backend's token grammar is `^[0-9a-f]{32,64}$`.
const TOKEN_MIN_LEN: usize = 32;
const TOKEN_MAX_LEN: usize = 64;
// A generated token (two hex digits per byte) must satisfy that grammar.
const _: () = assert!(TOKEN_BYTES * 2 >= TOKEN_MIN_LEN && TOKEN_BYTES * 2 <= TOKEN_MAX_LEN);
/// The `updateStatus` of a target with an open action.
pub(crate) const STATUS_PENDING: &str = "pending";

/// A device token. Not `Clone`, no `Display`: it can only be read with `as_str`, where it is
/// written to the terminal or into the request.
struct Token(String);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

impl Token {
    /// The backend's grammar; anything else is refused.
    fn parse(s: &str) -> Option<Token> {
        let ok = (TOKEN_MIN_LEN..=TOKEN_MAX_LEN).contains(&s.len())
            && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        ok.then(|| Token(s.to_string()))
    }

    /// The lowercase hex of random bytes.
    fn from_bytes(bytes: [u8; TOKEN_BYTES]) -> Token {
        let mut s = String::with_capacity(TOKEN_BYTES * 2);
        for b in bytes {
            s.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
            s.push(char::from(b"0123456789abcdef"[usize::from(b & 0x0f)]));
        }
        Token(s)
    }

    /// A fresh token from the operating system's random source.
    fn generate() -> Result<Token, getrandom::Error> {
        let mut bytes = [0u8; TOKEN_BYTES];
        getrandom::fill(&mut bytes)?;
        Ok(Token::from_bytes(bytes))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

/// Where the commands write: injectable so a test drives them with memory.
struct Console<'a> {
    /// Whether `out` is a terminal; a token is refused otherwise.
    is_terminal: bool,
    out: &'a mut dyn Write,
    err: &'a mut dyn Write,
}

/// Why a command stopped: a usage error exits 2 through clap; anything else is a failure.
#[derive(Debug)]
enum Stop {
    Usage(&'static str),
    Failed(anyhow::Error),
}

impl From<FleetError> for Stop {
    fn from(e: FleetError) -> Stop {
        Stop::Failed(e.into())
    }
}

impl From<anyhow::Error> for Stop {
    fn from(e: anyhow::Error) -> Stop {
        Stop::Failed(e)
    }
}

fn finish(stop: Stop) -> anyhow::Result<ExitCode> {
    match stop {
        // A usage error that does not echo the value.
        Stop::Usage(message) => Cli::command()
            .error(clap::error::ErrorKind::ValueValidation, message)
            .exit(),
        Stop::Failed(e) => Err(e),
    }
}

fn rotate_command(id: &str) -> String {
    format!("`fleet targets rotate {id} --confirm {id}`")
}

/// The local checks of both commands, in one order: the id, `--confirm` (rotate only), then the
/// terminal.
fn check(id: &str, confirm: Option<&str>, console: &Console<'_>) -> Result<(), Stop> {
    if !valid_controller_id(id) {
        return Err(Stop::Usage("the device id is not valid"));
    }
    if confirm.is_some_and(|c| c != id) {
        return Err(FleetError::Request("--confirm does not repeat the device id".into()).into());
    }
    if !console.is_terminal {
        return Err(FleetError::Request(
            "refusing to show a device token unless stdout is a terminal: run this command in a \
             terminal, not through a pipe or a redirect"
                .into(),
        )
        .into());
    }
    Ok(())
}

pub(crate) fn target_path(id: &str) -> String {
    format!("{TARGETS_PATH}/{}", encode_path_segment(id))
}

fn not_a_view(client: &Client, why: &str) -> FleetError {
    FleetError::Request(format!(
        "{} did not send a target view ({why})",
        client.base_url()
    ))
}

/// `GET /targets/{id}`: the view, or `None` for a target that does not exist.
pub(crate) fn get_target(
    client: &Client,
    id: &str,
) -> Result<Option<serde_json::Value>, FleetError> {
    let path = target_path(id);
    match client.get(&path)? {
        (200, body) => parse_json(&body)
            .map(Some)
            .map_err(|why| not_a_view(client, &why)),
        (404, _) => Ok(None),
        (status, _) => Err(client
            .check_status(&path, status)
            .err()
            .unwrap_or_else(|| not_a_view(client, "unexpected status"))),
    }
}

fn exists_text(id: &str) -> String {
    format!(
        "target {id} exists; a lost token is recovered with rotation ({}), never by a second create",
        rotate_command(id)
    )
}

/// What to do when a create or rotate may have committed a token nobody saw.
fn lost_hint(id: &str) -> String {
    format!(
        "the target may exist or hold a token nobody saw: run {} to issue a new one",
        rotate_command(id)
    )
}

/// The token of a 201 answer: an array of exactly one target with the id and a token in the
/// backend's grammar. The error is fixed text with no part of the body in it.
fn created_token(body: &str, id: &str) -> Result<Token, String> {
    let value = parse_json(body)?;
    let serde_json::Value::Array(rows) = &value else {
        return Err("the answer is not a list".to_string());
    };
    let [row] = rows.as_slice() else {
        return Err("the answer is not exactly one target".to_string());
    };
    let f = Fields::of(row, "the answer").map_err(|_| "the answer is not one target")?;
    if f.str("controllerId") != Ok(id) {
        return Err("the answer is for another target".to_string());
    }
    f.str("securityToken")
        .ok()
        .and_then(Token::parse)
        .ok_or_else(|| "the answer has no valid token".to_string())
}

/// Writes the token once. A failed write is an error naming the rotation.
fn deliver(console: &mut Console<'_>, id: &str, headline: &str, token: &Token) -> Result<(), Stop> {
    let text = format!("{headline} {id}\ntoken: {}\n", token.as_str());
    let written = console
        .out
        .write_all(text.as_bytes())
        .and_then(|()| console.out.flush());
    drop(text);
    if let Err(e) = written {
        return Err(FleetError::Request(format!(
            "writing to stdout failed ({}); the token may not have been shown completely: rotate it with {}",
            e.kind(),
            rotate_command(id)
        ))
        .into());
    }
    // Best effort: the token is out already, a closed stderr changes nothing.
    let _ = writeln!(
        console.err,
        "warning: the token is shown once and is not stored: copy it now"
    );
    Ok(())
}

pub struct CreateArgs {
    pub id: String,
    pub mgmt_url: Option<String>,
}

pub struct RotateArgs {
    pub id: String,
    pub confirm: String,
    pub open_action: bool,
    pub mgmt_url: Option<String>,
}

fn with_stdio<T>(f: impl FnOnce(&mut Console<'_>) -> T) -> T {
    let mut out = io::stdout();
    let mut err = io::stderr();
    let mut console = Console {
        is_terminal: out.is_terminal(),
        out: &mut out,
        err: &mut err,
    };
    f(&mut console)
}

fn connect(mgmt_url: Option<&str>) -> anyhow::Result<Client> {
    Ok(Access::resolve(mgmt_url)?.connect()?)
}

/// `fleet targets create <id>`: the id must not exist; the backend issues the token.
pub fn create(args: CreateArgs) -> anyhow::Result<ExitCode> {
    with_stdio(|console| {
        create_with(console, &args.id, || connect(args.mgmt_url.as_deref()))
            .map(|()| ExitCode::SUCCESS)
            .or_else(finish)
    })
}

/// `fleet targets rotate <id> --confirm <id> [--open-action]`: a new token for an existing
/// target.
pub fn rotate(args: RotateArgs) -> anyhow::Result<ExitCode> {
    with_stdio(|console| {
        rotate_with(console, &args.id, &args.confirm, args.open_action, || {
            connect(args.mgmt_url.as_deref())
        })
        .map(|()| ExitCode::SUCCESS)
        .or_else(finish)
    })
}

/// `connect` runs after the checks, so a refusal never opens a connection or asks a prompt.
fn create_with(
    console: &mut Console<'_>,
    id: &str,
    connect: impl FnOnce() -> anyhow::Result<Client>,
) -> Result<(), Stop> {
    check(id, None, console)?;
    let client = connect()?;
    if get_target(&client, id)?.is_some() {
        return Err(FleetError::Request(exists_text(id)).into());
    }
    // No `securityToken`: the backend generates the token.
    let body = serde_json::json!({ "controllerId": id }).to_string();
    let hint = lost_hint(id);
    let exists = exists_text(id);
    let answer = client.send(
        &Request::write(Method::Post, TARGETS_PATH, &hint)
            .with_body("application/json", body.as_bytes())
            .success(201)
            // Unlike rotate, the request carries no token, so a refusal's message is safe.
            .refusal_for(409, &exists),
    )?;
    let token = created_token(&answer, id).map_err(|why| FleetError::Lost {
        what: format!("POST {TARGETS_PATH}"),
        reason: format!("the 201 answer is not a usable target: {why}"),
        hint: hint.clone(),
        answered: true,
    })?;
    drop(answer);
    deliver(console, id, "created target", &token)
}

fn rotate_with(
    console: &mut Console<'_>,
    id: &str,
    confirm: &str,
    open_action: bool,
    connect: impl FnOnce() -> anyhow::Result<Client>,
) -> Result<(), Stop> {
    check(id, Some(confirm), console)?;
    let client = connect()?;
    let Some(view) = get_target(&client, id)? else {
        return Err(FleetError::Request(format!(
            "no target {id}: enrol it with `fleet targets create {id}`"
        ))
        .into());
    };
    let status = Fields::of(&view, "the target view")
        .and_then(|f| f.str("updateStatus").map(str::to_string))
        .map_err(|_| {
            FleetError::Request(format!(
                "{} sent a target view without an updateStatus",
                client.base_url()
            ))
        })?;
    let open = status == STATUS_PENDING;
    if open && !open_action {
        return Err(FleetError::Request(format!(
            "target {id} has an open action: a new token would silence it into error 2001; wait \
             until it finishes (`fleet devices`), or pass --open-action to rotate anyway (a \
             device that lost its token cannot finish it)"
        ))
        .into());
    }
    let token = Token::generate().map_err(|e| {
        anyhow::anyhow!("cannot read the system's random source ({e}): nothing changed")
    })?;
    let body = format!("{{\"securityToken\":\"{}\"}}", token.as_str());
    let path = target_path(id);
    let hint = lost_hint(id);
    // The request carries the new token, and a server message may echo it: status only.
    client.send(
        &Request::write(Method::Put, &path, &hint)
            .with_body("application/json", body.as_bytes())
            .success(200)
            .without_refusal_text(),
    )?;
    drop(body);
    deliver(console, id, "rotated token for", &token)?;
    if open {
        let _ = writeln!(
            console.err,
            "warning: the open action will end as error 2001 once the device's old token stops working"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::test_client;
    use crate::fleet::tls_fake::{Options, Recorded, Reply, TlsFake};

    fn serve(handler: impl Fn(&Recorded) -> Reply + Send + Sync + 'static) -> TlsFake {
        TlsFake::with(
            Options {
                shared_root: true,
                ..Options::default()
            },
            handler,
        )
    }

    fn client_for(fake: &TlsFake) -> anyhow::Result<Client> {
        test_client(fake).map_err(anyhow::Error::msg)
    }

    struct Mem {
        out: Vec<u8>,
        err: Vec<u8>,
    }

    impl Mem {
        fn new() -> Mem {
            Mem {
                out: Vec::new(),
                err: Vec::new(),
            }
        }
        fn console(&mut self, is_terminal: bool) -> Console<'_> {
            Console {
                is_terminal,
                out: &mut self.out,
                err: &mut self.err,
            }
        }
        fn out(&self) -> String {
            String::from_utf8_lossy(&self.out).into_owned()
        }
        fn err(&self) -> String {
            String::from_utf8_lossy(&self.err).into_owned()
        }
    }

    fn stop_text(s: &Stop) -> String {
        match s {
            Stop::Usage(m) => format!("usage: {m}"),
            Stop::Failed(e) => format!("{e:#}"),
        }
    }

    fn token() -> String {
        Token::generate().expect("random").as_str().to_string()
    }

    fn json(status: u16, body: &str) -> Reply {
        Reply::Answer {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.to_string(),
        }
    }

    fn created(id: &str, tok: &str) -> String {
        format!(r#"[{{"controllerId":"{id}","securityToken":"{tok}"}}]"#)
    }

    fn writes(fake: &TlsFake) -> usize {
        fake.requests().iter().filter(|r| r.method != "GET").count()
    }

    fn run_create(fake: &TlsFake, mem: &mut Mem, id: &str) -> Result<(), Stop> {
        create_with(&mut mem.console(true), id, || client_for(fake))
    }

    fn run_rotate(
        fake: &TlsFake,
        mem: &mut Mem,
        id: &str,
        confirm: &str,
        open: bool,
    ) -> Result<(), Stop> {
        rotate_with(&mut mem.console(true), id, confirm, open, || {
            client_for(fake)
        })
    }

    /// A backend with no target `dev-a1` that creates it with `tok`.
    fn create_backend(tok: String) -> TlsFake {
        serve(move |rec| match rec.method.as_str() {
            "GET" => Reply::status(404, ""),
            "POST" => json(201, &created("dev-a1", &tok)),
            _ => Reply::status(405, ""),
        })
    }

    #[test]
    fn create_shows_the_token_once_on_stdout_and_warns_on_stderr() {
        let tok = token();
        let fake = create_backend(tok.clone());
        let mut mem = Mem::new();
        run_create(&fake, &mut mem, "dev-a1").expect("created");
        assert_eq!(mem.out(), format!("created target dev-a1\ntoken: {tok}\n"));
        assert!(mem.err().contains("shown once"), "{}", mem.err());
        assert!(!mem.err().contains(&tok));
        let seen = fake.requests();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].method, "POST");
        assert_eq!(seen[1].target, "/rest/v1/targets");
        let sent = String::from_utf8_lossy(&seen[1].body).into_owned();
        assert_eq!(sent, r#"{"controllerId":"dev-a1"}"#);
        assert!(!sent.contains("securityToken"));
    }

    #[test]
    fn a_refusal_before_the_connection_never_connects() {
        let fake = create_backend(token());
        for (id, confirm, terminal, want) in [
            ("Dev-A1", None, true, "usage: the device id is not valid"),
            ("svc-a1", None, true, "usage: the device id is not valid"),
            ("dev-a1", None, false, "stdout is a terminal"),
            ("dev-a1", Some("dev-a2"), true, "--confirm does not repeat"),
            ("dev-a1", Some("dev-a1 "), true, "--confirm does not repeat"),
        ] {
            let mut mem = Mem::new();
            let mut connected = false;
            let r = match confirm {
                None => create_with(&mut mem.console(terminal), id, || {
                    connected = true;
                    client_for(&fake)
                }),
                Some(c) => rotate_with(&mut mem.console(terminal), id, c, false, || {
                    connected = true;
                    client_for(&fake)
                }),
            };
            let text = stop_text(&r.expect_err("refused"));
            assert!(text.contains(want), "{id} {confirm:?}: {text}");
            assert!(!connected, "{id} {confirm:?}");
            assert_eq!(mem.out(), "");
        }
        assert!(fake.requests().is_empty());
    }

    #[test]
    fn the_checks_run_in_one_order_arguments_then_confirm_then_terminal() {
        let fake = create_backend(token());
        let mut mem = Mem::new();
        // A bad id wins over a bad confirm and a pipe.
        let r = run_rotate_piped(&fake, &mut mem, "BAD", "other");
        assert!(stop_text(&r.expect_err("bad id")).starts_with("usage:"));
        // A bad confirm wins over a pipe.
        let r = run_rotate_piped(&fake, &mut mem, "dev-a1", "other");
        assert!(stop_text(&r.expect_err("bad confirm")).contains("--confirm"));
        let r = run_rotate_piped(&fake, &mut mem, "dev-a1", "dev-a1");
        assert!(stop_text(&r.expect_err("pipe")).contains("terminal"));
    }

    fn run_rotate_piped(
        fake: &TlsFake,
        mem: &mut Mem,
        id: &str,
        confirm: &str,
    ) -> Result<(), Stop> {
        rotate_with(&mut mem.console(false), id, confirm, false, || {
            client_for(fake)
        })
    }

    #[test]
    fn create_refuses_an_existing_target_without_a_post() {
        let fake = serve(|_| json(200, r#"{"controllerId":"dev-a1","updateStatus":"in_sync"}"#));
        let mut mem = Mem::new();
        let text = stop_text(&run_create(&fake, &mut mem, "dev-a1").expect_err("exists"));
        assert!(text.contains("target dev-a1 exists"), "{text}");
        assert!(text.contains("fleet targets rotate dev-a1 --confirm dev-a1"));
        assert_eq!(writes(&fake), 0);
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn a_409_on_the_post_points_to_rotation_and_shows_no_token() {
        let fake = serve(|rec| match rec.method.as_str() {
            "GET" => Reply::status(404, ""),
            _ => json(409, r#"{"message":"exists"}"#),
        });
        let mut mem = Mem::new();
        let text = stop_text(&run_create(&fake, &mut mem, "dev-a1").expect_err("409"));
        assert!(text.contains("fleet targets rotate"), "{text}");
        assert_eq!(mem.out(), "");
        assert_eq!(writes(&fake), 1);
    }

    #[test]
    fn a_201_that_is_not_one_valid_target_is_a_fixed_error_without_the_token() {
        let tok = token();
        let other = token();
        let bodies = [
            "".to_string(),
            "not json hostile-word".to_string(),
            "{}".to_string(),
            "[]".to_string(),
            format!("{},{}", created("dev-a1", &tok), created("dev-a1", &tok)),
            format!("[{{\"controllerId\":\"dev-a1\",\"securityToken\":\"{tok}\"}},{{}}]"),
            created("dev-a2", &tok),
            format!(
                r#"[{{"controllerId":"dev-a1","securityToken":"{}"}}]"#,
                "A".repeat(32)
            ),
            format!(
                r#"[{{"controllerId":"dev-a1","securityToken":"{}"}}]"#,
                "a".repeat(31)
            ),
            format!(
                r#"[{{"controllerId":"dev-a1","securityToken":"{}"}}]"#,
                "a".repeat(65)
            ),
            r#"[{"controllerId":"dev-a1"}]"#.to_string(),
            format!(r#"["{other}"]"#),
        ];
        for body in bodies {
            let b = body.clone();
            let fake = serve(move |rec| match rec.method.as_str() {
                "GET" => Reply::status(404, ""),
                _ => json(201, &b),
            });
            let mut mem = Mem::new();
            let text = stop_text(&run_create(&fake, &mut mem, "dev-a1").expect_err("bad answer"));
            assert!(text.contains("fleet targets rotate dev-a1"), "{text}");
            assert!(!text.contains(&tok) && !text.contains(&other), "{text}");
            assert!(!text.contains("hostile-word"), "{text}");
            assert_eq!(mem.out(), "", "{body}");
        }
    }

    #[test]
    fn a_lost_answer_after_the_post_names_the_rotation_and_is_not_retried() {
        let fake = serve(|rec| match rec.method.as_str() {
            "GET" => Reply::status(404, ""),
            _ => Reply::Drop,
        });
        let mut mem = Mem::new();
        let text = stop_text(&run_create(&fake, &mut mem, "dev-a1").expect_err("lost"));
        assert!(
            text.contains("fleet targets rotate dev-a1 --confirm dev-a1"),
            "{text}"
        );
        assert_eq!(writes(&fake), 1, "never retried");
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn a_server_error_status_on_create_shows_no_token() {
        let fake = serve(|rec| match rec.method.as_str() {
            "GET" => Reply::status(404, ""),
            _ => json(500, r#"{"message":"boom"}"#),
        });
        let mut mem = Mem::new();
        let text = stop_text(&run_create(&fake, &mut mem, "dev-a1").expect_err("500"));
        assert!(text.contains("HTTP 500"), "{text}");
        assert_eq!(mem.out(), "");
    }

    struct FailingWrite;
    impl Write for FailingWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_failed_stdout_write_after_the_post_says_the_token_was_not_delivered() {
        let tok = token();
        let fake = create_backend(tok.clone());
        let mut err = Vec::new();
        let mut console = Console {
            is_terminal: true,
            out: &mut FailingWrite,
            err: &mut err,
        };
        let r = create_with(&mut console, "dev-a1", || client_for(&fake));
        let text = stop_text(&r.expect_err("stdout failed"));
        assert!(text.contains("writing to stdout failed"), "{text}");
        assert!(text.contains("fleet targets rotate dev-a1"), "{text}");
        assert!(!text.contains(&tok));
        assert!(
            err.is_empty(),
            "no 'copy it now' for a token that was not shown"
        );
    }

    #[test]
    fn the_token_type_redacts_debug() {
        let t = Token::from_bytes([0xab; TOKEN_BYTES]);
        assert_eq!(format!("{t:?}"), "Token(<redacted>)");
        assert_eq!(t.as_str(), "ab".repeat(16));
    }

    #[test]
    fn the_token_grammar_is_32_to_64_lowercase_hex() {
        for ok in ["a".repeat(32), "0f".repeat(32)] {
            assert!(Token::parse(&ok).is_some(), "{ok}");
        }
        for bad in [
            "a".repeat(31),
            "a".repeat(65),
            "A".repeat(32),
            "g".repeat(32),
            String::new(),
        ] {
            assert!(Token::parse(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn generated_tokens_are_distinct_and_valid() {
        let a = Token::generate().expect("random");
        let b = Token::generate().expect("random");
        assert_ne!(a.as_str(), b.as_str());
        assert!(Token::parse(a.as_str()).is_some());
        assert_eq!(a.as_str().len(), 32);
    }

    /// A backend with target `dev-a1` in this `updateStatus`; PUT answers `put_status`.
    fn rotate_backend(
        update_status: &'static str,
        put_status: u16,
        put_body: &'static str,
    ) -> TlsFake {
        serve(move |rec| match rec.method.as_str() {
            "GET" => json(
                200,
                &format!(r#"{{"controllerId":"dev-a1","updateStatus":"{update_status}"}}"#),
            ),
            "PUT" => json(put_status, put_body),
            _ => Reply::status(405, ""),
        })
    }

    #[test]
    fn rotate_puts_a_generated_token_and_shows_it_once() {
        let fake = rotate_backend("in_sync", 200, "{}");
        let mut mem = Mem::new();
        run_rotate(&fake, &mut mem, "dev-a1", "dev-a1", false).expect("rotated");
        let seen = fake.requests();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].method, "PUT");
        assert_eq!(seen[1].target, "/rest/v1/targets/dev-a1");
        let sent: serde_json::Value = serde_json::from_slice(&seen[1].body).expect("json");
        let tok = sent["securityToken"].as_str().expect("token").to_string();
        assert!(Token::parse(&tok).is_some(), "{tok}");
        assert_eq!(
            mem.out(),
            format!("rotated token for dev-a1\ntoken: {tok}\n")
        );
        assert!(mem.err().contains("shown once"));
        assert!(!mem.err().contains("2001"), "no open action, no warning");
    }

    #[test]
    fn rotate_refuses_before_any_write() {
        let missing = serve(|_| Reply::status(404, ""));
        let mut mem = Mem::new();
        let text =
            stop_text(&run_rotate(&missing, &mut mem, "dev-a1", "dev-a1", false).expect_err("404"));
        assert!(
            text.contains("no target dev-a1") && text.contains("fleet targets create dev-a1"),
            "{text}"
        );
        assert_eq!(writes(&missing), 0);

        let no_status = serve(|_| json(200, r#"{"controllerId":"dev-a1"}"#));
        let text = stop_text(
            &run_rotate(&no_status, &mut mem, "dev-a1", "dev-a1", false).expect_err("no status"),
        );
        assert!(text.contains("without an updateStatus"), "{text}");
        assert_eq!(writes(&no_status), 0);

        let pending = rotate_backend("pending", 200, "{}");
        let text = stop_text(
            &run_rotate(&pending, &mut mem, "dev-a1", "dev-a1", false).expect_err("open"),
        );
        assert!(
            text.contains("open action") && text.contains("2001") && text.contains("--open-action"),
            "{text}"
        );
        assert_eq!(writes(&pending), 0);
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn rotate_while_an_action_is_open_needs_the_override_and_then_warns() {
        let fake = rotate_backend("pending", 200, "{}");
        let mut mem = Mem::new();
        run_rotate(&fake, &mut mem, "dev-a1", "dev-a1", true).expect("rotated");
        assert!(mem.out().starts_with("rotated token for dev-a1\ntoken: "));
        assert!(mem.err().contains("error 2001"), "{}", mem.err());
        assert_eq!(writes(&fake), 1);
    }

    #[test]
    fn a_refused_rotation_never_quotes_the_server_message_that_may_echo_the_token() {
        let fake = serve(|rec| match rec.method.as_str() {
            "GET" => json(200, r#"{"controllerId":"dev-a1","updateStatus":"in_sync"}"#),
            _ => {
                // Echo whatever token was sent.
                let sent = String::from_utf8_lossy(&rec.body).into_owned();
                json(400, &serde_json::json!({ "message": sent }).to_string())
            }
        });
        let mut mem = Mem::new();
        let text =
            stop_text(&run_rotate(&fake, &mut mem, "dev-a1", "dev-a1", false).expect_err("400"));
        let sent: serde_json::Value =
            serde_json::from_slice(&fake.requests()[1].body).expect("json");
        let tok = sent["securityToken"].as_str().expect("token");
        assert!(!text.contains(tok), "{text}");
        assert!(text.contains("HTTP 400"), "{text}");
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn a_lost_rotation_answer_names_the_rotation_and_is_not_retried() {
        let fake = serve(|rec| match rec.method.as_str() {
            "GET" => json(200, r#"{"controllerId":"dev-a1","updateStatus":"in_sync"}"#),
            _ => Reply::Drop,
        });
        let mut mem = Mem::new();
        let text =
            stop_text(&run_rotate(&fake, &mut mem, "dev-a1", "dev-a1", false).expect_err("lost"));
        assert!(
            text.contains("fleet targets rotate dev-a1 --confirm dev-a1"),
            "{text}"
        );
        let sent: serde_json::Value =
            serde_json::from_slice(&fake.requests()[1].body).expect("json");
        assert!(
            !text.contains(sent["securityToken"].as_str().expect("token")),
            "{text}"
        );
        assert_eq!(writes(&fake), 1);
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn a_failed_stdout_write_after_the_put_says_the_token_was_not_delivered() {
        let fake = rotate_backend("in_sync", 200, "{}");
        let mut err = Vec::new();
        let mut console = Console {
            is_terminal: true,
            out: &mut FailingWrite,
            err: &mut err,
        };
        let r = rotate_with(&mut console, "dev-a1", "dev-a1", false, || {
            client_for(&fake)
        });
        let text = stop_text(&r.expect_err("stdout failed"));
        assert!(text.contains("not have been shown completely"), "{text}");
        assert!(text.contains("fleet targets rotate dev-a1"), "{text}");
    }

    #[test]
    fn exit_codes_follow_the_error_class() {
        let fake = serve(|_| Reply::status(401, ""));
        let mut mem = Mem::new();
        let Stop::Failed(e) = run_create(&fake, &mut mem, "dev-a1").expect_err("401") else {
            panic!("not a failure");
        };
        let class = e.downcast_ref::<FleetError>().expect("fleet error");
        assert_eq!(class.exit_code(), 4);
    }
}

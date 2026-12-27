//! `fleet targets create` and `fleet targets rotate`: the two commands that show a device
//! token. The token reaches its sink once and nowhere else: the terminal, or gopass with
//! `--gopass`.
//!
//! Hygiene: the token lives in `Token` (no `Display`, no `Clone`, a redacted `Debug`). No error
//! text holds the token or any part of an answer body: parse failures are fixed words, and a
//! refused rotation shows its status only, since the server's message could echo the token.
//! A write is never retried, so a lost answer ends in a text that names the rotation.
//!
//! The local checks run in one order, before any prompt or connection: the arguments (a usage
//! error, exit 2), then `--confirm`, then the sink. Without `--gopass` the sink is the terminal
//! and stdout must be one. With `--gopass <path>` the token goes only to `gopass insert -f` on
//! stdin and the check is the path rule plus a `gopass ls --flat` preflight (a refusal, exit 2);
//! stdout then holds one `ok` line. When the server issued a token that gopass did not store,
//! the error is [`StoreError::NotStored`] (exit 5): the device holds a token stored nowhere and
//! the text names the rotation that recovers. gopass is behind the [`Gopass`] trait, so the
//! tests never run it; the real one runs with a cleared environment (`proc::gopass_command`),
//! a time limit, and its output forwarded to stderr minus any line holding the token.

use std::ffi::OsStr;
use std::fmt;
use std::io::{self, BufRead as _, BufReader, IsTerminal as _, Read, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use clap::CommandFactory as _;
use zeroize::{Zeroize as _, Zeroizing};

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
/// How long `gopass ls --flat` may take. The help text in `cli.rs` quotes it (a test pins that).
pub(crate) const GOPASS_LS_LIMIT: Duration = Duration::from_secs(15);
/// How long `gopass insert -f` may take; a pinentry prompt counts. Quoted in `cli.rs` too.
pub(crate) const GOPASS_INSERT_LIMIT: Duration = Duration::from_secs(60);
/// How often a running child is checked against its deadline.
const CHILD_POLL: Duration = Duration::from_millis(25);
/// How long output already in flight is awaited after the child ended or was killed.
const READER_GRACE: Duration = Duration::from_secs(1);

/// A device token. Not `Clone`, no `Display`: it can only be read with `as_str`, where it is
/// written to the terminal, into the request or to gopass. Scrubbed on drop (best effort).
struct Token(String);

impl Drop for Token {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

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
    fn from_bytes(bytes: &[u8; TOKEN_BYTES]) -> Token {
        let mut s = String::with_capacity(TOKEN_BYTES * 2);
        for &b in bytes {
            s.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
            s.push(char::from(b"0123456789abcdef"[usize::from(b & 0x0f)]));
        }
        Token(s)
    }

    /// A fresh token from the operating system's random source.
    fn generate() -> Result<Token, getrandom::Error> {
        let mut bytes = Zeroizing::new([0u8; TOKEN_BYTES]);
        getrandom::fill(&mut *bytes)?;
        Ok(Token::from_bytes(&bytes))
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

impl From<StoreError> for Stop {
    fn from(e: StoreError) -> Stop {
        Stop::Failed(e.into())
    }
}

/// The rotation that recovers a token: with the gopass path when the token was meant for gopass
/// (then `--open-action` is repeated if it was used, or the retry would be refused).
fn rotate_line(id: &str, gopass: Option<&str>, open_action: bool) -> String {
    let mut line = format!("fleet targets rotate {id} --confirm {id}");
    if let Some(path) = gopass {
        line.push_str(" --gopass ");
        line.push_str(path);
        if open_action {
            line.push_str(" --open-action");
        }
    }
    line
}

fn rotate_command(id: &str, gopass: Option<&GopassPath>, open_action: bool) -> String {
    format!(
        "`{}`",
        rotate_line(id, gopass.map(GopassPath::as_str), open_action)
    )
}

/// Where the token goes, once the local checks passed.
enum Dest<'a> {
    Terminal,
    Gopass {
        path: GopassPath,
        store: &'a dyn Gopass,
    },
}

impl Dest<'_> {
    fn path(&self) -> Option<&GopassPath> {
        match self {
            Dest::Terminal => None,
            Dest::Gopass { path, .. } => Some(path),
        }
    }

    /// Just before the request that changes the server: see [`Gopass::guard_interrupt`].
    fn guard_interrupt(&self) {
        if let Dest::Gopass { store, .. } = self {
            store.guard_interrupt();
        }
    }
}

/// The local checks of both commands, in one order: the id, `--confirm` (rotate only), then the
/// sink: the terminal rule, or the gopass path rule and preflight. None of them connects.
fn check<'a>(
    id: &str,
    confirm: Option<&str>,
    sink: &Sink<'a>,
    console: &Console<'_>,
) -> Result<Dest<'a>, Stop> {
    if !valid_controller_id(id) {
        return Err(Stop::Usage("the device id is not valid"));
    }
    if confirm.is_some_and(|c| c != id) {
        return Err(FleetError::Request("--confirm does not repeat the device id".into()).into());
    }
    match sink {
        Sink::Terminal => {
            if !console.is_terminal {
                return Err(FleetError::Request(
                    "refusing to show a device token unless stdout is a terminal: run this \
                     command in a terminal, not through a pipe or a redirect; or store it with \
                     --gopass <PATH>"
                        .into(),
                )
                .into());
            }
            Ok(Dest::Terminal)
        }
        Sink::Gopass { path, store } => {
            let path = GopassPath::parse(path, id).map_err(|why| {
                StoreError::Refused(format!("the --gopass path is not valid: {why}"))
            })?;
            preflight(&path, *store, confirm.is_none())?;
            Ok(Dest::Gopass {
                path,
                store: *store,
            })
        }
    }
}

/// Asks gopass what exists, before any server call: a create must not overwrite an entry, and a
/// directory at the path would make the insert fail after the server issued the token.
fn preflight(path: &GopassPath, store: &dyn Gopass, creating: bool) -> Result<(), Stop> {
    let entries = store.entries().map_err(|why| {
        StoreError::Refused(format!(
            "cannot list the gopass entries ({}): nothing was changed",
            why.0
        ))
    })?;
    let below = format!("{}/", path.as_str());
    if entries.iter().any(|e| e.starts_with(&below)) {
        return Err(StoreError::Refused(format!(
            "gopass has entries below {}: that path is a directory, not an entry; pick another \
             --gopass path",
            path.as_str()
        ))
        .into());
    }
    // An entry at a proper ancestor (`a/b` for the path `a/b/c`) is a file in the way.
    let segments: Vec<&str> = path.as_str().split('/').collect();
    for end in 1..segments.len() {
        let ancestor = segments[..end].join("/");
        if entries.contains(&ancestor) {
            return Err(StoreError::Refused(format!(
                "the gopass entry {ancestor} is in the way: {} would have to be below an entry; \
                 pick another --gopass path",
                path.as_str()
            ))
            .into());
        }
    }
    if creating && entries.iter().any(|e| e == path.as_str()) {
        return Err(StoreError::Refused(format!(
            "the gopass entry {} exists: create never overwrites it; pick another --gopass path \
             or remove the entry",
            path.as_str()
        ))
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

fn exists_text(id: &str, gopass: Option<&GopassPath>) -> String {
    format!(
        "target {id} exists; a lost token is recovered with rotation ({}), never by a second create",
        rotate_command(id, gopass, false)
    )
}

/// What to do when a create or rotate may have committed a token nobody saw.
fn lost_hint(id: &str, gopass: Option<&GopassPath>, open_action: bool) -> String {
    format!(
        "the target may exist or hold a token nobody saw: run {} to issue a new one",
        rotate_command(id, gopass, open_action)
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

/// Hands the token to its destination: the terminal, or gopass and then one `ok` line.
/// `rotating` is `None` for a create and `Some(open_action)` for a rotate.
fn hand_over(
    console: &mut Console<'_>,
    dest: &Dest<'_>,
    id: &str,
    headline: &str,
    token: &Token,
    rotating: Option<bool>,
) -> Result<(), Stop> {
    let Dest::Gopass { path, store } = dest else {
        return deliver(console, id, headline, token);
    };
    if let Err(why) = store.insert(path, token) {
        return Err(StoreError::NotStored {
            id: id.to_string(),
            path: path.as_str().to_string(),
            rotate: rotating.is_some(),
            open_action: rotating == Some(true),
            why: why.0,
        }
        .into());
    }
    writeln!(console.out, "ok {id}: token in gopass {}", path.as_str())
        .and_then(|()| console.out.flush())
        .map_err(|e| {
            anyhow::Error::new(e).context("writing the ok line failed (the token is stored)")
        })?;
    Ok(())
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
            rotate_command(id, None, false)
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
    pub gopass: Option<String>,
    pub mgmt_url: Option<String>,
}

pub struct RotateArgs {
    pub id: String,
    pub confirm: String,
    pub open_action: bool,
    pub gopass: Option<String>,
    pub mgmt_url: Option<String>,
}

// ---- The gopass sink

/// A gopass entry path: segments of `[A-Za-z0-9._-]`, the last one the device id.
struct GopassPath(String);

impl GopassPath {
    /// The path rule, pure: the error is a fixed text that does not echo the path. Every
    /// segment is non-empty (so no leading, trailing or doubled `/`), is not `.` or `..` and
    /// does not start with `-` (it could read as an option); the last one is the device id.
    fn parse(path: &str, id: &str) -> Result<GopassPath, &'static str> {
        // Words, not the characters: a path that is one of them must not appear in the text.
        const RULE: &str = "segments of letters, digits, dots, underscores and hyphens, joined \
                            by slashes; none empty, a dot, two dots or starting with a hyphen";
        let segment_ok = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && !s.starts_with('-')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        };
        if !path.split('/').all(segment_ok) {
            return Err(RULE);
        }
        if path.rsplit('/').next() != Some(id) {
            return Err("the last segment must be the device id");
        }
        Ok(GopassPath(path.to_string()))
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a gopass call failed, as words for the user (exit code, signal, timeout, not found).
#[derive(Clone, Debug, PartialEq, Eq)]
struct GopassFailure(String);

/// The two gopass calls the commands need; faked in the unit tests, never run for real.
trait Gopass {
    /// `gopass ls --flat`: one entry path per line, trimmed of `\r`.
    fn entries(&self) -> Result<Vec<String>, GopassFailure>;
    /// `gopass insert -f <path>` with the token on stdin.
    fn insert(&self, path: &GopassPath, token: &Token) -> Result<(), GopassFailure>;
    /// Called just before the request that changes the server, on the gopass path only: from
    /// then on a Ctrl-C must not end us before the recovery text is printed. A fake has nothing
    /// to guard.
    fn guard_interrupt(&self) {}
}

/// Where a token goes: the terminal (the default) or gopass.
enum Sink<'a> {
    Terminal,
    Gopass {
        path: &'a str,
        store: &'a dyn Gopass,
    },
}

/// The failures of the gopass sink that `main` maps to an exit code.
#[derive(Debug)]
pub(crate) enum StoreError {
    /// A local refusal before any server call (exit 2).
    Refused(String),
    /// The server issued a token that gopass did not store (exit 5).
    NotStored {
        id: String,
        path: String,
        rotate: bool,
        open_action: bool,
        why: String,
    },
}

impl StoreError {
    /// 2 for a refusal before any server call, 5 for a token the server issued and gopass did
    /// not keep (4 is taken: credentials).
    pub(crate) fn exit_code(&self) -> u8 {
        match self {
            StoreError::Refused(_) => 2,
            StoreError::NotStored { .. } => 5,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Refused(text) => f.write_str(text),
            StoreError::NotStored {
                id,
                path,
                rotate,
                open_action,
                why,
            } => {
                write!(
                    f,
                    "gopass did not store the token for {id} at {path} ({why}): the device holds a \
                     valid token that is stored nowhere, and the entry may be absent or incomplete"
                )?;
                if *rotate {
                    f.write_str("; the old token in gopass no longer works")?;
                }
                write!(
                    f,
                    "\nhint: issue a new token with `{}`",
                    rotate_line(id, Some(path), *open_action)
                )
            }
        }
    }
}

impl std::error::Error for StoreError {}

/// How a child ended under `run_with_timeout`.
#[derive(Debug)]
enum Ran {
    Exited(ExitStatus),
    TimedOut,
}

/// Which of the child's streams a forwarded line came from.
#[derive(Clone, Copy)]
enum Stream {
    Out,
    Err,
}

/// Reads `reader` line by line and sends every line that does not contain `hide` (nothing is
/// dropped for an empty `hide`); ends at EOF or when the receiver is gone.
fn forward_lines(
    reader: impl Read,
    stream: Stream,
    hide: &[u8],
    tx: &mpsc::Sender<(Stream, Vec<u8>)>,
) {
    let mut reader = BufReader::new(reader);
    // A dropped line held the token: scrub the buffer when the thread ends.
    let mut line = Zeroizing::new(Vec::new());
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if !hide.is_empty() && line.windows(hide.len()).any(|w| w == hide) {
            continue;
        }
        if tx.send((stream, line.to_vec())).is_err() {
            break;
        }
    }
}

/// Runs `cmd` with `stdin_data` written and closed (a child that never reads it is not an
/// error: its status decides), hands every output line that does not contain `hide` to `emit`
/// from this thread, and kills and reaps the child after `limit`.
///
/// The reader threads are detached and never joined: a grandchild (pinentry, a gpg-agent) that
/// inherited the pipes keeps them open past the kill, and waiting for EOF would hang the call.
/// After the child ends, the lines already in flight get [`READER_GRACE`] and no more.
fn run_core(
    mut cmd: Command,
    stdin_data: &[u8],
    limit: Duration,
    hide: &str,
    emit: &mut dyn FnMut(Stream, &[u8]),
) -> io::Result<Ran> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + limit;
    let (tx, rx) = mpsc::channel::<(Stream, Vec<u8>)>();
    // A thread the OS refuses is an error, not a panic: the caller may hold a token the server
    // already issued, and must reach its recovery text.
    let mut helpers = || -> io::Result<()> {
        if let Some(mut stdin) = child.stdin.take() {
            // Scrubbed when the thread ends; the kill closes the pipe if the child never reads.
            let data = Zeroizing::new(stdin_data.to_vec());
            std::thread::Builder::new().spawn(move || {
                // EPIPE: the child left without reading; its status tells.
                let _ = stdin.write_all(&data);
            })?;
        }
        if let Some(pipe) = child.stdout.take() {
            let (tx, hide) = (tx.clone(), Zeroizing::new(hide.as_bytes().to_vec()));
            std::thread::Builder::new()
                .spawn(move || forward_lines(pipe, Stream::Out, &hide, &tx))?;
        }
        if let Some(pipe) = child.stderr.take() {
            let (tx, hide) = (tx.clone(), Zeroizing::new(hide.as_bytes().to_vec()));
            std::thread::Builder::new()
                .spawn(move || forward_lines(pipe, Stream::Err, &hide, &tx))?;
        }
        Ok(())
    };
    if let Err(e) = helpers() {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    drop(tx);
    let ran = loop {
        // Forward while waiting, so a prompt shows as it is written.
        match rx.recv_timeout(CHILD_POLL) {
            Ok((stream, line)) => emit(stream, &line),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // Both pipes are closed: nothing to forward, so wait on the clock instead.
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(CHILD_POLL),
        }
        match child.try_wait() {
            Ok(Some(status)) => break Ok(Ran::Exited(status)),
            Ok(None) if Instant::now() < deadline => {}
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Ok(Ran::TimedOut);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(e);
            }
        }
    };
    let grace = Instant::now() + READER_GRACE;
    while let Some(left) = grace.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok((stream, line)) => emit(stream, &line),
            Err(_) => break,
        }
    }
    ran
}

/// [`run_core`] with stdout to `out` and stderr to `err`; a closed sink is ignored (best effort:
/// it must not stop the child from being waited for).
fn run_streams(
    cmd: Command,
    stdin_data: &[u8],
    limit: Duration,
    out: &mut dyn Write,
    err: &mut dyn Write,
    hide: &str,
) -> io::Result<Ran> {
    run_core(cmd, stdin_data, limit, hide, &mut |stream, line| {
        let _ = match stream {
            Stream::Out => out.write_all(line),
            Stream::Err => err.write_all(line),
        };
    })
}

/// [`run_core`] with both streams going to `forward`.
fn run_with_timeout(
    cmd: Command,
    stdin: &[u8],
    limit: Duration,
    forward: &mut dyn Write,
    hide: &str,
) -> io::Result<Ran> {
    run_core(cmd, stdin, limit, hide, &mut |_, line| {
        let _ = forward.write_all(line);
    })
}

/// The absolute path of the first `gopass` on `path_var`: absolute entries only (an empty or
/// relative entry would resolve against the current directory), a regular file with an execute
/// bit.
fn resolve_gopass(path_var: &OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_var)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("gopass"))
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// How a status reads in an error text.
fn describe(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit status {code}"),
        None => format!("{status}"),
    }
}

/// The real gopass: found once on `PATH`, run with the allow-listed environment.
struct RealGopass {
    exe: Option<PathBuf>,
}

impl RealGopass {
    fn from_env() -> RealGopass {
        RealGopass {
            exe: resolve_gopass(&std::env::var_os("PATH").unwrap_or_default()),
        }
    }

    fn exe(&self) -> Result<&PathBuf, GopassFailure> {
        self.exe.as_ref().ok_or_else(|| {
            GopassFailure(
                "no executable `gopass` in an absolute directory of PATH: install gopass or fix \
                 PATH"
                    .into(),
            )
        })
    }
}

impl Gopass for RealGopass {
    fn guard_interrupt(&self) {
        // A Ctrl-C reaches gopass too (same process group); we only have to outlive it to say
        // that the token is stored nowhere. Nothing reads the flag: registering it replaces the
        // default action that would end us. Not before this point, so the HTTP calls before
        // the change stay interruptible. Best effort: without it the default action applies.
        let _ = signal_hook::flag::register(
            signal_hook::consts::SIGINT,
            Arc::new(AtomicBool::new(false)),
        );
    }

    fn entries(&self) -> Result<Vec<String>, GopassFailure> {
        let mut cmd = crate::proc::gopass_command(self.exe()?);
        cmd.args(["ls", "--flat"]);
        let mut listing: Vec<u8> = Vec::new();
        let ran = run_streams(
            cmd,
            b"",
            GOPASS_LS_LIMIT,
            &mut listing,
            &mut io::stderr(),
            "",
        )
        .map_err(|e| GopassFailure(format!("cannot run gopass ({})", e.kind())))?;
        match ran {
            Ran::Exited(s) if s.success() => Ok(String::from_utf8_lossy(&listing)
                .lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .filter(|l| !l.is_empty())
                .collect()),
            Ran::Exited(s) => Err(GopassFailure(format!(
                "`gopass ls --flat` ended with {}",
                describe(s)
            ))),
            Ran::TimedOut => Err(GopassFailure(format!(
                "`gopass ls --flat` timed out after {} s",
                GOPASS_LS_LIMIT.as_secs()
            ))),
        }
    }

    fn insert(&self, path: &GopassPath, token: &Token) -> Result<(), GopassFailure> {
        let mut cmd = crate::proc::gopass_command(self.exe()?);
        cmd.args(["insert", "-f"]).arg(path.as_str());
        let ran = run_with_timeout(
            cmd,
            token.as_str().as_bytes(),
            GOPASS_INSERT_LIMIT,
            &mut io::stderr(),
            token.as_str(),
        )
        .map_err(|e| GopassFailure(format!("cannot run gopass ({})", e.kind())))?;
        match ran {
            Ran::Exited(s) if s.success() => Ok(()),
            Ran::Exited(s) => Err(GopassFailure(format!(
                "`gopass insert` ended with {}",
                describe(s)
            ))),
            Ran::TimedOut => Err(GopassFailure(format!(
                "`gopass insert` timed out after {} s and was killed",
                GOPASS_INSERT_LIMIT.as_secs()
            ))),
        }
    }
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

/// `fleet targets create <id> [--gopass <path>]`: the id must not exist; the backend issues the
/// token.
pub fn create(args: CreateArgs) -> anyhow::Result<ExitCode> {
    let real = args.gopass.is_some().then(RealGopass::from_env);
    let sink = sink_for(args.gopass.as_deref(), real.as_ref());
    with_stdio(|console| {
        create_with(console, &args.id, &sink, || {
            connect(args.mgmt_url.as_deref())
        })
        .map(|()| ExitCode::SUCCESS)
        .or_else(finish)
    })
}

/// The sink of a call: gopass when `--gopass` was given (it always comes with the real store).
fn sink_for<'a>(gopass: Option<&'a str>, real: Option<&'a RealGopass>) -> Sink<'a> {
    match (gopass, real) {
        (Some(path), Some(store)) => Sink::Gopass { path, store },
        _ => Sink::Terminal,
    }
}

/// `fleet targets rotate <id> --confirm <id> [--open-action] [--gopass <path>]`: a new token for
/// an existing target.
pub fn rotate(args: RotateArgs) -> anyhow::Result<ExitCode> {
    let real = args.gopass.is_some().then(RealGopass::from_env);
    let sink = sink_for(args.gopass.as_deref(), real.as_ref());
    with_stdio(|console| {
        rotate_with(
            console,
            &args.id,
            &args.confirm,
            args.open_action,
            &sink,
            || connect(args.mgmt_url.as_deref()),
        )
        .map(|()| ExitCode::SUCCESS)
        .or_else(finish)
    })
}

/// `connect` runs after the checks, so a refusal never opens a connection or asks a prompt.
fn create_with(
    console: &mut Console<'_>,
    id: &str,
    sink: &Sink<'_>,
    connect: impl FnOnce() -> anyhow::Result<Client>,
) -> Result<(), Stop> {
    let dest = check(id, None, sink, console)?;
    let client = connect()?;
    if get_target(&client, id)?.is_some() {
        return Err(FleetError::Request(exists_text(id, dest.path())).into());
    }
    // No `securityToken`: the backend generates the token.
    let body = serde_json::json!({ "controllerId": id }).to_string();
    let hint = lost_hint(id, dest.path(), false);
    let exists = exists_text(id, dest.path());
    dest.guard_interrupt();
    let answer = client.send(
        &Request::write(Method::Post, TARGETS_PATH, &hint)
            .with_body("application/json", body.as_bytes())
            .success(201)
            // Unlike rotate, the request carries no token, so a refusal's message is safe.
            .refusal_for(409, &exists),
    )?;
    // The answer holds the token: scrubbed when dropped (best effort).
    let answer = Zeroizing::new(answer);
    let token = created_token(&answer, id).map_err(|why| FleetError::Lost {
        what: format!("POST {TARGETS_PATH}"),
        reason: format!("the 201 answer is not a usable target: {why}"),
        hint: hint.clone(),
        answered: true,
    })?;
    drop(answer);
    hand_over(console, &dest, id, "created target", &token, None)
}

fn rotate_with(
    console: &mut Console<'_>,
    id: &str,
    confirm: &str,
    open_action: bool,
    sink: &Sink<'_>,
    connect: impl FnOnce() -> anyhow::Result<Client>,
) -> Result<(), Stop> {
    let dest = check(id, Some(confirm), sink, console)?;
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
    // The request body holds the token: scrubbed when dropped (best effort).
    let body = Zeroizing::new(format!("{{\"securityToken\":\"{}\"}}", token.as_str()));
    let path = target_path(id);
    let hint = lost_hint(id, dest.path(), open_action);
    // The request carries the new token, and a server message may echo it: status only.
    dest.guard_interrupt();
    client.send(
        &Request::write(Method::Put, &path, &hint)
            .with_body("application/json", body.as_bytes())
            .success(200)
            .without_refusal_text(),
    )?;
    drop(body);
    hand_over(
        console,
        &dest,
        id,
        "rotated token for",
        &token,
        Some(open_action),
    )?;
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
        create_with(&mut mem.console(true), id, &Sink::Terminal, || {
            client_for(fake)
        })
    }

    fn run_rotate(
        fake: &TlsFake,
        mem: &mut Mem,
        id: &str,
        confirm: &str,
        open: bool,
    ) -> Result<(), Stop> {
        rotate_with(
            &mut mem.console(true),
            id,
            confirm,
            open,
            &Sink::Terminal,
            || client_for(fake),
        )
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
                None => create_with(&mut mem.console(terminal), id, &Sink::Terminal, || {
                    connected = true;
                    client_for(&fake)
                }),
                Some(c) => rotate_with(
                    &mut mem.console(terminal),
                    id,
                    c,
                    false,
                    &Sink::Terminal,
                    || {
                        connected = true;
                        client_for(&fake)
                    },
                ),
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
        rotate_with(
            &mut mem.console(false),
            id,
            confirm,
            false,
            &Sink::Terminal,
            || client_for(fake),
        )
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
        let r = create_with(&mut console, "dev-a1", &Sink::Terminal, || {
            client_for(&fake)
        });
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
        let t = Token::from_bytes(&[0xab; TOKEN_BYTES]);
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
        let r = rotate_with(
            &mut console,
            "dev-a1",
            "dev-a1",
            false,
            &Sink::Terminal,
            || client_for(&fake),
        );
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

    // ---- the gopass sink (gopass is always faked here, never run)

    use std::cell::RefCell;
    use std::path::Path;
    use std::time::Instant;

    const GP: &str = "fleet/devices/dev-a1";
    /// The recovery command a failed store names.
    const RECOVER: &str =
        "fleet targets rotate dev-a1 --confirm dev-a1 --gopass fleet/devices/dev-a1";

    struct FakeGopass {
        listing: Result<Vec<String>, GopassFailure>,
        insert_result: Result<(), GopassFailure>,
        calls: RefCell<Vec<&'static str>>,
        /// (path, token) of every insert, the token exactly as received.
        stored: RefCell<Vec<(String, String)>>,
    }

    impl FakeGopass {
        fn with_entries(entries: &[&str]) -> FakeGopass {
            FakeGopass {
                listing: Ok(entries.iter().map(|e| (*e).to_string()).collect()),
                insert_result: Ok(()),
                calls: RefCell::new(Vec::new()),
                stored: RefCell::new(Vec::new()),
            }
        }
        fn empty() -> FakeGopass {
            FakeGopass::with_entries(&[])
        }
        fn failing_listing() -> FakeGopass {
            FakeGopass {
                listing: Err(GopassFailure("exit status 2".into())),
                ..FakeGopass::empty()
            }
        }
        fn failing_insert() -> FakeGopass {
            FakeGopass {
                insert_result: Err(GopassFailure("exit status 1".into())),
                ..FakeGopass::empty()
            }
        }
        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }
        fn stored(&self) -> Vec<(String, String)> {
            self.stored.borrow().clone()
        }
    }

    impl Gopass for FakeGopass {
        fn entries(&self) -> Result<Vec<String>, GopassFailure> {
            self.calls.borrow_mut().push("entries");
            self.listing.clone()
        }
        fn insert(&self, path: &GopassPath, token: &Token) -> Result<(), GopassFailure> {
            self.calls.borrow_mut().push("insert");
            self.stored
                .borrow_mut()
                .push((path.as_str().to_string(), token.as_str().to_string()));
            self.insert_result.clone()
        }
    }

    /// The exit code `main` would give a stop.
    fn exit_of(stop: &Stop) -> u8 {
        match stop {
            Stop::Usage(_) => 2,
            Stop::Failed(e) => {
                if let Some(s) = e.downcast_ref::<StoreError>() {
                    s.exit_code()
                } else if let Some(f) = e.downcast_ref::<FleetError>() {
                    f.exit_code()
                } else {
                    1
                }
            }
        }
    }

    /// A create to gopass on a piped stdout (not a terminal); `connect` is logged in `gp`.
    fn gp_create(
        fake: &TlsFake,
        gp: &FakeGopass,
        mem: &mut Mem,
        id: &str,
        path: &str,
    ) -> Result<(), Stop> {
        let sink = Sink::Gopass { path, store: gp };
        create_with(&mut mem.console(false), id, &sink, || {
            gp.calls.borrow_mut().push("connect");
            client_for(fake)
        })
    }

    /// A rotate to gopass on a piped stdout; `--confirm` repeats the id.
    fn gp_rotate(
        fake: &TlsFake,
        gp: &FakeGopass,
        mem: &mut Mem,
        id: &str,
        open: bool,
        path: &str,
    ) -> Result<(), Stop> {
        let sink = Sink::Gopass { path, store: gp };
        rotate_with(&mut mem.console(false), id, id, open, &sink, || {
            gp.calls.borrow_mut().push("connect");
            client_for(fake)
        })
    }

    fn ok_line() -> String {
        format!("ok dev-a1: token in gopass {GP}\n")
    }

    fn sent_token(fake: &TlsFake) -> String {
        let sent: serde_json::Value =
            serde_json::from_slice(&fake.requests()[1].body).expect("json");
        sent["securityToken"].as_str().expect("token").to_string()
    }

    #[test]
    fn the_path_rule_accepts_segments_ending_in_the_id() {
        for ok in [
            "dev-a1",
            "fleet/devices/dev-a1",
            "a.b_c-d/dev-a1",
            "Fleet/Dev_1.x/dev-a1",
        ] {
            let p = GopassPath::parse(ok, "dev-a1").unwrap_or_else(|e| panic!("{ok}: {e}"));
            assert_eq!(p.as_str(), ok);
        }
    }

    #[test]
    fn the_path_rule_refuses_everything_else_without_echoing_the_path() {
        for bad in [
            "",
            "/",
            "/dev-a1",
            "fleet/",
            "fleet/dev-a1/",
            "fleet//dev-a1",
            ".",
            "./dev-a1",
            "../dev-a1",
            "fleet/../dev-a1",
            "fleet/./dev-a1",
            "-fleet/dev-a1",
            "fleet/-x/dev-a1",
            "fleet/dev-a2",
            "fleet/dev-a1x",
            "fleet/xdev-a1",
            "dev-a2",
            "fleet/dev-a1/token",
            "fl eet/dev-a1",
            "fleet/dev-a1\n",
            "fleet\\dev-a1",
            "fleet/d\u{e9}v/dev-a1",
            "fleet/*/dev-a1",
            "~/dev-a1",
        ] {
            let Err(why) = GopassPath::parse(bad, "dev-a1") else {
                panic!("{bad:?} was accepted");
            };
            assert!(
                bad.is_empty() || !why.contains(bad),
                "{bad:?} echoed in {why}"
            );
        }
    }

    #[test]
    fn a_piped_stdout_with_gopass_succeeds_with_only_the_ok_line() {
        let tok = token();
        let fake = create_backend(tok.clone());
        let gp = FakeGopass::empty();
        let mut mem = Mem::new();
        gp_create(&fake, &gp, &mut mem, "dev-a1", GP).expect("created");
        assert_eq!(mem.out(), ok_line());
        assert_eq!(mem.err(), "", "no shown-once warning for a stored token");
        assert!(!mem.out().contains(&tok) && !mem.err().contains(&tok));
        // The preflight runs before the connection, the insert after the answer.
        assert_eq!(gp.calls(), ["entries", "connect", "insert"]);
        // The fake got exactly the token the server issued.
        assert_eq!(gp.stored(), [(GP.to_string(), tok)]);
        assert_eq!(writes(&fake), 1);
    }

    #[test]
    fn rotate_stores_exactly_the_token_it_sent_and_overwrites_an_existing_entry() {
        let fake = rotate_backend("in_sync", 200, "{}");
        let gp = FakeGopass::with_entries(&[GP, "fleet/devices/other"]);
        let mut mem = Mem::new();
        gp_rotate(&fake, &gp, &mut mem, "dev-a1", false, GP).expect("rotated");
        assert_eq!(mem.out(), ok_line());
        assert_eq!(mem.err(), "");
        assert_eq!(gp.calls(), ["entries", "connect", "insert"]);
        assert_eq!(gp.stored(), [(GP.to_string(), sent_token(&fake))]);
        assert_eq!(writes(&fake), 1);
    }

    #[test]
    fn rotate_to_gopass_with_an_open_action_still_warns_about_2001() {
        let fake = rotate_backend("pending", 200, "{}");
        let gp = FakeGopass::empty();
        let mut mem = Mem::new();
        gp_rotate(&fake, &gp, &mut mem, "dev-a1", true, GP).expect("rotated");
        assert_eq!(mem.out(), ok_line());
        assert!(mem.err().contains("error 2001"), "{}", mem.err());
        assert!(!mem.err().contains("shown once"));
    }

    #[test]
    fn create_refuses_an_existing_entry_before_any_server_call() {
        let fake = create_backend(token());
        let gp = FakeGopass::with_entries(&["fleet/devices/other", GP]);
        let mut mem = Mem::new();
        let stop = gp_create(&fake, &gp, &mut mem, "dev-a1", GP).expect_err("entry exists");
        assert_eq!(exit_of(&stop), 2, "{}", stop_text(&stop));
        assert!(stop_text(&stop).contains(GP), "{}", stop_text(&stop));
        assert_eq!(gp.calls(), ["entries"]);
        assert!(fake.requests().is_empty());
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn a_directory_at_the_path_is_refused_for_create_and_rotate() {
        let dir = format!("{GP}/token");
        let gp = FakeGopass::with_entries(&[&dir]);
        let fake = create_backend(token());
        let mut mem = Mem::new();
        let stop = gp_create(&fake, &gp, &mut mem, "dev-a1", GP).expect_err("directory");
        assert_eq!(exit_of(&stop), 2, "{}", stop_text(&stop));
        let fake = rotate_backend("in_sync", 200, "{}");
        let gp = FakeGopass::with_entries(&[&dir]);
        let stop = gp_rotate(&fake, &gp, &mut mem, "dev-a1", false, GP).expect_err("directory");
        assert_eq!(exit_of(&stop), 2, "{}", stop_text(&stop));
        assert_eq!(gp.calls(), ["entries"]);
        assert!(fake.requests().is_empty());
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn an_entry_at_an_ancestor_of_the_path_is_refused_for_create_and_rotate() {
        let gp = FakeGopass::with_entries(&["fleet/devices"]);
        let fake = create_backend(token());
        let mut mem = Mem::new();
        let stop = gp_create(&fake, &gp, &mut mem, "dev-a1", GP).expect_err("ancestor");
        assert_eq!(exit_of(&stop), 2, "{}", stop_text(&stop));
        assert!(
            stop_text(&stop).contains("fleet/devices"),
            "{}",
            stop_text(&stop)
        );
        let fake = rotate_backend("in_sync", 200, "{}");
        let gp = FakeGopass::with_entries(&["fleet"]);
        let stop = gp_rotate(&fake, &gp, &mut mem, "dev-a1", false, GP).expect_err("ancestor");
        assert_eq!(exit_of(&stop), 2, "{}", stop_text(&stop));
        assert!(fake.requests().is_empty());
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn run_with_timeout_returns_at_the_limit_although_a_grandchild_holds_the_pipes() {
        let started = Instant::now();
        // The background sleep inherits stdout and stderr and outlives the kill.
        let ran = run_with_timeout(
            sh("sleep 30 & sleep 30", &[]),
            b"",
            Duration::from_millis(200),
            &mut Vec::new(),
            "never-present",
        )
        .expect("ran");
        assert!(matches!(ran, Ran::TimedOut), "{ran:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "hung");
    }

    #[test]
    fn entries_that_only_share_a_prefix_with_the_path_do_not_block() {
        let fake = create_backend(token());
        let gp = FakeGopass::with_entries(&["fleet/devices/dev-a10", "fleet/devices/dev-a1-old"]);
        let mut mem = Mem::new();
        gp_create(&fake, &gp, &mut mem, "dev-a1", GP).expect("created");
        assert_eq!(gp.stored().len(), 1);
    }

    #[test]
    fn a_failing_listing_is_a_refusal_with_exit_2_and_no_server_call() {
        for create in [true, false] {
            let fake = create_backend(token());
            let gp = FakeGopass::failing_listing();
            let mut mem = Mem::new();
            let stop = if create {
                gp_create(&fake, &gp, &mut mem, "dev-a1", GP)
            } else {
                gp_rotate(&fake, &gp, &mut mem, "dev-a1", false, GP)
            }
            .expect_err("listing failed");
            assert_eq!(exit_of(&stop), 2, "{}", stop_text(&stop));
            assert!(stop_text(&stop).contains("exit status 2"));
            assert_eq!(gp.calls(), ["entries"]);
            assert!(fake.requests().is_empty());
        }
    }

    #[test]
    fn the_gopass_checks_run_id_then_confirm_then_path_and_never_connect() {
        let fake = create_backend(token());
        let mut mem = Mem::new();

        // A bad id wins over a bad path: usage, exit 2.
        let gp = FakeGopass::empty();
        let stop = gp_create(&fake, &gp, &mut mem, "BAD", "fleet/BAD2").expect_err("id");
        assert_eq!(exit_of(&stop), 2);
        assert!(gp.calls().is_empty(), "{:?}", gp.calls());

        // A bad --confirm wins over a bad path: exit 1.
        let gp = FakeGopass::empty();
        let sink = Sink::Gopass {
            path: "fleet/dev-a2",
            store: &gp,
        };
        let stop = rotate_with(
            &mut mem.console(false),
            "dev-a1",
            "dev-a2",
            false,
            &sink,
            || client_for(&fake),
        )
        .expect_err("confirm");
        assert_eq!(exit_of(&stop), 1, "{}", stop_text(&stop));
        assert!(stop_text(&stop).contains("--confirm"));
        assert!(gp.calls().is_empty());

        // A bad path is refused (exit 2) before gopass is asked and before the connection.
        for create in [true, false] {
            let gp = FakeGopass::empty();
            let stop = if create {
                gp_create(&fake, &gp, &mut mem, "dev-a1", "../dev-a1")
            } else {
                gp_rotate(&fake, &gp, &mut mem, "dev-a1", false, "fleet/dev-a2")
            }
            .expect_err("path");
            assert_eq!(exit_of(&stop), 2, "{}", stop_text(&stop));
            assert!(gp.calls().is_empty(), "{:?}", gp.calls());
        }
        assert!(fake.requests().is_empty());
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn a_failed_insert_after_the_201_is_exit_5_naming_the_recovery_and_no_token() {
        let tok = token();
        let fake = create_backend(tok.clone());
        let gp = FakeGopass::failing_insert();
        let mut mem = Mem::new();
        let stop = gp_create(&fake, &gp, &mut mem, "dev-a1", GP).expect_err("not stored");
        let text = stop_text(&stop);
        assert_eq!(exit_of(&stop), 5, "{text}");
        assert!(text.contains(RECOVER), "{text}");
        assert!(!text.contains("--open-action"), "{text}");
        assert!(text.contains("exit status 1"), "{text}");
        assert!(!text.contains(&tok), "{text}");
        // The fake saw the issued token; no stream did.
        assert_eq!(gp.stored(), [(GP.to_string(), tok.clone())]);
        assert_eq!(mem.out(), "");
        assert!(!mem.err().contains(&tok), "{}", mem.err());
        assert_eq!(writes(&fake), 1);
    }

    #[test]
    fn a_failed_insert_after_the_put_is_exit_5_and_keeps_open_action_in_the_recovery() {
        for (status, open) in [("in_sync", false), ("pending", true)] {
            let fake = rotate_backend(status, 200, "{}");
            let gp = FakeGopass::failing_insert();
            let mut mem = Mem::new();
            let stop = gp_rotate(&fake, &gp, &mut mem, "dev-a1", open, GP).expect_err("not stored");
            let text = stop_text(&stop);
            let tok = sent_token(&fake);
            assert_eq!(exit_of(&stop), 5, "{text}");
            assert!(text.contains(RECOVER), "{text}");
            assert_eq!(text.contains("--open-action"), open, "{text}");
            assert!(!text.contains(&tok), "{text}");
            assert_eq!(mem.out(), "");
            assert!(!mem.err().contains(&tok), "{}", mem.err());
        }
    }

    #[test]
    fn an_unusable_201_with_gopass_is_exit_1_with_a_gopass_rotate_hint() {
        let fake = serve(|rec| match rec.method.as_str() {
            "GET" => Reply::status(404, ""),
            _ => json(201, "not json"),
        });
        let gp = FakeGopass::empty();
        let mut mem = Mem::new();
        let stop = gp_create(&fake, &gp, &mut mem, "dev-a1", GP).expect_err("unusable");
        let text = stop_text(&stop);
        assert_eq!(exit_of(&stop), 1, "{text}");
        assert!(text.contains(RECOVER), "{text}");
        assert!(!gp.calls().contains(&"insert"));
        assert_eq!(mem.out(), "");
    }

    #[test]
    fn a_lost_answer_with_gopass_names_the_gopass_rotation_and_never_inserts() {
        let fake = serve(|rec| match rec.method.as_str() {
            "GET" => json(200, r#"{"controllerId":"dev-a1","updateStatus":"pending"}"#),
            _ => Reply::Drop,
        });
        let gp = FakeGopass::empty();
        let mut mem = Mem::new();
        let stop = gp_rotate(&fake, &gp, &mut mem, "dev-a1", true, GP).expect_err("lost");
        let text = stop_text(&stop);
        assert_eq!(exit_of(&stop), 1, "{text}");
        assert!(text.contains(&format!("{RECOVER} --open-action")), "{text}");
        assert!(!gp.calls().contains(&"insert"));
        assert_eq!(writes(&fake), 1, "never retried");
    }

    #[test]
    fn the_store_errors_have_their_own_exit_codes() {
        assert_eq!(StoreError::Refused("no".into()).exit_code(), 2);
        let not_stored = StoreError::NotStored {
            id: "dev-a1".into(),
            path: GP.into(),
            rotate: false,
            open_action: false,
            why: "exit status 1".into(),
        };
        assert_eq!(not_stored.exit_code(), 5);
        assert!(not_stored.to_string().contains(RECOVER));
    }

    fn sh(script: &str, args: &[&str]) -> Command {
        let mut c = crate::proc::command("sh");
        c.arg("-c").arg(script).arg("sh").args(args);
        c
    }

    #[test]
    fn run_with_timeout_drops_the_lines_that_hold_the_token_and_forwards_the_rest() {
        let tok = token();
        let mut forwarded: Vec<u8> = Vec::new();
        let ran = run_with_timeout(
            sh(
                r#"echo keep-out; echo "leak $1 here"; echo keep-err >&2"#,
                &[&tok],
            ),
            b"",
            Duration::from_secs(10),
            &mut forwarded,
            &tok,
        )
        .expect("ran");
        assert!(matches!(ran, Ran::Exited(s) if s.success()), "{ran:?}");
        let text = String::from_utf8_lossy(&forwarded).into_owned();
        assert!(
            text.contains("keep-out") && text.contains("keep-err"),
            "{text}"
        );
        assert!(!text.contains(&tok) && !text.contains("leak"), "{text}");
    }

    #[test]
    fn run_with_timeout_writes_the_stdin_and_reports_the_exit_status() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("stdin.txt");
        let ran = run_with_timeout(
            sh(r#"cat > "$1"; exit 3"#, &[file.to_str().expect("utf8")]),
            b"abc123",
            Duration::from_secs(10),
            &mut Vec::new(),
            "never-present",
        )
        .expect("ran");
        assert!(
            matches!(ran, Ran::Exited(s) if s.code() == Some(3)),
            "{ran:?}"
        );
        assert_eq!(std::fs::read(&file).expect("stdin file"), b"abc123");
    }

    #[test]
    fn run_with_timeout_ignores_a_child_that_never_reads_its_stdin() {
        let big = vec![b'x'; 1 << 20];
        let ran = run_with_timeout(
            sh("exit 7", &[]),
            &big,
            Duration::from_secs(10),
            &mut Vec::new(),
            "never-present",
        )
        .expect("a closed pipe is the child's status to judge");
        assert!(
            matches!(ran, Ran::Exited(s) if s.code() == Some(7)),
            "{ran:?}"
        );
    }

    #[test]
    fn run_with_timeout_kills_and_reaps_a_child_past_its_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("pid");
        let started = Instant::now();
        let ran = run_with_timeout(
            sh(
                r#"echo $$ > "$1"; exec sleep 30"#,
                &[pid_file.to_str().expect("utf8")],
            ),
            b"",
            Duration::from_millis(500),
            &mut Vec::new(),
            "never-present",
        )
        .expect("ran");
        assert!(matches!(ran, Ran::TimedOut), "{ran:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
        // Signal 0 finds a zombie too, so a failure here means the child was waited for.
        let pid = std::fs::read_to_string(&pid_file).expect("pid file");
        let alive = crate::proc::command("kill")
            .args(["-0", pid.trim()])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("kill");
        assert!(!alive.success(), "child {} was not reaped", pid.trim());
    }

    fn install(dir: &Path, name: &str, mode: u32) {
        std::fs::write(dir.join(name), "#!/bin/sh\n").expect("write");
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(mode))
            .expect("chmod");
    }

    fn join(dirs: &[&Path]) -> std::ffi::OsString {
        std::env::join_paths(dirs).expect("join PATH")
    }

    #[test]
    fn resolve_gopass_takes_the_first_absolute_executable_regular_file() {
        let plain = tempfile::tempdir().expect("tempdir");
        install(plain.path(), "gopass", 0o644);
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("gopass")).expect("mkdir");
        let good = tempfile::tempdir().expect("tempdir");
        install(good.path(), "gopass", 0o755);
        let later = tempfile::tempdir().expect("tempdir");
        install(later.path(), "gopass", 0o755);

        let path_var = join(&[
            Path::new(""),
            Path::new("relative/bin"),
            plain.path(),
            dir.path(),
            good.path(),
            later.path(),
        ]);
        let found = resolve_gopass(&path_var).expect("a gopass");
        assert_eq!(found, good.path().join("gopass"));
        assert!(found.is_absolute());
    }

    #[test]
    fn resolve_gopass_finds_nothing_without_a_usable_entry() {
        let plain = tempfile::tempdir().expect("tempdir");
        install(plain.path(), "gopass", 0o644);
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("gopass")).expect("mkdir");
        // A relative entry holding a gopass would resolve against the current directory.
        let path_var = join(&[
            Path::new(""),
            Path::new("."),
            Path::new("relative/bin"),
            plain.path(),
            dir.path(),
            Path::new("/nonexistent-dir-for-the-gopass-test"),
        ]);
        assert_eq!(resolve_gopass(&path_var), None);
        assert_eq!(resolve_gopass(OsStr::new("")), None);
    }
}

//! `submit`: build here, upload the image and the scenario to the bench host's `serve`.
//!
//! The order is: token, URL, config, selection and the early refusal of a scenario the host would
//! not run, then the CA and the image (given, or built here), the upload and, with `--wait`, the
//! poll for the verdict. A config or remote failure prints `! <message>` on stdout and exits 2;
//! a failed build or image command exits 1; the verdict maps to 0, 3 or 1.
//!
//! Ctrl-C is handled here and nowhere else: a flag the build steps, the requests and the wait
//! loop look at. It never cancels a submitted job, and a second Ctrl-C ends the process at once.

use std::ffi::OsString;
use std::io::Write as _;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Context;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rustyfarian_cli::bench_config::{self, ConfigError};
use rustyfarian_cli::{bench_remote, paths};
use serde_json::{Map, Value};
use signal_hook::consts::SIGINT as SIGINT_NUMBER;

use crate::bench_http::{self, BenchClient, ENV_CA, ENV_TOKEN, RemoteError, safe};
use crate::cli::SubmitArgs;
use crate::ui;

pub const ENV_URL: &str = "RUSTYFARIAN_BENCH_URL";

/// Exit code for a config problem or an unreachable host, as in the Python client.
const EXIT_CONFIG: u8 = 2;
/// Exit code for a failed build or image command, as a failed run.
const EXIT_BUILD: u8 = 1;
/// Exit code for an abort by Ctrl-C (128 + SIGINT).
const EXIT_ABORTED: u8 = 128 + SIGINT_NUMBER as u8;
/// Exit code for a verdict the bench could not confirm (`unverified`, `incomplete`).
const EXIT_UNVERIFIED: u8 = 3;
/// A poll every second, slept in slices so Ctrl-C is noticed within a tenth of one.
const POLL_SLICE: Duration = Duration::from_millis(100);
const POLL_SLICES: u32 = 10;
/// Everything but the unreserved characters is escaped in the job id of a URL path.
const PATH_UNSAFE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// The base URL as given: the flag wins; an empty variable counts as unset, an empty flag does
/// not (it is a bad URL). `None` when neither is set, which is a usage error for the caller.
pub fn bench_url(flag: Option<String>, env: Option<OsString>) -> Option<String> {
    flag.or_else(|| {
        env.filter(|v| !v.is_empty())
            .map(|v| v.to_string_lossy().into_owned())
    })
}

/// An OS error without Rust's ` (os error N)` suffix, as Python's `strerror`.
fn strerror(e: &std::io::Error) -> String {
    let text = e.to_string();
    match text.rfind(" (os error ") {
        Some(at) => text[..at].to_string(),
        None => text,
    }
}

/// Ctrl-C sets the returned flag. The conditional shutdown goes first: it looks at the flag
/// before the plain registration sets it, so the first Ctrl-C is polite and the second one
/// ends the process with 130 even if something is stuck.
fn install_interrupt() -> anyhow::Result<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register_conditional_shutdown(
        SIGINT_NUMBER,
        i32::from(EXIT_ABORTED),
        Arc::clone(&flag),
    )
    .context("cannot install the Ctrl-C handler")?;
    signal_hook::flag::register(SIGINT_NUMBER, Arc::clone(&flag))
        .context("cannot install the Ctrl-C handler")?;
    Ok(flag)
}

/// A blank line, so the message does not start after the terminal's `^C`.
fn blank_line() {
    let _ = writeln!(std::io::stdout().lock());
}

pub fn run(args: SubmitArgs, bench: &str, repo: Option<PathBuf>) -> anyhow::Result<ExitCode> {
    let interrupt = install_interrupt()?;
    match prepare(args, bench, repo, &interrupt) {
        Ok(code) => Ok(code),
        Err(Stop::Stopped(id)) => {
            blank_line();
            ui::warn(&format!(
                "stopped waiting; job {id} keeps running on the bench host"
            ));
            Ok(ExitCode::from(EXIT_ABORTED))
        }
        Err(Stop::Refused(msg)) => {
            ui::warn(&msg);
            Ok(ExitCode::from(EXIT_CONFIG))
        }
        Err(Stop::Build(msg)) => {
            ui::warn(&msg);
            Ok(ExitCode::from(EXIT_BUILD))
        }
        Err(Stop::Aborted) => {
            blank_line();
            ui::warn("aborted");
            Ok(ExitCode::from(EXIT_ABORTED))
        }
        Err(Stop::UploadAborted) => {
            blank_line();
            ui::warn("aborted; the upload may already have reached the bench host");
            Ok(ExitCode::from(EXIT_ABORTED))
        }
        Err(Stop::Failed(e)) => Err(e),
    }
}

/// Why `submit` stopped:
/// `Refused` (`! msg`, exit 2), `Build` (`! msg`, exit 1),
/// `Aborted` (Ctrl-C before a job exists, or during its upload; 130),
/// `Stopped(id)` (Ctrl-C while waiting, 130; the job keeps running), `Failed` (`error: ...`, exit 1).
enum Stop {
    Refused(String),
    Build(String),
    Aborted,
    /// Ctrl-C while the job upload was in flight: the host may have accepted it. Also 130.
    UploadAborted,
    Stopped(String),
    Failed(anyhow::Error),
}

impl From<ConfigError> for Stop {
    fn from(e: ConfigError) -> Self {
        Stop::Refused(e.message().to_string())
    }
}

/// Everything before the upload, in the order that fails cheapest first: token, URL, config,
/// selection, the host's refusal boundary (before any build), the CA, the image source.
fn prepare(
    args: SubmitArgs,
    bench: &str,
    repo: Option<PathBuf>,
    interrupt: &Arc<AtomicBool>,
) -> Result<ExitCode, Stop> {
    let token = bench_http::token().map_err(Stop::Refused)?;
    let base = bench_remote::base_url(bench, token.is_some(), ENV_TOKEN)?;
    let repo = paths::resolve(&repo.unwrap_or_else(|| PathBuf::from(".")))
        .context("cannot determine the current directory")
        .map_err(Stop::Failed)?;
    let cfg = bench_config::load(&repo)?;
    let scenario = bench_remote::select(&cfg, &args.board, &args.example, args.check.as_deref())?;
    let reasons = bench_remote::remote_violations(scenario);
    if !reasons.is_empty() {
        ui::warn(&bench_remote::violation_line(scenario, &reasons));
        return Ok(ExitCode::from(EXIT_CONFIG));
    }
    let tls = if base.starts_with("https://") {
        let ca = std::env::var_os(ENV_CA);
        Some(bench_http::ca_connector(ca.as_deref()).map_err(Stop::Refused)?)
    } else {
        None
    };
    let image = match &args.image {
        Some(path) => std::fs::read(path)
            .map_err(|e| Stop::Refused(format!("--image {}: {}", path.display(), strerror(&e))))?,
        None if !cfg.image_for(&scenario.board).is_empty() => build_image(
            &cfg,
            scenario,
            &args.example,
            &repo,
            !args.no_build,
            interrupt,
        )?,
        None => {
            return Err(Stop::Refused(format!(
                "board {} has no image: pass --image PATH or define an `image` command in bench.toml",
                scenario.board.key
            )));
        }
    };
    let body = bench_remote::job_body(scenario, &args.example, &image)?;
    if interrupt.load(Ordering::SeqCst) {
        return Err(Stop::Aborted);
    }
    let client = BenchClient::new(&base, token, tls).with_interrupt(Arc::clone(interrupt));
    let job = client
        .post_json("/jobs", &body)
        .map_err(|e| remote_stop(e, || Stop::UploadAborted))?;
    let Some(id) = job_id(&job) else {
        return Err(unexpected(&format!("{}/jobs", base.trim_end_matches('/'))));
    };
    ui::info(&format!("submitted job {}", safe(&id)));
    if !args.wait {
        return Ok(ExitCode::SUCCESS);
    }
    wait(&client, &base, &id, interrupt)
}

/// A failed request is exit 2 with its own line; an interrupt becomes what the phase says.
fn remote_stop(e: RemoteError, interrupted: impl FnOnce() -> Stop) -> Stop {
    match e {
        RemoteError::Failed(msg) => Stop::Refused(msg),
        RemoteError::Interrupted => interrupted(),
    }
}

fn unexpected(url: &str) -> Stop {
    Stop::Refused(safe(&format!("{url}: unexpected reply")))
}

/// The job's id as text; a JSON number is allowed, as Python's `str()` of it.
fn job_id(reply: &Map<String, Value>) -> Option<String> {
    match reply.get("id")? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// One `GET /jobs/<id>` reply, read for what the loop needs.
struct Poll<'a> {
    log: &'a str,
    offset: u64,
    done: bool,
    job: &'a Map<String, Value>,
}

fn parse_poll(reply: &Map<String, Value>) -> Option<Poll<'_>> {
    let job = reply.get("job")?.as_object()?;
    Some(Poll {
        log: reply.get("log")?.as_str()?,
        offset: reply.get("offset")?.as_u64()?,
        done: job.get("status")?.as_str()? == "done",
        job,
    })
}

/// Poll until the job is done, streaming its log; the verdict is the exit code. Whatever the log
/// filter still holds back (a cut-off escape sequence) is flushed on every way out.
fn wait(
    client: &BenchClient,
    base: &str,
    id: &str,
    interrupt: &AtomicBool,
) -> Result<ExitCode, Stop> {
    let mut filter = bench_http::LogFilter::default();
    let result = wait_loop(client, base, id, interrupt, &mut filter);
    if result.is_err() {
        // The original stop wins over a failed flush.
        let _ = write_log(&filter.finish());
    }
    result
}

fn wait_loop(
    client: &BenchClient,
    base: &str,
    id: &str,
    interrupt: &AtomicBool,
    filter: &mut bench_http::LogFilter,
) -> Result<ExitCode, Stop> {
    let encoded = utf8_percent_encode(id, PATH_UNSAFE);
    let mut offset = 0;
    loop {
        if interrupt.load(Ordering::SeqCst) {
            return Err(Stop::Stopped(safe(id)));
        }
        let path = format!("/jobs/{encoded}?offset={offset}");
        let reply = client
            .get_json(&path)
            .map_err(|e| remote_stop(e, || Stop::Stopped(safe(id))))?;
        let Some(poll) = parse_poll(&reply) else {
            return Err(unexpected(&format!("{}{path}", base.trim_end_matches('/'))));
        };
        write_log(&filter.push(poll.log))?;
        offset = poll.offset;
        if poll.done {
            write_log(&filter.finish())?;
            return Ok(report(poll.job));
        }
        for _ in 0..POLL_SLICES {
            if interrupt.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(POLL_SLICE);
        }
    }
}

/// The log as the bench host sent it, already cleaned by `bench_http::LogFilter`: ANSI colour and
/// other CSI sequences removed, any other escape or control character shown as `?` (ADR-010). A reader that left (`| head`) ends the command quietly: `main` treats a broken
/// pipe on the marked stdout write as no failure.
fn write_log(log: &str) -> Result<(), Stop> {
    let mut out = std::io::stdout().lock();
    out.write_all(log.as_bytes())
        .and_then(|()| out.flush())
        .context(crate::fleet::StdoutWrite(
            "failed to write the job log to stdout",
        ))
        .map_err(Stop::Failed)
}

/// A blank line, then `verdict: detail`; the exit code of the verdict. A missing or null verdict
/// reads "None" and fails, as the Python client's `str()` of it.
fn report(job: &Map<String, Value>) -> ExitCode {
    let verdict = match job.get("verdict") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "None".to_string(),
        Some(other) => other.to_string(),
    };
    let detail = match job.get("detail") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    };
    blank_line();
    if detail.is_empty() {
        ui::info(&safe(&verdict));
    } else {
        ui::info(&safe(&format!("{verdict}: {detail}")));
    }
    ExitCode::from(exit_for(&verdict))
}

fn exit_for(verdict: &str) -> u8 {
    match verdict {
        "pass" => 0,
        "unverified" | "incomplete" => EXIT_UNVERIFIED,
        _ => EXIT_BUILD,
    }
}

/// Fill the placeholders of `cmd`, print it as `$ ...` and run it in `repo`. `Ok(true)` when it
/// exited 0. A child killed by SIGINT is an abort, checked before any failure mapping.
fn run_step(
    cmd: &[String],
    what: &str,
    repo: &Path,
    values: &[(&str, &str)],
    interrupt: &AtomicBool,
) -> Result<bool, Stop> {
    let argv = bench_config::render_command(cmd, what, values)?;
    let Some((tool, rest)) = argv.split_first() else {
        return Ok(true);
    };
    ui::info(&format!("$ {}", argv.join(" ")));
    let status = crate::proc::command(tool)
        .args(rest)
        .current_dir(repo)
        .env("ESPFLASH_SKIP_UPDATE_CHECK", "true")
        .status()
        .map_err(|e| {
            let hint = if tool == "espflash" && e.kind() == std::io::ErrorKind::NotFound {
                "; install it with `cargo install espflash`"
            } else {
                ""
            };
            Stop::Refused(format!("cannot run '{tool}' ({}){hint}", strerror(&e)))
        })?;
    // Ctrl-C reaches the child too. Our own handler keeps this process alive, so the flag tells
    // an abort even from a child that caught the signal and exited with a code.
    if status.signal() == Some(SIGINT_NUMBER) || interrupt.load(Ordering::SeqCst) {
        return Err(Stop::Aborted);
    }
    Ok(status.success())
}

/// Build (unless `build` is false), then run the `image` command to a temp path and read it.
/// The temp directory goes away on every normal path out, including an early return; a forced
/// second Ctrl-C exits at once and leaves it behind.
fn build_image(
    cfg: &bench_config::BenchConfig,
    scenario: &bench_config::Scenario,
    example: &str,
    repo: &Path,
    build: bool,
    interrupt: &AtomicBool,
) -> Result<Vec<u8>, Stop> {
    let board = &scenario.board;
    let step = |cmd, what, values: &[(&str, &str)]| run_step(cmd, what, repo, values, interrupt);
    if build && !step(cfg.build_for(board), "build", &[("example", example)])? {
        return Err(Stop::Build("build failed".into()));
    }
    let dir = tempfile::Builder::new()
        .prefix("rustyfarian-bench-")
        .tempdir()
        .context("cannot create a temporary directory for the image")
        .map_err(Stop::Failed)?;
    let path = dir.path().join("image.bin");
    let shown = path.to_string_lossy();
    let values = [("example", example), ("image", shown.as_ref())];
    if !step(cfg.image_for(board), "image", &values)? {
        return Err(Stop::Build("the image command failed".into()));
    }
    std::fs::read(&path).map_err(|_| {
        Stop::Build(format!(
            "the image command wrote no file at {}",
            path.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_wins_over_the_environment() {
        assert_eq!(
            bench_url(Some("http://a".into()), Some("http://b".into())).as_deref(),
            Some("http://a")
        );
        assert_eq!(
            bench_url(None, Some("http://b".into())).as_deref(),
            Some("http://b")
        );
    }

    #[test]
    fn an_empty_variable_is_unset_but_an_empty_flag_is_not() {
        assert_eq!(bench_url(None, Some(OsString::new())), None);
        assert_eq!(bench_url(None, None), None);
        assert_eq!(
            bench_url(Some(String::new()), Some("http://b".into())).as_deref(),
            Some("")
        );
    }

    fn obj(text: &str) -> Map<String, Value> {
        serde_json::from_str(text).expect("json object")
    }

    #[test]
    fn each_verdict_maps_to_its_exit_code() {
        assert_eq!(exit_for("pass"), 0);
        assert_eq!(exit_for("unverified"), 3);
        assert_eq!(exit_for("incomplete"), 3);
        assert_eq!(exit_for("fail"), 1);
        assert_eq!(exit_for("error"), 1);
        assert_eq!(exit_for("None"), 1);
        assert_eq!(exit_for(""), 1);
    }

    #[test]
    fn a_job_id_may_be_a_string_or_a_number_and_nothing_else() {
        assert_eq!(job_id(&obj(r#"{"id":"a-1"}"#)).as_deref(), Some("a-1"));
        assert_eq!(job_id(&obj(r#"{"id":42}"#)).as_deref(), Some("42"));
        assert_eq!(job_id(&obj(r#"{"id":null}"#)), None);
        assert_eq!(job_id(&obj(r#"{}"#)), None);
    }

    #[test]
    fn a_poll_reply_needs_every_key() {
        let ok = obj(r#"{"log":"x","offset":3,"job":{"status":"running"}}"#);
        let poll = parse_poll(&ok).expect("poll");
        assert_eq!((poll.log, poll.offset, poll.done), ("x", 3, false));
        for bad in [
            r#"{"offset":3,"job":{"status":"done"}}"#,
            r#"{"log":"x","job":{"status":"done"}}"#,
            r#"{"log":"x","offset":3}"#,
            r#"{"log":"x","offset":3,"job":{}}"#,
            r#"{"log":"x","offset":-1,"job":{"status":"done"}}"#,
        ] {
            assert!(parse_poll(&obj(bad)).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_job_id_is_percent_encoded_for_the_path() {
        let enc = |s| utf8_percent_encode(s, PATH_UNSAFE).to_string();
        assert_eq!(enc("20260101-ab_c.d~e"), "20260101-ab_c.d~e");
        assert_eq!(enc("a b/../c?x=1#"), "a%20b%2F..%2Fc%3Fx%3D1%23");
    }

    #[test]
    fn strerror_drops_the_os_error_suffix() {
        let e = std::io::Error::from_raw_os_error(2);
        assert!(!strerror(&e).contains("os error"), "{}", strerror(&e));
    }
}

//! `detect`: which boards are attached, and which port belongs to a bench board.
//!
//! Bare `detect` is the Python client's diagnostic, byte for byte: it reads no config, probes
//! every candidate port once and prints a table on stdout (`! ...` warnings on stdout too).
//!
//! `detect <TARGET>` is an addition: it runs the board selection `run` will use (chip, MAC and
//! USB VID:PID, never "the only port present") and prints only the chosen port on stdout, so a
//! recipe can capture it. Its `•`/`!` diagnostics go to stderr.
//!
//! Exit codes: `0` found (or table printed), `1` no candidate port, espflash not runnable, or
//! no board chosen (`error: ...`), `2` bad bench definition or usage.

mod ports;
mod probe;
mod select;

use std::io::{self, ErrorKind, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use rustyfarian_cli::bench_config::{self, ConfigError};
use rustyfarian_cli::paths;

use crate::cli::DetectArgs;
use crate::ui::{self, Stream};
use ports::PortSource;
use probe::{EspflashProber, ProbeOutcome, Prober};
use select::{Clock, Env, Request, Say, SelectError};

/// Exit code for an unusable bench definition, as `list` and the Python client.
const EXIT_CONFIG: u8 = 2;

struct SystemClock(Instant);

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
    fn sleep(&self, seconds: f64) {
        thread::sleep(Duration::from_secs_f64(seconds));
    }
}

struct UiSay(Stream);

impl Say for UiSay {
    fn info(&self, msg: &str) {
        ui::info_to(self.0, msg);
    }
    fn warn(&self, msg: &str) {
        ui::warn_to(self.0, msg);
    }
}

pub fn run(args: DetectArgs, repo: Option<PathBuf>) -> anyhow::Result<ExitCode> {
    match args.target {
        None => bare(),
        Some(target) => targeted(
            &target,
            Request {
                port: args.port.as_deref(),
                timeout: args.detect_timeout,
                unique: args.unique_board,
            },
            repo,
        ),
    }
}

/// A closed pipe (`detect | head`) ends quietly; any other write failure is an error.
fn finish(written: io::Result<u8>) -> anyhow::Result<ExitCode> {
    match written {
        Ok(code) => Ok(ExitCode::from(code)),
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
        Err(e) => Err(e).context("failed to write to stdout"),
    }
}

fn bare() -> anyhow::Result<ExitCode> {
    let ports = ports::from_env(Stream::Stdout);
    // No lock held: the warnings below write to stdout themselves.
    finish(table(
        ports.as_ref(),
        &EspflashProber,
        &mut io::stdout(),
        &UiSay(Stream::Stdout),
    ))
}

/// Probe every candidate port once, one line each; the exit code.
fn table(
    ports: &dyn PortSource,
    prober: &dyn Prober,
    out: &mut dyn Write,
    say: &dyn Say,
) -> io::Result<u8> {
    let candidates = ports.candidates();
    if candidates.is_empty() {
        say.warn("no candidate serial ports");
        return Ok(1);
    }
    for port in candidates {
        match prober.probe(&port) {
            Err(missing) => {
                say.warn(&missing.0);
                return Ok(1);
            }
            Ok(ProbeOutcome::Found(d)) => {
                let mac = d.mac.as_deref().unwrap_or("None");
                writeln!(out, "{port:32} {:10} {mac}", d.chip)?;
            }
            Ok(ProbeOutcome::Failed(error)) => writeln!(out, "{port:32} ?          {error}")?,
        }
    }
    Ok(0)
}

/// A bad bench definition: `! <msg>` as `list` prints it, but on stderr, because stdout of the
/// targeted form carries only the port.
fn config_failure(e: &ConfigError) -> ExitCode {
    ui::warn_to(Stream::Stderr, e.message());
    ExitCode::from(EXIT_CONFIG)
}

fn targeted(target: &str, req: Request<'_>, repo: Option<PathBuf>) -> anyhow::Result<ExitCode> {
    let repo = paths::resolve(&repo.unwrap_or_else(|| PathBuf::from(".")))
        .context("cannot determine the current directory")?;
    let cfg = match bench_config::load(&repo) {
        Ok(cfg) => cfg,
        Err(e) => return Ok(config_failure(&e)),
    };
    let board = match cfg.find_board(target) {
        Ok(b) => b,
        Err(e) => return Ok(config_failure(&e)),
    };

    let ports = ports::from_env(Stream::Stderr);
    let say = UiSay(Stream::Stderr);
    let clock = SystemClock(Instant::now());
    let env = Env {
        ports: ports.as_ref(),
        prober: &EspflashProber,
        clock: &clock,
        say: &say,
    };
    let device =
        select::select(board, req, &env).map_err(|e: SelectError| anyhow::Error::new(e))?;
    finish(writeln!(io::stdout(), "{}", device.port).map(|()| 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use probe::{Device, MissingTool};
    use std::cell::RefCell;

    struct Listing(Vec<String>);

    impl PortSource for Listing {
        fn candidates(&self) -> Vec<String> {
            self.0.clone()
        }
        fn usb_ports(&self, _: u16, _: u16, _: Option<&str>) -> Vec<String> {
            Vec::new()
        }
        fn usb_identity(&self, _: &str) -> Option<ports::UsbId> {
            None
        }
    }

    struct Answers(Vec<Result<ProbeOutcome, MissingTool>>, RefCell<usize>);

    impl Prober for Answers {
        fn probe(&self, _: &str) -> Result<ProbeOutcome, MissingTool> {
            let mut n = self.1.borrow_mut();
            *n += 1;
            self.0[*n - 1].clone()
        }
    }

    #[derive(Default)]
    struct Lines(RefCell<Vec<String>>);

    impl Say for Lines {
        fn info(&self, msg: &str) {
            self.0.borrow_mut().push(format!("• {msg}"));
        }
        fn warn(&self, msg: &str) {
            self.0.borrow_mut().push(format!("! {msg}"));
        }
    }

    fn found(chip: &str, mac: Option<&str>) -> Result<ProbeOutcome, MissingTool> {
        Ok(ProbeOutcome::Found(Device {
            port: String::new(),
            chip: chip.into(),
            mac: mac.map(String::from),
        }))
    }

    fn run_table(
        ports: &[&str],
        answers: Vec<Result<ProbeOutcome, MissingTool>>,
    ) -> (u8, String, Vec<String>) {
        let ports = Listing(ports.iter().map(|p| p.to_string()).collect());
        let prober = Answers(answers, RefCell::new(0));
        let mut out = Vec::new();
        let say = Lines::default();
        let code = table(&ports, &prober, &mut out, &say).unwrap();
        (code, String::from_utf8(out).unwrap(), say.0.into_inner())
    }

    #[test]
    fn lines_are_padded_like_python() {
        let (code, out, said) = run_table(
            &["/dev/a", "/dev/b", "/dev/c"],
            vec![
                found("esp32s3", Some("dc:54:75:c8:12:34")),
                Ok(ProbeOutcome::Failed("Error: connection failed".into())),
                found("esp32c3", None),
            ],
        );
        assert_eq!(code, 0);
        assert!(said.is_empty());
        assert_eq!(
            out,
            format!(
                "{:32} esp32s3    dc:54:75:c8:12:34\n{:32} ?          Error: connection failed\n{:32} esp32c3    None\n",
                "/dev/a", "/dev/b", "/dev/c"
            )
        );
    }

    #[test]
    fn no_candidate_port_warns_and_exits_1() {
        let (code, out, said) = run_table(&[], vec![]);
        assert_eq!((code, out.as_str()), (1, ""));
        assert_eq!(said, ["! no candidate serial ports"]);
    }

    #[test]
    fn a_missing_espflash_keeps_the_earlier_lines_and_exits_1() {
        let (code, out, said) = run_table(
            &["/dev/a", "/dev/b"],
            vec![
                found("esp32s3", None),
                Err(MissingTool("cannot run 'espflash' (x)".into())),
            ],
        );
        assert_eq!(code, 1);
        assert_eq!(out.lines().count(), 1);
        assert_eq!(said, ["! cannot run 'espflash' (x)"]);
    }
}

//! `board monitor`: run `espflash monitor` (`--non-interactive` unless `--interactive`),
//! optionally for a fixed time and with the log copied to a file.
//!
//! The log is espflash's stdout, so this command prints nothing of its own to stdout. With
//! `--output` the child's stdout is piped and a thread copies each chunk to our stdout and to
//! the file. Std has no gentler stop than `Child::kill`, so the timed stop is a SIGKILL.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitCode, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;

use crate::board::{self, PortChoice};

/// How often the child and the copy thread are checked while waiting.
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Once the child is gone: how long the copy thread may take to drain the pipe.
const COPY_GRACE: Duration = Duration::from_secs(2);
/// Size of one raw read from the child's stdout.
const CHUNK: usize = 4096;

pub struct MonitorArgs {
    pub port: Option<PathBuf>,
    pub seconds: Option<u64>,
    pub output: Option<PathBuf>,
    pub interactive: bool,
}

fn espflash_args(port: Option<&Path>, interactive: bool) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["monitor".into()];
    if let Some(p) = port {
        args.push("--port".into());
        args.push(p.as_os_str().to_owned());
    }
    if !interactive {
        args.push("--non-interactive".into());
    }
    args
}

/// Copy raw chunks from `src` to `stdout` and `file`, flushing each after every chunk.
/// The file is written first, so it is complete even when stdout is gone.
fn copy_log(
    src: &mut impl Read,
    stdout: &mut impl Write,
    mut file: Option<(&mut impl Write, &Path)>,
) -> anyhow::Result<()> {
    let mut buf = [0u8; CHUNK];
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).context("cannot read the espflash output"),
        };
        if let Some((f, path)) = file.as_mut() {
            f.write_all(&buf[..n])
                .and_then(|()| f.flush())
                .with_context(|| format!("cannot write the log to {}", path.display()))?;
        }
        stdout
            .write_all(&buf[..n])
            .and_then(|()| stdout.flush())
            .context("cannot write the log to stdout")?;
    }
}

/// Stop a child we no longer want. An error because it already exited is not a failure.
fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// A failure the copy thread has reported, if any; clears `copy` once the thread is done.
fn copy_failure(copy: &mut Option<Receiver<anyhow::Result<()>>>) -> Option<anyhow::Error> {
    let rx = copy.as_ref()?;
    match rx.try_recv() {
        Ok(Err(e)) => {
            *copy = None;
            Some(e)
        }
        Ok(Ok(())) => {
            *copy = None;
            None
        }
        Err(TryRecvError::Disconnected) => {
            *copy = None;
            Some(anyhow::anyhow!("the log copy stopped unexpectedly"))
        }
        Err(TryRecvError::Empty) => None,
    }
}

/// Wait for the copy thread once the child is gone, so the tail of the log is written.
/// The wait is bounded: a process still holding the pipe must not hang us.
fn drain(rx: Receiver<anyhow::Result<()>>) -> anyhow::Result<()> {
    match rx.recv_timeout(COPY_GRACE) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => {
            eprintln!("Warning: the log copy did not finish; the end of the log may be missing");
            Ok(())
        }
        Err(RecvTimeoutError::Disconnected) => {
            anyhow::bail!("the log copy stopped unexpectedly")
        }
    }
}

pub fn monitor(args: MonitorArgs) -> anyhow::Result<ExitCode> {
    let choice = match args.port {
        Some(p) => PortChoice::Explicit(p),
        None => board::select_port(),
    };
    let port = board::chosen(&choice);

    // Before espflash starts, so an unwritable path costs nothing on the board.
    let file = match &args.output {
        Some(path) => Some(
            File::create(path)
                .with_context(|| format!("cannot create the log file {}", path.display()))?,
        ),
        None => None,
    };

    // Before espflash starts: a value the clock cannot hold must not reset the board first.
    let deadline = match args.seconds {
        Some(s) => Some(
            Instant::now()
                .checked_add(Duration::from_secs(s))
                .with_context(|| format!("--seconds {s} is too large"))?,
        ),
        None => None,
    };

    let mut cmd = crate::proc::command("espflash");
    cmd.args(espflash_args(port, args.interactive))
        .env("ESPFLASH_SKIP_UPDATE_CHECK", "true");
    if file.is_some() {
        cmd.stdout(Stdio::piped());
    }
    let mut child = cmd.spawn().map_err(board::spawn_error)?;

    let mut copy = None;
    if let (Some(mut f), Some(path)) = (file, args.output) {
        let Some(mut out) = child.stdout.take() else {
            stop(&mut child);
            anyhow::bail!("espflash was started without a stdout pipe");
        };
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let result = copy_log(&mut out, &mut io::stdout(), Some((&mut f, path.as_path())));
            let _ = tx.send(result);
        });
        copy = Some(rx);
    }

    if args.seconds.is_none() && copy.is_none() {
        let status = child.wait().context("failed to wait for espflash")?;
        return board::exit_code(status);
    }

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                // Natural end: drain the rest of the log before reporting.
                if let Some(rx) = copy.take() {
                    drain(rx)?;
                }
                return board::exit_code(status);
            }
            Ok(None) => {}
            Err(e) => {
                stop(&mut child);
                return Err(e).context("failed to wait for espflash");
            }
        }
        if let Some(e) = copy_failure(&mut copy) {
            stop(&mut child);
            return Err(e.context("espflash was stopped"));
        }
        let wait = match deadline {
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    stop(&mut child);
                    if let Some(rx) = copy.take() {
                        drain(rx)?;
                    }
                    return Ok(ExitCode::SUCCESS);
                }
                POLL_INTERVAL.min(d - now)
            }
            None => POLL_INTERVAL,
        };
        thread::sleep(wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_without_port() {
        assert_eq!(espflash_args(None, false), ["monitor", "--non-interactive"]);
    }

    #[test]
    fn args_with_port() {
        assert_eq!(
            espflash_args(Some(Path::new("/dev/x")), false),
            ["monitor", "--port", "/dev/x", "--non-interactive"]
        );
    }

    #[test]
    fn args_interactive_omit_non_interactive() {
        assert_eq!(
            espflash_args(Some(Path::new("/dev/x")), true),
            ["monitor", "--port", "/dev/x"]
        );
    }

    struct Failing;
    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("full"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn copy_writes_both_sinks() {
        let (mut out, mut file) = (Vec::new(), Vec::new());
        let mut src: &[u8] = b"one\ntwo";
        copy_log(&mut src, &mut out, Some((&mut file, Path::new("f.log")))).expect("copy");
        assert_eq!(out, b"one\ntwo");
        assert_eq!(file, b"one\ntwo");
    }

    #[test]
    fn copy_names_the_failing_file() {
        let mut out = Vec::new();
        let mut src: &[u8] = b"x";
        let err = copy_log(&mut src, &mut out, Some((&mut Failing, Path::new("f.log"))))
            .expect_err("fails");
        assert!(format!("{err:#}").contains("f.log"), "{err:#}");
    }

    #[test]
    fn copy_names_stdout() {
        let mut src: &[u8] = b"x";
        let err =
            copy_log(&mut src, &mut Failing, None::<(&mut Vec<u8>, &Path)>).expect_err("fails");
        assert!(format!("{err:#}").contains("stdout"), "{err:#}");
    }
}

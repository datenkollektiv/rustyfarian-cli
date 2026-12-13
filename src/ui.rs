//! Messages of the bench commands: `• info` and `! warn` lines on stdout, as the Python client's
//! `ui.py` prints them (and as `list` does). Colour only on a terminal.
//!
//! `list.rs` keeps its own copy of `warn`; a later change can fold the two together.

use std::io::{self, IsTerminal, Write};

/// A line as printed: the marker in colour on a terminal, plain otherwise.
fn line(marker: &str, colour: &str, msg: &str, tty: bool) -> String {
    if tty {
        format!("\x1b[{colour}m{marker} \x1b[0m{msg}")
    } else {
        format!("{marker} {msg}")
    }
}

/// Where a line goes. Stdout is the default; a command whose stdout carries data (`detect
/// TARGET` prints the port there) sends its diagnostics to stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

fn emit(stream: Stream, marker: &str, colour: &str, msg: &str) {
    // A closed pipe (`submit | head`) must not panic the way `println!` does.
    match stream {
        Stream::Stdout => {
            let mut out = io::stdout().lock();
            let text = line(marker, colour, msg, out.is_terminal());
            let _ = writeln!(out, "{text}").and_then(|()| out.flush());
        }
        Stream::Stderr => {
            let mut out = io::stderr().lock();
            let text = line(marker, colour, msg, out.is_terminal());
            let _ = writeln!(out, "{text}").and_then(|()| out.flush());
        }
    }
}

pub fn info(msg: &str) {
    info_to(Stream::Stdout, msg);
}

pub fn warn(msg: &str) {
    warn_to(Stream::Stdout, msg);
}

pub fn info_to(stream: Stream, msg: &str) {
    emit(stream, "\u{2022}", "36", msg);
}

pub fn warn_to(stream: Stream, msg: &str) {
    emit(stream, "!", "33", msg);
}

/// Asks for a secret without echo, on the terminal itself (`/dev/tty`, not stdin), so it works
/// while stdout or stdin is a pipe. Secrets never come from flags: the caller reads `env_name`
/// first and asks only when that is unset. When the prompt cannot be read (no terminal, Ctrl-D)
/// the error names `env_name` and the error kind, never the input.
#[cfg(unix)]
pub fn prompt_secret(prompt: &str, env_name: &str) -> anyhow::Result<String> {
    rpassword::prompt_password(prompt).map_err(|e| {
        anyhow::anyhow!(
            "{env_name} is not set and the prompt could not be read ({}); set {env_name}",
            e.kind()
        )
    })
}

#[cfg(not(unix))]
pub fn prompt_secret(_prompt: &str, env_name: &str) -> anyhow::Result<String> {
    anyhow::bail!("{env_name} is not set; set it (the prompt is unix-only)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_plain_off_a_terminal_and_coloured_on_one() {
        assert_eq!(line("!", "33", "x", false), "! x");
        assert_eq!(line("\u{2022}", "36", "x", false), "\u{2022} x");
        assert_eq!(line("!", "33", "x", true), "\x1b[33m! \x1b[0mx");
    }
}

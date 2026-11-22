//! `list`: one line per bench scenario, byte-identical to `rustyfarian-bench --repo . list`.
//!
//! A bad bench definition is not an `error:` here: the Python client prints it as `! <msg>` on
//! stdout and exits 2, and the justfiles that call this binary rely on that.

use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Context;
use rustyfarian_cli::bench_config::{self, BenchConfig};
use rustyfarian_cli::paths;

/// Exit code for an unusable bench definition, as in the Python client.
const EXIT_CONFIG: u8 = 2;

pub fn run(repo: Option<PathBuf>) -> anyhow::Result<ExitCode> {
    let repo = paths::resolve(&repo.unwrap_or_else(|| PathBuf::from(".")))
        .context("cannot determine the current directory")?;
    let mut out = io::stdout().lock();
    let cfg = match bench_config::load(&repo) {
        Ok(cfg) => cfg,
        Err(e) => {
            let color = out.is_terminal();
            return finish(
                warn(&mut out, e.message(), color),
                ExitCode::from(EXIT_CONFIG),
            );
        }
    };
    finish(render(&cfg, &mut out), ExitCode::SUCCESS)
}

/// A closed pipe (`list | head`) ends quietly with `code`; any other write failure is an error.
fn finish(written: io::Result<()>, code: ExitCode) -> anyhow::Result<ExitCode> {
    match written {
        Ok(()) => Ok(code),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(code),
        Err(e) => Err(e).context("failed to write to stdout"),
    }
}

fn render(cfg: &BenchConfig, out: &mut dyn Write) -> io::Result<()> {
    for s in &cfg.scenarios {
        let board = &s.board.key;
        writeln!(out, "{board}/{:16} {}", s.name, s.examples.join(", "))?;
    }
    out.flush()
}

fn warn(out: &mut dyn Write, msg: &str, color: bool) -> io::Result<()> {
    if color {
        writeln!(out, "\x1b[33m! \x1b[0m{msg}")?;
    } else {
        writeln!(out, "! {msg}")?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Failing(io::ErrorKind);
    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::from(self.0))
        }
    }

    fn cfg_with(names: &[&str]) -> BenchConfig {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("bench");
        std::fs::create_dir_all(root.join("b1")).unwrap();
        std::fs::write(
            root.join("bench.toml"),
            "[commands]\nbuild = [\"b\"]\nflash = [\"f\"]\n[boards.b1]\nchip = \"esp32\"\nname = \"B\"\n",
        )
        .unwrap();
        for n in names {
            std::fs::write(
                root.join("b1").join(format!("{n}.toml")),
                "examples = [\"e1\", \"e2\"]\n[[step]]\nsay = \"x\"\nexpect = \"a\"\n",
            )
            .unwrap();
        }
        bench_config::load(dir.path()).unwrap()
    }

    #[test]
    fn renders_board_padded_name_and_examples() {
        let cfg = cfg_with(&["short", "a-name-longer-than-16-chars", "größe"]);
        let mut out = Vec::new();
        render(&cfg, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("b1/short            e1, e2\n"), "{text}");
        assert!(
            text.contains("b1/a-name-longer-than-16-chars e1, e2\n"),
            "{text}"
        );
        assert!(text.contains("b1/größe            e1, e2\n"), "{text}");
    }

    #[test]
    fn warn_is_plain_or_yellow() {
        let mut plain = Vec::new();
        warn(&mut plain, "oops", false).unwrap();
        assert_eq!(plain, b"! oops\n");
        let mut color = Vec::new();
        warn(&mut color, "oops", true).unwrap();
        assert_eq!(color, b"\x1b[33m! \x1b[0moops\n");
    }

    #[test]
    fn broken_pipe_is_quiet_and_other_errors_are_not() {
        let cfg = cfg_with(&["s"]);
        let r = render(&cfg, &mut Failing(io::ErrorKind::BrokenPipe));
        assert!(finish(r, ExitCode::SUCCESS).is_ok());
        let r = render(&cfg, &mut Failing(io::ErrorKind::PermissionDenied));
        assert!(finish(r, ExitCode::SUCCESS).is_err());
    }

    #[test]
    fn broken_pipe_on_a_config_error_keeps_exit_2() {
        let w = warn(&mut Failing(io::ErrorKind::BrokenPipe), "oops", false);
        let code = finish(w, ExitCode::from(EXIT_CONFIG)).unwrap();
        assert_eq!(
            format!("{code:?}"),
            format!("{:?}", ExitCode::from(EXIT_CONFIG))
        );
    }
}

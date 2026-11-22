//! `host` subcommands: facts about the machine the CLI runs on.

use anyhow::{Context, bail};

/// Extract the host triple from `rustc -vV` output.
fn parse_host_triple(verbose_version: &str) -> Option<&str> {
    verbose_version
        .lines()
        .find_map(|line| line.strip_prefix("host:"))
        .map(str::trim)
        .filter(|triple| !triple.is_empty())
}

/// Print the active toolchain's host triple to stdout.
pub fn print_target() -> anyhow::Result<()> {
    let output = crate::proc::command("rustc")
        .arg("-vV")
        .output()
        .context("failed to determine rustc host target — is rustc installed?")?;
    if !output.status.success() {
        bail!(
            "failed to determine rustc host target — `rustc -vV` exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let triple = parse_host_triple(&text)
        .context("failed to determine rustc host target — no `host:` line in `rustc -vV` output")?;
    println!("{triple}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_normal_output() {
        let out = "rustc 1.85.0 (4d91de4e4 2025-02-17)\nbinary: rustc\nhost: aarch64-apple-darwin\nrelease: 1.85.0\n";
        assert_eq!(parse_host_triple(out), Some("aarch64-apple-darwin"));
    }

    #[test]
    fn missing_host_line_is_none() {
        assert_eq!(parse_host_triple("rustc 1.85.0\nrelease: 1.85.0\n"), None);
    }

    #[test]
    fn empty_or_blank_host_is_none() {
        assert_eq!(parse_host_triple("host:\n"), None);
        assert_eq!(parse_host_triple("host:   \t\n"), None);
        assert_eq!(parse_host_triple(""), None);
    }
}

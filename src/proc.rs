//! Every child process of this tool starts here, so the fleet credentials never reach one.
//!
//! `FLEET_MGMT_USER`, `FLEET_MGMT_PASSWORD` and `FLEET_MGMT_URL` are for the fleet client only,
//! and `RUSTYFARIAN_BENCH_TOKEN` for the bench client. A child inherits the whole environment by
//! default, and `cargo build` runs every dependency's `build.rs` with it, so each `Command` is
//! made by [`command`], which removes the four.

use std::ffi::OsStr;
use std::process::Command;

use crate::bench_http::ENV_TOKEN;
use crate::fleet::{ENV_PASSWORD, ENV_URL, ENV_USER};

/// A `Command` for `program` whose environment lacks the fleet and bench credentials.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    for var in [ENV_URL, ENV_USER, ENV_PASSWORD, ENV_TOKEN] {
        cmd.env_remove(var);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fleet_and_bench_credentials_are_removed() {
        let cmd = command("true");
        let removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        for var in [ENV_URL, ENV_USER, ENV_PASSWORD, ENV_TOKEN] {
            assert!(removed.iter().any(|r| r == var), "{var}");
        }
    }

    /// A `Command::new` anywhere else would hand the credentials to its child.
    #[test]
    fn no_other_source_file_builds_a_command_by_hand() {
        let needle = ["Command", "::new("].concat();
        let mut dirs = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("src")];
        // Subdirectories too: `src/detect/` and friends hold sources as well.
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("src dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") || path.ends_with("src/proc.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("source");
                assert!(
                    !text.contains(&needle),
                    "{} builds a process by hand; use proc::command",
                    path.display()
                );
            }
        }
    }

    use std::path::Path;
}

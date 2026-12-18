//! Every child process of this tool starts here, so no credential (fleet, bench, portal or SOPS key) reaches one.
//!
//! `FLEET_MGMT_USER`, `FLEET_MGMT_PASSWORD` and `FLEET_MGMT_URL` are for the fleet client only,
//! `RUSTYFARIAN_BENCH_TOKEN` for the bench client, `PORTAL_PSK`, `PORTAL_WIFI_PASS`,
//! `PORTAL_MQTT_PASS` and `PORTAL_DDI_TOKEN` for the portal commands, and the SOPS age key variables
//! ([`SOPS_KEY_ENV`]) for `sops` alone. A child inherits the whole environment by default, and
//! `cargo build` runs every dependency's `build.rs` with it, so each `Command` is made by
//! [`command`], which removes all of them, or by [`sops_command`], which keeps the SOPS keys
//! (ADR-015).

use std::ffi::OsStr;
use std::process::Command;

use crate::bench_http::ENV_TOKEN;
use crate::fleet::{ENV_PASSWORD, ENV_URL, ENV_USER};
use crate::portal::SECRET_ENV;

/// The variables from which `sops` finds its age identity; no other child may see them.
const SOPS_KEY_ENV: [&str; 4] = [
    "SOPS_AGE_KEY",
    "SOPS_AGE_KEY_FILE",
    "SOPS_AGE_KEY_CMD",
    "SOPS_AGE_SSH_PRIVATE_KEY_FILE",
];

/// A `Command` for `program` whose environment lacks every credential of this tool, the SOPS keys included.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = without_tool_secrets(program);
    for var in SOPS_KEY_ENV {
        cmd.env_remove(var);
    }
    cmd
}

/// Like [`command`], but `sops` keeps its age key variables. Only the store code may call this.
pub fn sops_command(program: impl AsRef<OsStr>) -> Command {
    without_tool_secrets(program)
}

fn without_tool_secrets(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    for var in [ENV_URL, ENV_USER, ENV_PASSWORD, ENV_TOKEN]
        .into_iter()
        .chain(SECRET_ENV)
    {
        cmd.env_remove(var);
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOOL_SECRETS: [&str; 8] = [
        ENV_URL,
        ENV_USER,
        ENV_PASSWORD,
        ENV_TOKEN,
        "PORTAL_PSK",
        "PORTAL_WIFI_PASS",
        "PORTAL_MQTT_PASS",
        "PORTAL_DDI_TOKEN",
    ];

    fn removed(cmd: &Command) -> Vec<String> {
        cmd.get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_fleet_bench_and_portal_credentials_are_removed() {
        let removed = removed(&command("true"));
        for var in TOOL_SECRETS {
            assert!(removed.iter().any(|r| r == var), "{var}");
        }
    }

    #[test]
    fn the_sops_age_keys_are_removed_from_an_ordinary_child() {
        let removed = removed(&command("true"));
        for var in [
            "SOPS_AGE_KEY",
            "SOPS_AGE_KEY_FILE",
            "SOPS_AGE_KEY_CMD",
            "SOPS_AGE_SSH_PRIVATE_KEY_FILE",
        ] {
            assert!(removed.iter().any(|r| r == var), "{var}");
        }
    }

    #[test]
    fn sops_keeps_its_age_keys_but_not_the_tool_credentials() {
        let removed = removed(&sops_command("true"));
        for var in TOOL_SECRETS {
            assert!(removed.iter().any(|r| r == var), "{var}");
        }
        for var in SOPS_KEY_ENV {
            assert!(!removed.iter().any(|r| r == var), "{var}");
        }
    }

    /// Any other caller of `sops_command` would hand the age keys to a child that does not need them.
    /// The bare name is matched, not a call, so an alias, a re-export or a function pointer is caught too.
    #[test]
    fn only_the_store_calls_sops_command() {
        let needle = ["sops", "_command"].concat();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).expect("src dir") {
                let path = entry.expect("entry").path();
                if path.is_dir() {
                    dirs.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs")
                    || path.ends_with("src/proc.rs")
                    || path.ends_with("src/portal/psk/store.rs")
                {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("source");
                assert!(
                    !text.contains(&needle),
                    "{} names sops_command; only src/portal/psk/store.rs may",
                    path.display()
                );
            }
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

//! Xtensa GCC discovery for ESP32 and ESP32-S3 builds.
//!
//! The Xtensa linker is not on `PATH` unless the user sourced `export-esp.sh`. When it is
//! missing, the newest one under the usual install roots is put in front of `PATH` for the
//! cargo child only (never for espflash). Nothing found is not an error: embuild may
//! provide its own tools.

use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::Context;

const GCC: &str = "xtensa-esp32-elf-gcc";

/// Install roots below `$HOME`, in order of preference; each holds one dir per version.
const ROOTS: [&str; 2] = [
    ".rustup/toolchains/esp/xtensa-esp-elf",
    ".espressif/tools/xtensa-esp-elf",
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Discovery {
    /// The compiler is already reachable; nothing to change.
    OnPath,
    /// Use this bin dir; `path` is the new `PATH` for the cargo child.
    Prepend { dir: PathBuf, path: OsString },
    /// No compiler anywhere we know of.
    NotFound,
}

/// Look `GCC` up in each `PATH` entry: a regular file with an execute bit.
fn on_path(path: &OsStr) -> bool {
    std::env::split_paths(path).any(|dir| is_executable(&dir.join(GCC)))
}

fn is_executable(p: &Path) -> bool {
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// A name split into digit runs and text, so `esp-9.1` sorts below `esp-15.2`.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Token {
    Text(String),
    Num(u64),
}

fn version_key(name: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut rest = name;
    while let Some(c) = rest.chars().next() {
        let digit = c.is_ascii_digit();
        let end = rest
            .find(|x: char| x.is_ascii_digit() != digit)
            .unwrap_or(rest.len());
        let (head, tail) = rest.split_at(end);
        tokens.push(if digit {
            Token::Num(head.parse().unwrap_or(u64::MAX))
        } else {
            Token::Text(head.to_string())
        });
        rest = tail;
    }
    tokens
}

fn compare_versions(a: &str, b: &str) -> Ordering {
    version_key(a).cmp(&version_key(b))
}

/// The bin dir of the highest-versioned install of the first root that has one.
pub(crate) fn xtensa_bin_dir(home: &Path) -> Option<PathBuf> {
    for root in ROOTS {
        let Ok(entries) = std::fs::read_dir(home.join(root)) else {
            continue;
        };
        let mut versions: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let bin = e.path().join("xtensa-esp-elf/bin");
                is_executable(&bin.join(GCC)).then(|| (e.file_name().to_string_lossy().into(), bin))
            })
            .collect();
        versions.sort_by(|a, b| compare_versions(&a.0, &b.0));
        if let Some((_, bin)) = versions.pop() {
            return Some(bin);
        }
    }
    None
}

/// Decide what the cargo child's `PATH` should be.
pub(crate) fn discover(env_path: Option<&OsStr>, home: Option<&Path>) -> anyhow::Result<Discovery> {
    if env_path.is_some_and(on_path) {
        return Ok(Discovery::OnPath);
    }
    let Some(dir) = home.and_then(xtensa_bin_dir) else {
        return Ok(Discovery::NotFound);
    };
    let old = env_path.map(std::env::split_paths);
    let path = std::env::join_paths(std::iter::once(dir.clone()).chain(old.into_iter().flatten()))
        .with_context(|| format!("cannot put {} in front of PATH", dir.display()))?;
    Ok(Discovery::Prepend { dir, path })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Home {
            let dir = std::env::temp_dir().join(format!("rf-tc-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create dir");
            Home(dir)
        }
        /// A fake compiler at `<home>/<rel>/xtensa-esp-elf/bin/`; returns that bin dir.
        fn gcc(&self, rel: &str) -> PathBuf {
            let bin = self.0.join(rel).join("xtensa-esp-elf/bin");
            fs::create_dir_all(&bin).expect("mkdir");
            let f = bin.join(GCC);
            fs::write(&f, "").expect("write");
            fs::set_permissions(&f, fs::Permissions::from_mode(0o755)).expect("chmod");
            bin
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const RUSTUP: &str = ".rustup/toolchains/esp/xtensa-esp-elf";
    const ESPRESSIF: &str = ".espressif/tools/xtensa-esp-elf";

    #[test]
    fn rustup_is_preferred_over_espressif() {
        let h = Home::new("pref");
        h.gcc(&format!("{ESPRESSIF}/esp-99.0.0"));
        let want = h.gcc(&format!("{RUSTUP}/esp-14.2.0"));
        assert_eq!(xtensa_bin_dir(&h.0), Some(want));
    }

    #[test]
    fn highest_version_wins_numerically() {
        let h = Home::new("ver");
        h.gcc(&format!("{RUSTUP}/esp-9.2.0_2020"));
        let want = h.gcc(&format!("{RUSTUP}/esp-15.2.0_2025"));
        h.gcc(&format!("{RUSTUP}/esp-14.2.0_2024"));
        assert_eq!(xtensa_bin_dir(&h.0), Some(want));
        assert_eq!(compare_versions("esp-9.1", "esp-15.2"), Ordering::Less);
    }

    #[test]
    fn a_dir_without_the_compiler_is_ignored() {
        let h = Home::new("empty");
        fs::create_dir_all(h.0.join(RUSTUP).join("esp-99.0.0/xtensa-esp-elf/bin")).expect("mkdir");
        let want = h.gcc(&format!("{RUSTUP}/esp-1.0.0"));
        assert_eq!(xtensa_bin_dir(&h.0), Some(want));
    }

    #[test]
    fn falls_back_to_espressif_root() {
        let h = Home::new("fallback");
        let want = h.gcc(&format!("{ESPRESSIF}/esp-14.2.0"));
        assert_eq!(xtensa_bin_dir(&h.0), Some(want));
    }

    #[test]
    fn nothing_found() {
        let h = Home::new("none");
        assert_eq!(xtensa_bin_dir(&h.0), None);
        let d = discover(Some(OsStr::new("/usr/bin")), Some(&h.0)).expect("ok");
        assert_eq!(d, Discovery::NotFound);
        assert_eq!(
            discover(None, None).expect("ok"),
            Discovery::NotFound,
            "no HOME, no PATH"
        );
    }

    #[test]
    fn already_on_path_changes_nothing() {
        let h = Home::new("onpath");
        let on = h.gcc("elsewhere");
        h.gcc(&format!("{RUSTUP}/esp-14.2.0"));
        let path = std::env::join_paths([Path::new("/usr/bin"), on.as_path()]).expect("join");
        assert_eq!(
            discover(Some(&path), Some(&h.0)).expect("ok"),
            Discovery::OnPath
        );
    }

    #[test]
    fn a_non_executable_file_on_path_does_not_count() {
        let h = Home::new("noexec");
        let bin = h.0.join("p");
        fs::create_dir_all(&bin).expect("mkdir");
        fs::write(bin.join(GCC), "").expect("write");
        assert!(!on_path(bin.as_os_str()));
    }

    #[test]
    fn the_found_dir_goes_first_on_the_path() {
        let h = Home::new("prepend");
        let want = h.gcc(&format!("{RUSTUP}/esp-14.2.0"));
        let d = discover(Some(OsStr::new("/usr/bin:/bin")), Some(&h.0)).expect("ok");
        let expect = format!("{}:/usr/bin:/bin", want.display());
        assert_eq!(
            d,
            Discovery::Prepend {
                dir: want,
                path: expect.into()
            }
        );
    }
}

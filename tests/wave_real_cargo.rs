//! `wave canary` against the real cargo, offline: what the fake cargo cannot show is what cargo
//! itself does with the scratch crate where it sits (inside a Cargo workspace, below a directory
//! with a `.cargo/config.toml`).
//!
//! The family crate `wvzz-demo-a` exists only as local checkouts, so `--patch` is what resolves it
//! and cargo needs no registry. Each test works in its own directory under `target/tmp` with its
//! own `CARGO_HOME`, so they can run in parallel. That replaces only `$CARGO_HOME/config.toml`:
//! cargo still reads every `.cargo/config.toml` above the scratch directory, and these directories
//! live under `<repo>/target/tmp`, so a `.cargo/config.toml` in the repo, in a parent of the repo,
//! or `$HOME/.cargo/config.toml` when the repo is under `$HOME`, would reach these tests.
//! Every run gets a fresh directory that is removed when the test ends. A directory reused across
//! runs broke CI: the cached `target/` came back with the scratch crate only half there, which
//! `--keep` refuses to overwrite.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;

/// A test directory with the waves, two checkouts of `wvzz-demo-a` and a private `CARGO_HOME`.
struct Rig {
    root: PathBuf,
    /// Removes the directory when the test ends.
    _dir: tempfile::TempDir,
}

impl Rig {
    fn new(label: &str) -> Rig {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave-real-cargo");
        fs::create_dir_all(&base).expect("test base dir");
        let dir = tempfile::Builder::new()
            .prefix(&format!("{label}-"))
            .tempdir_in(&base)
            .expect("test dir");
        let root = fs::canonicalize(dir.path()).expect("canonical test dir");
        let rig = Rig { root, _dir: dir };
        // A family of one: published nowhere, so only a patch can resolve it.
        let waves = rig.root.join("waves");
        fs::create_dir_all(&waves).expect("waves dir");
        fs::write(
            waves.join("2026-12.toml"),
            "[wave]\nname = \"2026-12\"\n[stack]\n[resolve]\n[family]\nwvzz-demo-a = \"1\"\n",
        )
        .expect("wave");
        rig.checkout("one", "1.0.1");
        rig.checkout("two", "1.0.2");
        fs::create_dir_all(rig.root.join("home")).expect("cargo home");
        rig
    }

    /// `<root>/<dir>` as a crate `wvzz-demo-a` of `version`.
    fn checkout(&self, dir: &str, version: &str) -> PathBuf {
        let path = self.root.join(dir);
        fs::create_dir_all(path.join("src")).expect("checkout");
        fs::write(path.join("src/lib.rs"), "").expect("lib.rs");
        fs::write(
            path.join("Cargo.toml"),
            format!(
                "[package]\nname = \"wvzz-demo-a\"\nversion = \"{version}\"\nedition = \"2021\"\n"
            ),
        )
        .expect("manifest");
        path
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// `wave canary --patch wvzz-demo-a=<patch> --keep <keep>`, offline.
    fn canary(&self, patch: &Path, keep: &Path) -> Command {
        let mut c = cargo_bin_cmd!("rustyfarian-cli");
        c.args(["wave", "canary", "--wave", "2026-12", "--waves"])
            .arg(self.path("waves"))
            .arg("--patch")
            .arg(format!("wvzz-demo-a={}", patch.display()))
            .arg("--keep")
            .arg(keep)
            .env("CARGO_HOME", self.path("home"))
            .env("CARGO_NET_OFFLINE", "true");
        c
    }
}

#[test]
fn a_patch_that_a_config_patch_overrides_fails_naming_both_checkouts() {
    let rig = Rig::new("overridden");
    let parent = rig.path("p");
    fs::create_dir_all(parent.join(".cargo")).expect("config dir");
    fs::write(
        parent.join(".cargo/config.toml"),
        format!(
            "[patch.crates-io]\nwvzz-demo-a = {{ path = \"{}\" }}\n",
            rig.path("two").display()
        ),
    )
    .expect("config");
    let one = rig.path("one");
    rig.canary(&one, &parent.join("inner/k"))
        .assert()
        .code(1)
        .stdout(
            predicate::str::contains(format!(
                "W13 fail wvzz-demo-a: --patch {} was not used: cargo resolved wvzz-demo-a 1.0.2 from {}, not the checkout",
                one.display(),
                rig.path("two").display()
            ))
            .and(predicate::str::contains("1 failed, 0 warnings")),
        );
}

#[test]
fn a_patch_with_no_override_resolves_from_its_checkout() {
    let rig = Rig::new("plain");
    let one = rig.path("one");
    rig.canary(&one, &rig.path("free/k"))
        .assert()
        .success()
        .stdout(predicate::str::contains("0 failed, 0 warnings"));
}

#[test]
fn a_patch_path_given_as_a_symlink_is_the_same_checkout() {
    let rig = Rig::new("symlink");
    let link = rig.path("link");
    symlink(rig.path("one"), &link).expect("symlink");
    rig.canary(&link, &rig.path("free/k"))
        .assert()
        .success()
        .stdout(predicate::str::contains("0 failed, 0 warnings"));
}

#[test]
fn a_keep_directory_inside_a_cargo_workspace_resolves() {
    let rig = Rig::new("workspace");
    // The workspace is its own directory, so the checkouts beside it stay outside it.
    fs::create_dir_all(rig.path("ws")).expect("ws dir");
    fs::write(rig.path("ws/Cargo.toml"), "[workspace]\nmembers = []\n").expect("workspace");
    // The second run finds the first one's scratch crate, which is accepted.
    for _ in 0..2 {
        rig.canary(&rig.path("one"), &rig.path("ws/inner/k"))
            .assert()
            .success()
            .stdout(predicate::str::contains("0 failed"));
    }
}

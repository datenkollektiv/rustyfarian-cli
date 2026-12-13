//! `wave check` against the built binary: one fixture repo per check, full stdout and exit code.
//!
//! Each run works on a copy of the fixture under `target/tmp`, which git ignores: `git ls-files`
//! lists nothing there, so these runs exercise the directory-walk fallback, whatever this
//! checkout tracks. `the_git_path_lists_only_tracked_files` covers the git path in its own repo.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command as Std;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wave")
}

fn waves() -> PathBuf {
    fixtures().join("waves")
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create dir");
    for entry in fs::read_dir(from).expect("read dir") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// A fresh copy of `repos/<case>` at `target/tmp/wave/<label>/<case>`; the title shows `<case>`.
fn repo(label: &str, case: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("wave")
        .join(label);
    let _ = fs::remove_dir_all(&root);
    let dir = root.join(case);
    copy_dir(&fixtures().join("repos").join(case), &dir);
    dir
}

/// The binary with no inherited wave or CI environment.
fn cli() -> Command {
    let mut c = cargo_bin_cmd!("rustyfarian-cli");
    c.env_remove("RUSTYFARIAN_CI").env_remove("GITHUB_ACTIONS");
    c
}

fn check(label: &str, case: &str, extra: &[&str]) -> Command {
    let dir = repo(label, case);
    let mut c = cli();
    c.args(["wave", "check", "--repo"])
        .arg(dir)
        .arg("--waves")
        .arg(waves())
        .args(extra);
    c
}

#[test]
fn each_fixture_prints_the_prototypes_report_and_exit_code() {
    // The stdout is what `wave-check.py check` prints for the same fixture and waves directory.
    let cases: &[(&str, &[&str], i32, &str)] = &[
        (
            "clean",
            &[],
            0,
            "wave check: clean against 2026-12\n  0 failed, 0 warnings\n",
        ),
        (
            "undeclared",
            &[],
            1,
            "wave check: undeclared\n  W01 fail Cargo.toml: no `[workspace.metadata.rustyfarian] wave = \"<name>\"` in the root Cargo.toml\n  1 failed, 0 warnings\n",
        ),
        (
            "undeclared",
            &["--wave", "2026-12"],
            0,
            "wave check: undeclared against 2026-12\n  W01 warn Cargo.toml: no `[workspace.metadata.rustyfarian] wave = \"<name>\"` in the root Cargo.toml; checked against --wave 2026-12\n  0 failed, 1 warnings\n",
        ),
        (
            "other-line",
            &[],
            1,
            "wave check: other-line against 2026-12\n  W02 fail Cargo.toml:5: rgb = \"0.7\", wave has \"0.8\": another semver line\n  1 failed, 0 warnings\n",
        ),
        (
            "minimum-below",
            &[],
            1,
            "wave check: minimum-below against 2026-12\n  W02 fail Cargo.toml:5: embassy-futures = \"0.1\", wave has \"0.1.2\": minimum below the wave's\n  1 failed, 0 warnings\n",
        ),
        (
            "exact-pin",
            &[],
            1,
            "wave check: exact-pin against 2026-12\n  W04 fail Cargo.toml:5: rgb = \"=0.8.1\" is an exact pin the wave does not make; add `# wave-pin: <reason>`\n  1 failed, 0 warnings\n",
        ),
        (
            "exact-pin-justified",
            &[],
            0,
            "wave check: exact-pin-justified against 2026-12\n  0 failed, 0 warnings\n",
        ),
        (
            "patch",
            &[],
            1,
            "wave check: patch against 2026-12\n  W10 fail Cargo.toml:5: [patch] overrides pennant\n  1 failed, 0 warnings\n",
        ),
        (
            "lock-duplicate",
            &[],
            1,
            "wave check: lock-duplicate against 2026-12\n  W09 fail Cargo.lock: rgb is locked 2 times: 0.8.50, 0.8.9\n  1 failed, 0 warnings\n",
        ),
        (
            "wrong-idf",
            &[],
            1,
            "wave check: wrong-idf against 2026-12\n  W06 fail .cargo/config.toml: ESP_IDF_VERSION is v5.2, wave has v6.1\n  1 failed, 0 warnings\n",
        ),
        (
            "wrong-bench-pin",
            &[],
            1,
            "wave check: wrong-bench-pin against 2026-12\n  W08 fail justfile:2: the rustyfarian-bench pin is v0.5.0, wave has v0.6.0\n  1 failed, 0 warnings\n",
        ),
        (
            "behind",
            &[],
            0,
            "wave check: behind against 2026-11\n  W11 warn Cargo.toml: on wave 2026-11, current is 2026-12\n  0 failed, 1 warnings\n",
        ),
        (
            "behind",
            &["--release"],
            1,
            "wave check: behind against 2026-11 (release gate)\n  W11 fail Cargo.toml: on wave 2026-11, current is 2026-12\n  1 failed, 0 warnings\n",
        ),
    ];
    for (i, (case, extra, code, stdout)) in cases.iter().enumerate() {
        check(&format!("table-{i}"), case, extra)
            .assert()
            .code(*code)
            .stdout(*stdout)
            .stderr("");
    }
}

/// A scratch waves directory under `target/tmp` holding the named fixture wave files verbatim.
fn scratch_waves(prefix: &str, files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .expect("tempdir");
    for file in files {
        fs::copy(waves().join(file), dir.path().join(file)).expect("copy wave file");
    }
    dir
}

/// Rewrites `file` in place, asserting that `from` was there to be replaced.
fn rewrite(file: &Path, from: &str, to: &str) {
    let text = fs::read_to_string(file).expect("read");
    assert!(text.contains(from), "{} lacks {from:?}", file.display());
    fs::write(file, text.replace(from, to)).expect("write");
}

#[test]
fn a_draft_wave_newer_than_the_open_one_fails_the_release_gate_as_a_draft() {
    let waves_dir = scratch_waves("draft-newer-", &["2026-11.toml", "2026-12.toml"]);
    let draft = waves_dir.path().join("2026-12b.toml");
    fs::copy(waves().join("2026-12.toml"), &draft).expect("copy");
    rewrite(&draft, "name = \"2026-12\"", "name = \"2026-12b\"");
    rewrite(&draft, "status = \"open\"", "status = \"draft\"");
    let dir = repo("draft-newer", "clean");
    rewrite(
        &dir.join("Cargo.toml"),
        "wave = \"2026-12\"",
        "wave = \"2026-12b\"",
    );
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves_dir.path())
        .arg("--release")
        .assert()
        .code(1)
        .stdout("wave check: clean against 2026-12b (release gate)\n  W11 fail Cargo.toml: wave 2026-12b is a draft; nothing releases on a draft\n  1 failed, 0 warnings\n")
        .stderr("");
}

#[test]
fn when_every_wave_is_a_draft_the_release_gate_still_fails() {
    let waves_dir = scratch_waves("all-draft-", &["2026-12.toml"]);
    rewrite(
        &waves_dir.path().join("2026-12.toml"),
        "status = \"open\"",
        "status = \"draft\"",
    );
    let dir = repo("all-draft", "clean");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves_dir.path())
        .arg("--release")
        .assert()
        .code(1)
        .stdout("wave check: clean against 2026-12 (release gate)\n  W11 fail Cargo.toml: wave 2026-12 is a draft; nothing releases on a draft\n  1 failed, 0 warnings\n")
        .stderr("");
}

#[test]
fn an_unknown_wave_names_the_directory_as_given() {
    let out = check("unknown-wave", "clean", &["--wave", "2099-01"])
        .assert()
        .code(1);
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert_eq!(
        stdout,
        format!(
            "wave check: clean\n  W01 fail Cargo.toml: wave '2099-01' has no file in {}\n  1 failed, 0 warnings\n",
            waves().display()
        )
    );
}

#[test]
fn github_actions_adds_an_annotation_after_each_finding() {
    check("annotations", "other-line", &[])
        .env("GITHUB_ACTIONS", "true")
        .assert()
        .code(1)
        .stdout(
            "wave check: other-line against 2026-12\n\
             \x20 W02 fail Cargo.toml:5: rgb = \"0.7\", wave has \"0.8\": another semver line\n\
             ::error file=Cargo.toml,line=5,title=wave W02::rgb = \"0.7\", wave has \"0.8\": another semver line\n\
             \x20 1 failed, 0 warnings\n",
        );
    // Only the exact value `true` turns it on.
    check("annotations-off", "other-line", &[])
        .env("GITHUB_ACTIONS", "1")
        .assert()
        .code(1)
        .stdout(predicate::str::contains("::error").not());
}

#[test]
fn without_a_waves_directory_it_exits_2_and_names_both_ways() {
    let dir = repo("no-waves", "clean");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .assert()
        .code(2)
        .stdout("")
        .stderr(
            predicate::str::starts_with("error: no waves directory").and(
                predicate::str::contains("--waves").and(predicate::str::contains("RUSTYFARIAN_CI")),
            ),
        );
}

#[test]
fn a_repo_that_is_not_a_directory_exits_2_and_names_the_path() {
    let missing = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave/no-such-repo");
    let _ = fs::remove_dir_all(&missing);
    let file = repo("repo-is-a-file", "clean").join("Cargo.toml");
    for (target, with_wave) in [(&missing, true), (&file, true), (&missing, false)] {
        let mut c = cli();
        c.args(["wave", "check", "--release", "--repo"])
            .arg(target)
            .arg("--waves")
            .arg(waves());
        if with_wave {
            c.args(["--wave", "2026-12"]);
        }
        c.assert().code(2).stdout("").stderr(format!(
            "error: --repo {} is not a directory\n",
            target.display()
        ));
    }
    assert!(!missing.exists(), "the check must not create the repo");
}

#[test]
fn the_ci_checkout_supplies_the_waves_directory() {
    let ci = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave/ci-checkout");
    let _ = fs::remove_dir_all(&ci);
    copy_dir(&waves(), &ci.join("conventions/waves"));
    let dir = repo("ci-env", "clean");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .env("RUSTYFARIAN_CI", &ci)
        .assert()
        .success()
        .stdout(predicate::str::contains("against 2026-12"));
}

#[test]
fn an_unreadable_wave_file_exits_2_and_names_the_file() {
    let bad = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave/bad-waves");
    let _ = fs::remove_dir_all(&bad);
    fs::create_dir_all(&bad).expect("dir");
    fs::write(
        bad.join("2026-12.toml"),
        "[wave]\nname = \"2026-12\"\n[stack]\nrgb = \"~0.8\"\n",
    )
    .expect("write");
    let dir = repo("bad-wave", "clean");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(&bad)
        .assert()
        .code(2)
        .stderr(
            predicate::str::contains("2026-12.toml").and(predicate::str::contains(
                "unsupported requirement rgb = \"~0.8\"",
            )),
        );
    let empty = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave/empty-waves");
    let _ = fs::remove_dir_all(&empty);
    fs::create_dir_all(&empty).expect("dir");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(&empty)
        .assert()
        .code(2)
        .stderr(predicate::str::contains("no wave files in"));
}

#[test]
fn an_unparsable_root_manifest_is_a_runtime_error() {
    let dir = repo("bad-root", "clean");
    fs::write(dir.join("Cargo.toml"), "[workspace\n").expect("write");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves())
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::starts_with("error: ").and(predicate::str::contains("Cargo.toml")));
}

#[test]
fn the_top_level_repo_is_the_fallback_for_the_own_flag() {
    let dir = repo("top-repo", "other-line");
    cli()
        .arg("--repo")
        .arg(&dir)
        .args(["wave", "check", "--waves"])
        .arg(waves())
        .assert()
        .code(1)
        .stdout(predicate::str::contains("W02 fail Cargo.toml:5"));
}

#[test]
fn nested_manifests_get_their_own_paths_and_the_walk_skips_target() {
    let dir = repo("nested", "clean");
    let member = dir.join("crates/a");
    fs::create_dir_all(&member).expect("dir");
    fs::write(
        member.join("Cargo.toml"),
        "[package]\nname = \"pennant\"\nversion = \"0.7.0\"\n[dependencies]\nrgb = \"0.7\"\n",
    )
    .expect("write");
    let skipped = dir.join("target/x");
    fs::create_dir_all(&skipped).expect("dir");
    fs::write(
        skipped.join("Cargo.toml"),
        "[dependencies]\nrgb = \"0.7\"\n",
    )
    .expect("write");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves())
        .assert()
        .code(1)
        .stdout(
            "wave check: clean against 2026-12\n\
             \x20 W02 fail crates/a/Cargo.toml:5: rgb = \"0.7\", wave has \"0.8\": another semver line\n\
             \x20 W03 fail crates/a/Cargo.toml: pennant is version 0.7.0, wave has \"0.9\"\n\
             \x20 2 failed, 0 warnings\n",
        );
}

// -- canary, with a fake `cargo` on PATH ------------------------------------------------------

/// Logs `cwd|args` per start; `metadata` prints FAKE_CARGO_METADATA; `generate-lockfile` copies
/// FAKE_CARGO_LOCK next to the manifest. FAKE_CARGO_EXIT / FAKE_CARGO_META_EXIT make them fail.
/// From the second `metadata` start on (the final one, run with `--patch`), FAKE_CARGO_METADATA_FINAL
/// is printed instead when set, and FAKE_CARGO_FINAL_META_EXIT makes it fail.
const FAKE_CARGO: &str = "#!/bin/sh
echo \"$(pwd -P)|$*\" >> \"$FAKE_CARGO_LOG\"
sub=$1
manifest=
while [ $# -gt 0 ]; do
  [ \"$1\" = --manifest-path ] && manifest=$2
  shift
done
case \"$sub\" in
  metadata)
    calls=$(grep -c '|metadata ' \"$FAKE_CARGO_LOG\")
    if [ \"$calls\" -ge 2 ]; then
      [ -n \"$FAKE_CARGO_FINAL_META_EXIT\" ] && { echo 'final metadata boom' >&2; exit \"$FAKE_CARGO_FINAL_META_EXIT\"; }
      [ -n \"$FAKE_CARGO_METADATA_FINAL\" ] && { cat \"$FAKE_CARGO_METADATA_FINAL\"; exit 0; }
    fi
    [ -n \"$FAKE_CARGO_META_EXIT\" ] && { echo 'metadata boom' >&2; exit \"$FAKE_CARGO_META_EXIT\"; }
    cat \"$FAKE_CARGO_METADATA\"
    ;;
  generate-lockfile)
    [ -n \"$FAKE_CARGO_EXIT\" ] && { echo \"${FAKE_CARGO_ERR:-error: no matching package named pennant}\" >&2; exit \"$FAKE_CARGO_EXIT\"; }
    cp \"$FAKE_CARGO_LOCK\" \"$(dirname \"$manifest\")/Cargo.lock\"
    ;;
esac
";

struct Canary {
    root: PathBuf,
    keep: PathBuf,
    log: PathBuf,
}

impl Canary {
    fn new(label: &str) -> Canary {
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("wave-canary")
            .join(label);
        let _ = fs::remove_dir_all(&root);
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("bin dir");
        let fake = bin.join("cargo");
        fs::write(&fake, FAKE_CARGO).expect("write fake");
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).expect("chmod");
        Canary {
            keep: root.join("scratch"),
            log: root.join("cargo.log"),
            root,
        }
    }

    fn lock(&self, name: &str) -> PathBuf {
        fixtures().join("canary").join(name)
    }

    /// `wave canary --keep <scratch>` with the fake cargo copying `lock`.
    fn cmd(&self, lock: &str, extra: &[&str]) -> Command {
        let mut c = self.bare(lock, &[]);
        c.arg("--keep").arg(&self.keep).args(extra);
        c
    }

    /// The same without `--keep`, for tests that pass their own.
    fn bare(&self, lock: &str, extra: &[&str]) -> Command {
        let mut c = cli();
        c.args(["wave", "canary", "--waves"])
            .arg(waves())
            .args(extra)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .env("FAKE_CARGO_LOG", &self.log)
            .env("FAKE_CARGO_LOCK", self.lock(lock))
            .env("FAKE_CARGO_METADATA", self.lock("metadata.json"))
            .env_remove("FAKE_CARGO_EXIT")
            .env_remove("FAKE_CARGO_META_EXIT");
        c
    }

    fn log(&self) -> Vec<String> {
        fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// A JSON file for the final `cargo metadata`: one path package per `(name, version, manifest)`.
    fn final_metadata(&self, label: &str, packages: &[(&str, &str, &str)]) -> PathBuf {
        let list: Vec<String> = packages
            .iter()
            .map(|(name, version, manifest)| {
                format!(
                    "{{\"name\": \"{name}\", \"version\": \"{version}\", \"source\": null, \"manifest_path\": \"{manifest}\"}}"
                )
            })
            .collect();
        let file = self.root.join(format!("final-{label}.json"));
        fs::write(&file, format!("{{\"packages\": [{}]}}", list.join(","))).expect("metadata");
        file
    }

    /// Final metadata that says every `(name, version, checkout dir)` was taken from its checkout.
    fn metadata_for_checkouts(&self, label: &str, checkouts: &[(&str, &str, &str)]) -> PathBuf {
        let packages: Vec<(&str, &str, String)> = checkouts
            .iter()
            .map(|(n, v, dir)| (*n, *v, format!("{dir}/Cargo.toml")))
            .collect();
        let refs: Vec<(&str, &str, &str)> = packages
            .iter()
            .map(|(n, v, m)| (*n, *v, m.as_str()))
            .collect();
        self.final_metadata(label, &refs)
    }

    fn title(&self) -> String {
        format!(
            "wave canary: 2026-12, 2 family crates, lockfile in {}",
            self.keep.display()
        )
    }
}

#[test]
fn a_family_on_the_wave_passes_and_cargo_runs_in_the_scratch_directory() {
    let rig = Canary::new("ok");
    rig.cmd("ok.lock", &[])
        .assert()
        .success()
        .stdout(format!("{}\n  0 failed, 0 warnings\n", rig.title()))
        .stderr("");
    let scratch = fs::canonicalize(&rig.keep).expect("scratch exists");
    let manifest = scratch.join("Cargo.toml");
    assert_eq!(
        rig.log(),
        [
            format!(
                "{}|generate-lockfile --manifest-path {}",
                scratch.display(),
                manifest.display()
            ),
            format!(
                "{}|metadata --format-version 1 --manifest-path {}",
                scratch.display(),
                manifest.display()
            ),
            format!(
                "{}|generate-lockfile --manifest-path {}",
                scratch.display(),
                manifest.display()
            ),
        ]
    );
    assert_eq!(
        fs::read_to_string(rig.keep.join("src/lib.rs")).expect("lib.rs"),
        ""
    );
}

#[test]
fn a_duplicated_family_crate_names_the_crate_that_asked_for_the_stray_copy() {
    let rig = Canary::new("duplicate");
    rig.cmd("duplicate.lock", &[]).assert().code(1).stdout(format!(
        "{}\n  W13 fail pennant: 2 copies: 0.8.1, 0.9.3; off the wave: 0.8.1 (required by old 1.0.0)\n  1 failed, 0 warnings\n",
        rig.title()
    ));
}

#[test]
fn a_single_off_wave_copy_names_no_requirer() {
    // A lockfile writes `"rgb"`, without a version, for a crate locked once (the prototype's gap).
    let rig = Canary::new("off-wave");
    rig.cmd("off-wave.lock", &[])
        .assert()
        .code(1)
        .stdout(format!(
            "{}\n  W13 fail rgb: resolved 0.7.5, wave has \"0.8\"\n  1 failed, 0 warnings\n",
            rig.title()
        ));
}

#[test]
fn a_family_crate_missing_from_the_graph_fails() {
    let rig = Canary::new("missing");
    rig.cmd("missing.lock", &[])
        .assert()
        .code(1)
        .stdout(format!(
            "{}\n  W13 fail stoker: not in the resolved graph\n  1 failed, 0 warnings\n",
            rig.title()
        ));
}

#[test]
fn a_family_that_does_not_resolve_stops_after_the_first_cargo_call() {
    let rig = Canary::new("no-resolve");
    rig.cmd("ok.lock", &[])
        .env("FAKE_CARGO_EXIT", "101")
        .assert()
        .code(1)
        .stdout(
            "wave canary: 2026-12\n  W13 fail wave-canary: the family does not resolve at all:\n\
             \x20   error: no matching package named pennant\n  1 failed, 0 warnings\n",
        );
    assert_eq!(rig.log().len(), 1);
}

#[test]
fn a_failing_cargo_metadata_is_a_finding() {
    let rig = Canary::new("meta-fails");
    rig.cmd("ok.lock", &[])
        .env("FAKE_CARGO_META_EXIT", "1")
        .assert()
        .code(1)
        .stdout(
            "wave canary: 2026-12\n  W13 fail wave-canary: cargo metadata failed:\n    metadata boom\n  1 failed, 0 warnings\n",
        );
    assert_eq!(rig.log().len(), 2);
}

#[test]
fn the_second_manifest_carries_the_features_and_the_patches() {
    let rig = Canary::new("manifest");
    let checkout = rig.root.join("pennant checkout");
    fs::create_dir_all(&checkout).expect("checkout");
    fs::write(checkout.join("Cargo.toml"), "").expect("manifest");
    let canonical = fs::canonicalize(&checkout).expect("canonical");
    let metadata = rig.metadata_for_checkouts(
        "manifest",
        &[("pennant", "0.9.4", canonical.to_str().expect("utf8"))],
    );
    let patch = format!("pennant={}", checkout.display());
    rig.cmd("patch-used.lock", &["--patch", &patch])
        .env("FAKE_CARGO_METADATA_FINAL", &metadata)
        .assert()
        .success();
    let want = format!(
        "[package]\nname = \"wave-canary\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n\
         [dependencies]\npennant = {{ version = \"*\", features = [\"alloc\", \"default\", \"std\"] }}\n\
         stoker = {{ version = \"*\", features = [\"serde\"] }}\n\n\
         [patch.crates-io]\npennant = {{ path = \"{}\" }}\n\n[workspace]\n",
        fs::canonicalize(&checkout).expect("canonical").display()
    );
    assert_eq!(
        fs::read_to_string(rig.keep.join("Cargo.toml")).expect("manifest"),
        want
    );
}

/// A checkout directory for `--patch CRATE=<dir>`, as its canonical path.
fn checkout(rig: &Canary, name: &str) -> String {
    let dir = rig.root.join(name);
    fs::create_dir_all(&dir).expect("checkout");
    fs::write(dir.join("Cargo.toml"), "").expect("manifest");
    fs::canonicalize(&dir)
        .expect("canonical")
        .display()
        .to_string()
}

#[test]
fn a_pre_release_patch_that_cargo_skips_fails_naming_the_crate_and_the_path() {
    let rig = Canary::new("patch-unused");
    let dir = checkout(&rig, "pennant-rc");
    rig.cmd("patch-unused.lock", &["--patch", &format!("pennant={dir}")])
        .assert()
        .code(1)
        .stdout(format!(
            "{}\n  W13 fail pennant: --patch {dir} was not used: cargo resolved 0.9.3 from the registry, \
             not the checkout (0.9.4-rc.1); the scratch requirement \"*\" does not select a pre-release, \
             so a pre-release checkout cannot be canaried\n  1 failed, 0 warnings\n",
            rig.title()
        ));
}

#[test]
fn a_patch_that_cargo_uses_passes() {
    let rig = Canary::new("patch-used");
    let dir = checkout(&rig, "pennant-new");
    let metadata = rig.metadata_for_checkouts("used", &[("pennant", "0.9.4", &dir)]);
    rig.cmd("patch-used.lock", &["--patch", &format!("pennant={dir}")])
        .env("FAKE_CARGO_METADATA_FINAL", &metadata)
        .assert()
        .success()
        .stdout(format!("{}\n  0 failed, 0 warnings\n", rig.title()));
    // With `--patch` a fourth call judges exactly the lockfile just written.
    let log = rig.log();
    assert_eq!(log.len(), 4, "{log:?}");
    let scratch = fs::canonicalize(&rig.keep).expect("scratch");
    assert_eq!(
        log[3],
        format!(
            "{}|metadata --format-version 1 --locked --manifest-path {}",
            scratch.display(),
            scratch.join("Cargo.toml").display()
        )
    );
}

#[test]
fn a_patch_resolved_from_another_checkout_fails_naming_both_directories() {
    let rig = Canary::new("patch-elsewhere");
    let dir = checkout(&rig, "pennant-one");
    let other = checkout(&rig, "pennant-two");
    let metadata = rig.metadata_for_checkouts("elsewhere", &[("pennant", "0.9.5", &other)]);
    rig.cmd("patch-used.lock", &["--patch", &format!("pennant={dir}")])
        .env("FAKE_CARGO_METADATA_FINAL", &metadata)
        .assert()
        .code(1)
        .stdout(format!(
            "{}\n  W13 fail pennant: --patch {dir} was not used: cargo resolved pennant 0.9.5 from {other}, not the checkout\n  1 failed, 0 warnings\n",
            rig.title()
        ));
}

#[test]
fn a_patch_missing_from_the_final_metadata_fails() {
    let rig = Canary::new("patch-no-path-package");
    let dir = checkout(&rig, "pennant-one");
    let metadata = rig.final_metadata("none", &[]);
    rig.cmd("patch-used.lock", &["--patch", &format!("pennant={dir}")])
        .env("FAKE_CARGO_METADATA_FINAL", &metadata)
        .assert()
        .code(1)
        .stdout(format!(
            "{}\n  W13 fail pennant: --patch {dir} was not used: cargo metadata lists no path package pennant\n  1 failed, 0 warnings\n",
            rig.title()
        ));
}

#[test]
fn a_failing_final_metadata_call_is_a_finding_and_bad_json_is_an_error() {
    let rig = Canary::new("patch-final-fails");
    let dir = checkout(&rig, "pennant-one");
    let patch = format!("pennant={dir}");
    rig.cmd("patch-used.lock", &["--patch", &patch])
        .env("FAKE_CARGO_FINAL_META_EXIT", "1")
        .assert()
        .code(1)
        .stdout(
            "wave canary: 2026-12\n  W13 fail wave-canary: cargo metadata failed:\n    final metadata boom\n  1 failed, 0 warnings\n",
        );
    assert_eq!(rig.log().len(), 4);

    let bad = rig.root.join("bad.json");
    fs::write(&bad, "{").expect("json");
    let rig = Canary::new("patch-final-bad-json");
    let dir = checkout(&rig, "pennant-one");
    rig.cmd("patch-used.lock", &["--patch", &format!("pennant={dir}")])
        .env("FAKE_CARGO_METADATA_FINAL", &bad)
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::starts_with(
            "error: cannot parse `cargo metadata` output",
        ));
}

#[test]
fn a_family_crate_from_a_git_source_without_a_patch_fails() {
    let rig = Canary::new("unpatched-git");
    rig.cmd("git-family.lock", &[])
        .assert()
        .code(1)
        .stdout(format!(
            "{}\n  W13 fail pennant: resolved from git+https://example.org/pennant?branch=main#0123456789abcdef, not the registry\n  1 failed, 0 warnings\n",
            rig.title()
        ));
}

#[test]
fn a_family_crate_from_a_path_without_a_patch_fails() {
    // patch-used.lock has pennant as a path package; nothing asks for it.
    let rig = Canary::new("unpatched-local");
    rig.cmd("patch-used.lock", &[])
        .assert()
        .code(1)
        .stdout(format!(
            "{}\n  W13 fail pennant: resolved from a local path, not the registry; pass --patch pennant=PATH if that is intended\n  1 failed, 0 warnings\n",
            rig.title()
        ));
    assert_eq!(rig.log().len(), 3, "no fourth call without --patch");
}

#[test]
fn of_two_patches_only_the_skipped_one_is_named() {
    let rig = Canary::new("patch-two");
    let pen = checkout(&rig, "pennant-new");
    let sto = checkout(&rig, "stoker-new");
    // patch-used.lock locks pennant from a path and stoker from the registry.
    let metadata = rig.metadata_for_checkouts("two", &[("pennant", "0.9.4", &pen)]);
    rig.cmd(
        "patch-used.lock",
        &[
            "--patch",
            &format!("pennant={pen}"),
            "--patch",
            &format!("stoker={sto}"),
        ],
    )
    .env("FAKE_CARGO_METADATA_FINAL", &metadata)
    .assert()
    .code(1)
    .stdout(format!(
        "{}\n  W13 fail stoker: --patch {sto} was not used: cargo resolved 0.4.1 from the registry, not the checkout\n  1 failed, 0 warnings\n",
        rig.title()
    ));
}

#[test]
fn the_same_patch_crate_twice_is_refused_before_anything_is_written() {
    let rig = Canary::new("patch-twice");
    rig.cmd(
        "ok.lock",
        &["--patch", "pennant=/a", "--patch", "pennant=/b"],
    )
    .assert()
    .code(2)
    .stdout("")
    .stderr("error: --patch pennant is given twice\n");
    assert!(rig.log().is_empty(), "no cargo before the error");
    assert!(!rig.keep.exists(), "nothing written");
}

#[test]
fn a_patch_without_an_equals_sign_is_a_usage_error() {
    let rig = Canary::new("bad-patch");
    rig.cmd("ok.lock", &["--patch", "x"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("CRATE=PATH"));
    assert!(rig.log().is_empty(), "no cargo before the usage error");
}

#[test]
fn an_unknown_wave_is_a_runtime_error() {
    let rig = Canary::new("unknown-wave");
    rig.cmd("ok.lock", &["--wave", "2099-01"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(format!(
            "error: wave '2099-01' has no file in {}\n",
            waves().display()
        ));
}

#[test]
fn cargo_not_on_the_path_is_a_runtime_error() {
    let rig = Canary::new("no-cargo");
    let empty = rig.root.join("empty");
    fs::create_dir_all(&empty).expect("dir");
    rig.cmd("ok.lock", &[])
        .env("PATH", &empty)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("failed to run cargo"));
}

#[test]
fn without_keep_the_scratch_directory_is_temporary_but_kept_and_named() {
    let rig = Canary::new("tmpdir");
    let tmp = rig.root.join("tmp");
    fs::create_dir_all(&tmp).expect("dir");
    let mut c = cli();
    let out = c
        .args(["wave", "canary", "--waves"])
        .arg(waves())
        .env("TMPDIR", &tmp)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", rig.root.join("bin").display()),
        )
        .env("FAKE_CARGO_LOG", &rig.log)
        .env("FAKE_CARGO_LOCK", rig.lock("ok.lock"))
        .env("FAKE_CARGO_METADATA", rig.lock("metadata.json"))
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    let dirs: Vec<_> = fs::read_dir(&tmp).expect("tmp").flatten().collect();
    assert_eq!(dirs.len(), 1, "{stdout}");
    let dir = dirs[0].path();
    assert!(
        dir.file_name()
            .expect("name")
            .to_string_lossy()
            .starts_with("wave-canary-")
    );
    assert!(
        stdout.contains(&format!("lockfile in {}", dir.display())),
        "{stdout}"
    );
    assert!(dir.join("Cargo.lock").is_file());
}

#[test]
fn a_foreign_keep_directory_is_refused_and_an_earlier_scratch_crate_is_reused() {
    let rig = Canary::new("keep-guard");
    fs::create_dir_all(rig.keep.join("src")).expect("dir");
    let files = [
        ("Cargo.toml", "[package]\nname = \"mine\"\n"),
        ("Cargo.lock", "# mine\n"),
        ("src/lib.rs", "pub fn mine() {}\n"),
    ];
    for (name, text) in files {
        fs::write(rig.keep.join(name), text).expect("write");
    }
    rig.cmd("ok.lock", &[]).assert().code(1).stdout("").stderr(
        predicate::str::starts_with("error: --keep ")
            .and(predicate::str::contains("refusing to overwrite")),
    );
    for (name, text) in files {
        assert_eq!(
            fs::read_to_string(rig.keep.join(name)).expect("read"),
            text,
            "{name}"
        );
    }
    assert!(rig.log().is_empty(), "cargo must not start");

    // A directory that is empty, then the scratch crate the first run left, are both fine.
    let fresh = Canary::new("keep-reuse");
    fs::create_dir_all(&fresh.keep).expect("dir");
    fresh.cmd("ok.lock", &[]).assert().success();
    fresh.cmd("ok.lock", &[]).assert().success();
    assert_eq!(fresh.log().len(), 6);
}

#[test]
fn a_patch_crate_name_outside_the_cargo_alphabet_is_a_usage_error() {
    let rig = Canary::new("bad-patch-name");
    for bad in ["a b=/x", "x/y=/z", "x\"=/z", "=/z", "x="] {
        rig.cmd("ok.lock", &["--patch", bad]).assert().code(2);
    }
    // A valid name parses; ok.lock does not use it, so the run ends on the unused-patch finding.
    rig.cmd("ok.lock", &["--patch", "my_crate-2=/z"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains(
            "my_crate-2: --patch /z was not used",
        ));
}

#[test]
fn a_scratch_directory_left_by_a_runtime_error_is_named() {
    let rig = Canary::new("named-scratch");
    let tmp = rig.root.join("tmp");
    let empty = rig.root.join("empty");
    fs::create_dir_all(&tmp).expect("dir");
    fs::create_dir_all(&empty).expect("dir");
    let out = cli()
        .args(["wave", "canary", "--waves"])
        .arg(waves())
        .env("TMPDIR", &tmp)
        .env("PATH", &empty)
        .assert()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).expect("utf8");
    let dir = fs::read_dir(&tmp)
        .expect("tmp")
        .flatten()
        .next()
        .expect("scratch")
        .path();
    assert!(
        stderr.contains(&format!("scratch directory {} was kept", dir.display())),
        "{stderr}"
    );
    assert!(stderr.contains("failed to run cargo"), "{stderr}");
}

#[test]
fn only_the_wave_in_use_has_its_requirements_validated() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave/lazy-waves");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    fs::copy(waves().join("2026-11.toml"), dir.join("2026-11.toml")).expect("copy");
    fs::write(
        dir.join("2026-12.toml"),
        "[wave]\nname = \"2026-12\"\nstatus = \"draft\"\n[stack]\nx = \"~1\"\n",
    )
    .expect("write");
    let run = |label: &str, extra: &[&str]| {
        let mut c = cli();
        c.args(["wave", "check", "--repo"])
            .arg(repo(label, "behind"))
            .arg("--waves")
            .arg(&dir)
            .args(extra);
        c
    };
    run("lazy-a", &[])
        .assert()
        .success()
        .stdout("wave check: behind against 2026-11\n  0 failed, 0 warnings\n");
    run("lazy-b", &["--wave", "2026-12"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(
            predicate::str::contains("2026-12.toml").and(predicate::str::contains(
                "unsupported requirement x = \"~1\"",
            )),
        );
}

#[test]
fn a_sub_manifest_that_is_not_utf8_is_a_finding_and_the_run_goes_on() {
    let dir = repo("not-utf8", "clean");
    fs::create_dir_all(dir.join("crates/a")).expect("dir");
    fs::write(dir.join("crates/a/Cargo.toml"), [0xff, 0xfe, b'x']).expect("write");
    fs::create_dir_all(dir.join("crates/b")).expect("dir");
    fs::write(
        dir.join("crates/b/Cargo.toml"),
        "[dependencies]\nrgb = \"0.7\"\n",
    )
    .expect("write");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves())
        .assert()
        .code(1)
        .stdout(
            "wave check: clean against 2026-12\n\
             \x20 W02 fail crates/a/Cargo.toml: unreadable manifest: not UTF-8\n\
             \x20 W02 fail crates/b/Cargo.toml:2: rgb = \"0.7\", wave has \"0.8\": another semver line\n\
             \x20 2 failed, 0 warnings\n",
        );
    // The root manifest and a lockfile stay runtime errors.
    fs::write(dir.join("crates/a/Cargo.toml"), "").expect("write");
    fs::write(dir.join("Cargo.lock"), [0xff]).expect("write");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves())
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::starts_with("error: cannot read "));
}

#[test]
fn file_content_cannot_start_a_line_of_its_own() {
    let dir = repo("injection", "clean");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace.metadata.rustyfarian]\nwave = \"2026-12\"\n[dependencies]\nrgb = \"0.7\\n::stop-commands::x\"\n",
    )
    .expect("write");
    let line = "  W02 fail Cargo.toml:4: rgb = \"0.7?::stop-commands::x\": use a caret or an exact requirement (wave: \"0.8\")";
    let run = |gha: Option<&str>| {
        let mut c = cli();
        c.args(["wave", "check", "--repo"])
            .arg(&dir)
            .arg("--waves")
            .arg(waves());
        if let Some(v) = gha {
            c.env("GITHUB_ACTIONS", v);
        }
        let out = c.assert().code(1);
        String::from_utf8(out.get_output().stdout.clone()).expect("utf8")
    };
    assert_eq!(
        run(None),
        format!("wave check: clean against 2026-12\n{line}\n  1 failed, 0 warnings\n")
    );
    let annotated = run(Some("true"));
    assert_eq!(annotated.lines().count(), 4, "{annotated}");
    assert!(
        annotated.lines().all(|l| !l.starts_with("::stop")),
        "{annotated}"
    );
    assert!(
        annotated.contains(
            "::error file=Cargo.toml,line=4,title=wave W02::rgb = \"0.7?::stop-commands::x\""
        ),
        "{annotated}"
    );
}

#[test]
fn an_exact_requirement_without_a_full_version_is_no_pin() {
    // The prototype accepts `=0.8` (and reports W04); Cargo reads it as any 0.8.x.
    check("partial-exact", "partial-exact", &[])
        .assert()
        .code(1)
        .stdout(
            "wave check: partial-exact against 2026-12\n\
             \x20 W02 fail Cargo.toml:5: rgb = \"=0.8\": an exact requirement needs a full version, such as \"=1.2.2\" (wave: \"0.8\")\n\
             \x20 1 failed, 0 warnings\n",
        );
    // In the wave in use it is an unsupported requirement: exit 2.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave/partial-exact-waves");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    fs::write(
        dir.join("2026-12.toml"),
        "[wave]\nname = \"2026-12\"\n[stack]\nrgb = \"=0.8\"\n",
    )
    .expect("write");
    let mut c = cli();
    c.args(["wave", "check", "--repo"])
        .arg(repo("partial-exact-wave", "clean"))
        .arg("--waves")
        .arg(&dir)
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "unsupported requirement rgb = \"=0.8\"",
        ));
}

/// A stand-in for somebody's crate, which `--keep` must never overwrite.
fn foreign_crate(dir: &Path) -> [(&'static str, &'static str); 3] {
    fs::create_dir_all(dir.join("src")).expect("dir");
    let files = [
        ("Cargo.toml", "[package]\nname = \"mine\"\n"),
        ("Cargo.lock", "# mine\n"),
        ("src/lib.rs", "pub fn mine() {}\n"),
    ];
    for (name, text) in files {
        fs::write(dir.join(name), text).expect("write");
    }
    files
}

fn untouched(dir: &Path, files: [(&str, &str); 3]) {
    for (name, text) in files {
        assert_eq!(
            fs::read_to_string(dir.join(name)).expect("read"),
            text,
            "{name}"
        );
    }
}

#[test]
fn keep_cannot_be_empty_a_file_or_a_symlink_to_a_foreign_crate() {
    let rig = Canary::new("keep-bypass");
    let crate_dir = rig.root.join("crate");
    let files = foreign_crate(&crate_dir);
    // `--keep ""` would have meant the current directory.
    rig.bare("ok.lock", &["--keep", ""])
        .current_dir(&crate_dir)
        .assert()
        .code(2);
    untouched(&crate_dir, files);
    // An existing file.
    rig.bare("ok.lock", &["--keep"])
        .arg(crate_dir.join("Cargo.lock"))
        .assert()
        .code(1)
        .stderr(predicate::str::contains("is not a directory"));
    untouched(&crate_dir, files);
    // A symlink to the crate: the resolved directory is judged.
    let link = rig.root.join("link");
    std::os::unix::fs::symlink(&crate_dir, &link).expect("symlink");
    let mut c = rig.bare("ok.lock", &["--keep"]);
    c.arg(&link);
    c.assert()
        .code(1)
        .stderr(predicate::str::contains("refusing to overwrite"));
    untouched(&crate_dir, files);
    assert!(rig.log().is_empty(), "cargo must not start");
}

#[test]
fn cargo_stderr_cannot_forge_a_finding_or_a_workflow_command() {
    let rig = Canary::new("forged-stderr");
    let out = rig
        .cmd("ok.lock", &[])
        .env("FAKE_CARGO_EXIT", "101")
        .env("FAKE_CARGO_ERR", "boom\n::error::x")
        .env("GITHUB_ACTIONS", "true")
        .assert()
        .code(1);
    let stdout = String::from_utf8(out.get_output().stdout.clone()).expect("utf8");
    assert_eq!(
        stdout,
        "wave canary: 2026-12\n  W13 fail wave-canary: the family does not resolve at all:\n    boom\n    ::error::x\n\
         ::error file=wave-canary,title=wave W13::the family does not resolve at all:\n  1 failed, 0 warnings\n"
    );
    assert!(stdout.lines().all(|l| !l.starts_with("::error::x")));
    assert_eq!(
        stdout.lines().filter(|l| l.starts_with("::error ")).count(),
        1
    );
}

#[test]
fn a_root_manifest_that_is_not_utf8_is_a_runtime_error() {
    let dir = repo("root-not-utf8", "clean");
    fs::write(dir.join("Cargo.toml"), [0xff, 0xfe]).expect("write");
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves())
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::starts_with("error: cannot read "));
}

#[test]
fn canary_with_an_unsupported_requirement_in_the_wave_in_use_exits_2() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wave/canary-bad-wave");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("dir");
    fs::write(
        dir.join("2026-12.toml"),
        "[wave]\nname = \"2026-12\"\n[family]\npennant = \">=0.9\"\n",
    )
    .expect("write");
    cli()
        .args(["wave", "canary", "--waves"])
        .arg(&dir)
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicate::str::contains(
            "unsupported requirement pennant = \">=0.9\"",
        ));
}

#[test]
fn the_git_path_lists_only_tracked_files() {
    let dir = repo("git-path", "other-line");
    // Untracked, so only the directory walk would see it.
    let extra = dir.join("extra");
    fs::create_dir_all(&extra).expect("dir");
    fs::write(extra.join("Cargo.toml"), "[dependencies]\nrgb = \"0.6\"\n").expect("write");
    let git = |args: &[&str]| {
        let status = Std::new("git")
            .arg("-C")
            .arg(&dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "Cargo.toml"]);
    cli()
        .args(["wave", "check", "--repo"])
        .arg(&dir)
        .arg("--waves")
        .arg(waves())
        .assert()
        .code(1)
        .stdout(
            "wave check: other-line against 2026-12\n\
             \x20 W02 fail Cargo.toml:5: rgb = \"0.7\", wave has \"0.8\": another semver line\n\
             \x20 1 failed, 0 warnings\n",
        );
}

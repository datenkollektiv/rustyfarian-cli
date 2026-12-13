//! `wave check` and `wave canary`: the process and file half of the wave gate (ADR-012). The rules are in
//! `rustyfarian_cli::wave`; this module lists the repo's files, reads them and prints the report.
//!
//! `git ls-files` is the one subprocess of `check`; `canary` also runs cargo. Findings go to stdout; exit 1 means a failing finding or
//! a runtime error, exit 2 a missing or unusable wave file (as `list` does for a bad definition).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{ExitCode, Output};

use anyhow::Context;
use rustyfarian_cli::paths;
use rustyfarian_cli::wave::canary::{
    PatchProof, SCRATCH_NAME, family_features, is_scratch_manifest, judge_lock, local_packages,
    scratch_manifest,
};
use rustyfarian_cli::wave::manifest::{check_manifest, root_info};
use rustyfarian_cli::wave::{Finding, Report, Wave, Waves, load_waves, lock::check_lock, pins};

use crate::cli::{WaveCanaryArgs, WaveCheckArgs};
use crate::proc;

const EXIT_FINDINGS: u8 = 1;
const EXIT_CONFIG: u8 = 2;
const ENV_CI: &str = "RUSTYFARIAN_CI";
/// Directories the fallback walk does not enter; `git ls-files` needs no such list.
const SKIP_DIRS: [&str; 6] = ["target", "tmp", "vendor", "node_modules", ".git", ".claude"];

pub fn check(args: WaveCheckArgs, top_repo: Option<PathBuf>) -> anyhow::Result<ExitCode> {
    let repo_arg = args.repo.or(top_repo).unwrap_or_else(|| PathBuf::from("."));
    let repo = paths::resolve(&repo_arg).context("cannot determine the current directory")?;
    let repo_name = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !repo.is_dir() {
        eprintln!("error: --repo {} is not a directory", repo.display());
        return Ok(ExitCode::from(EXIT_CONFIG));
    }

    let (dir, waves) = match open_waves(args.waves) {
        Ok(opened) => opened,
        Err(code) => return Ok(code),
    };

    let root = repo.join("Cargo.toml");
    let info = if root.is_file() {
        let text = std::fs::read_to_string(&root)
            .with_context(|| format!("cannot read {}", root.display()))?;
        root_info(&text).map_err(|e| anyhow::anyhow!("{}: {e}", root.display()))?
    } else {
        Default::default()
    };

    let mut report = Report::default();
    let early_title = format!("wave check: {repo_name}");
    let wave_flag = args.wave.filter(|w| !w.is_empty());
    let undeclared =
        "no `[workspace.metadata.rustyfarian] wave = \"<name>\"` in the root Cargo.toml";
    let name = match (wave_flag, info.declared) {
        (Some(flag), Some(_)) | (None, Some(flag)) => flag,
        (Some(flag), None) => {
            let text = format!("{undeclared}; checked against --wave {flag}");
            report.push(Finding::warn("W01", "Cargo.toml", text));
            flag
        }
        (None, None) => {
            report.push(Finding::fail("W01", "Cargo.toml", undeclared));
            return emit(&report, &early_title);
        }
    };
    let Some(wave) = waves.get(&name) else {
        let text = format!("wave '{name}' has no file in {}", dir.display());
        report.push(Finding::fail("W01", "Cargo.toml", text));
        return emit(&report, &early_title);
    };
    if let Err(e) = wave.validate() {
        eprintln!("error: {e}");
        return Ok(ExitCode::from(EXIT_CONFIG));
    }
    let current = waves.current().unwrap_or_default();
    if args.release && wave.is_draft() {
        let text = format!("wave {name} is a draft; nothing releases on a draft");
        report.push(Finding::fail("W11", "Cargo.toml", text));
    } else if name != current {
        let text = format!("on wave {name}, current is {current}");
        report.push(if args.release {
            Finding::fail("W11", "Cargo.toml", text)
        } else {
            Finding::warn("W11", "Cargo.toml", text)
        });
    }

    let files = repo_files(&repo).with_context(|| format!("cannot read {}", repo.display()))?;
    for rel in &files {
        let shown = display_path(rel);
        let file_name = rel.file_name().and_then(|n| n.to_str());
        if file_name == Some("Cargo.toml") {
            let path = repo.join(rel);
            let bytes =
                std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
            match String::from_utf8(bytes) {
                Ok(text) => report.extend(check_manifest(
                    &shown,
                    &text,
                    wave,
                    info.ws_version.as_deref(),
                )),
                // Like a sub-manifest that does not parse; the root was read (and failed) above.
                Err(_) if rel.components().count() > 1 => report.push(Finding::fail(
                    "W02",
                    &shown,
                    "unreadable manifest: not UTF-8",
                )),
                Err(_) => anyhow::bail!("{}: not UTF-8", path.display()),
            }
        } else if file_name == Some("Cargo.lock") {
            let text = read(&repo, rel)?;
            let found = check_lock(&shown, &text, &wave.one_copy)
                .map_err(|e| anyhow::anyhow!("{}: {e}", repo.join(rel).display()))?;
            report.extend(found);
        }
    }
    for rel in files.iter().filter(|r| pins::is_pin_file(r)) {
        let path = repo.join(rel);
        let bytes =
            std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        report.extend(pins::check_pins(
            rel,
            &String::from_utf8_lossy(&bytes),
            wave,
        ));
    }

    let gate = if args.release { " (release gate)" } else { "" };
    emit(&report, &format!("{early_title} against {name}{gate}"))
}

/// `wave canary`: resolve the latest published family together in a scratch crate and judge the
/// lockfile (W13). Two passes: the first finds the versions, the second turns on every feature of
/// every family crate, because a lockfile leaves out optional dependencies nobody enabled.
pub fn canary(args: WaveCanaryArgs) -> anyhow::Result<ExitCode> {
    // A usage error, so it comes before any wave file is read.
    let mut patches = BTreeMap::new();
    for (krate, path) in args.patch {
        let abs = paths::resolve(&path).context("cannot determine the current directory")?;
        // Two paths for one crate cannot both be patched in; the later one would silently win.
        if patches.insert(krate.clone(), abs).is_some() {
            eprintln!("error: --patch {krate} is given twice");
            return Ok(ExitCode::from(EXIT_CONFIG));
        }
    }

    let (dir, waves) = match open_waves(args.waves) {
        Ok(opened) => opened,
        Err(code) => return Ok(code),
    };
    let name = match args.wave.filter(|w| !w.is_empty()) {
        Some(name) => name,
        None => waves.current().unwrap_or_default().to_string(),
    };
    let wave = waves
        .get(&name)
        .with_context(|| format!("wave '{name}' has no file in {}", dir.display()))?;
    if let Err(e) = wave.validate() {
        eprintln!("error: {e}");
        return Ok(ExitCode::from(EXIT_CONFIG));
    }

    // The scratch directory is kept either way: the title names it, as the prototype's does.
    let (shown, temporary) = match args.keep {
        Some(keep) => {
            // The resolved path is the one written to (symlinks followed), so it is the one judged.
            let resolved =
                paths::resolve(&keep).context("cannot determine the current directory")?;
            refuse_foreign_dir(&resolved)?;
            (keep, false)
        }
        None => {
            let dir = tempfile::Builder::new()
                .prefix(&format!("{SCRATCH_NAME}-"))
                .tempdir()
                .context("cannot create a scratch directory")?
                .keep();
            (dir, true)
        }
    };
    resolve_family(wave, &name, &shown, &patches).map_err(|e| {
        if temporary {
            e.context(format!("scratch directory {} was kept", shown.display()))
        } else {
            e
        }
    })
}

/// `--keep DIR` may be new, empty, or an earlier scratch crate; anything else is not ours to
/// overwrite (`--keep .` in a crate would replace its `Cargo.toml` and delete its `Cargo.lock`).
fn refuse_foreign_dir(dir: &Path) -> anyhow::Result<()> {
    let metadata = match std::fs::metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", dir.display())),
    };
    anyhow::ensure!(
        metadata.is_dir(),
        "--keep {} is not a directory",
        dir.display()
    );
    let empty = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read {}", dir.display()))?
        .next()
        .is_none();
    let earlier = std::fs::read_to_string(dir.join("Cargo.toml"))
        .is_ok_and(|text| is_scratch_manifest(&text));
    anyhow::ensure!(
        empty || earlier,
        "--keep {} is not empty and is not an earlier {SCRATCH_NAME} scratch crate; refusing to overwrite it",
        dir.display()
    );
    Ok(())
}

/// Write the scratch crate to `shown`, resolve it twice with cargo and print the verdict.
fn resolve_family(
    wave: &Wave,
    name: &str,
    shown: &Path,
    patches: &BTreeMap<String, PathBuf>,
) -> anyhow::Result<ExitCode> {
    let scratch = paths::resolve(shown).context("cannot determine the current directory")?;
    std::fs::create_dir_all(scratch.join("src"))
        .with_context(|| format!("cannot create {}", scratch.display()))?;
    std::fs::write(scratch.join("src/lib.rs"), "")
        .with_context(|| format!("cannot write {}/src/lib.rs", scratch.display()))?;
    let manifest = scratch.join("Cargo.toml");
    let lock = scratch.join("Cargo.lock");

    let resolve = |features: &BTreeMap<String, Vec<String>>| -> anyhow::Result<Output> {
        let text = scratch_manifest(&wave.family, features, patches);
        std::fs::write(&manifest, text)
            .with_context(|| format!("cannot write {}", manifest.display()))?;
        match std::fs::remove_file(&lock) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("cannot remove {}", lock.display()));
            }
            _ => {}
        }
        cargo(&scratch, &["generate-lockfile"], &manifest)
    };
    let mut report = Report::default();
    let stopped = format!("wave canary: {name}");

    let mut run = resolve(&BTreeMap::new())?;
    if run.status.success() {
        let meta = cargo(&scratch, &["metadata", "--format-version", "1"], &manifest)?;
        if !meta.status.success() {
            let text = format!("cargo metadata failed:\n{}", stderr_of(&meta));
            report.push(Finding::fail_block("W13", SCRATCH_NAME, text));
            return emit(&report, &stopped);
        }
        let json = String::from_utf8_lossy(&meta.stdout);
        let features = family_features(&json, &wave.family).map_err(|e| anyhow::anyhow!(e))?;
        run = resolve(&features)?;
    }
    if !run.status.success() {
        let text = format!("the family does not resolve at all:\n{}", stderr_of(&run));
        report.push(Finding::fail_block("W13", SCRATCH_NAME, text));
        return emit(&report, &stopped);
    }

    let text = std::fs::read_to_string(&lock)
        .with_context(|| format!("cannot read {}", lock.display()))?;
    // With `--patch`, a fourth call: which package cargo took, not just that one is a path package.
    let local = if patches.is_empty() {
        None
    } else {
        let meta = cargo(
            &scratch,
            &["metadata", "--format-version", "1", "--locked"],
            &manifest,
        )?;
        if !meta.status.success() {
            let text = format!("cargo metadata failed:\n{}", stderr_of(&meta));
            report.push(Finding::fail_block("W13", SCRATCH_NAME, text));
            return emit(&report, &stopped);
        }
        let json = String::from_utf8_lossy(&meta.stdout);
        Some(local_packages(&json).map_err(|e| anyhow::anyhow!(e))?)
    };
    let canonicalize = |p: &Path| std::fs::canonicalize(p).map_err(|e| e.to_string());
    let proof = local.as_deref().map(|local| PatchProof {
        local,
        canonicalize: &canonicalize,
    });
    let found = judge_lock(&text, wave, patches, proof.as_ref())
        .map_err(|e| anyhow::anyhow!("{}: {e}", lock.display()))?;
    report.extend(found);
    let title = format!(
        "wave canary: {name}, {} family crates, lockfile in {}",
        wave.family.len(),
        shown.display()
    );
    emit(&report, &title)
}

/// Run `cargo <args> --manifest-path <manifest>` with the scratch directory as working directory,
/// so the calling repo's `.cargo/config.toml` and toolchain file do not reach the resolve (ADR-012).
/// Cargo still reads `$CARGO_HOME/config.toml` and every `.cargo/config.toml` above the scratch
/// directory, so a `--keep DIR` inside a repo gets that repo's.
fn cargo(scratch: &Path, args: &[&str], manifest: &Path) -> anyhow::Result<Output> {
    proc::command("cargo")
        .args(args)
        .arg("--manifest-path")
        .arg(manifest)
        .current_dir(scratch)
        .output()
        .context("failed to run cargo — is it installed and on PATH?")
}

fn stderr_of(run: &Output) -> String {
    String::from_utf8_lossy(&run.stderr).trim().to_string()
}

/// The waves directory and its waves; a missing or unusable one is printed and becomes exit 2.
fn open_waves(flag: Option<PathBuf>) -> Result<(PathBuf, Waves), ExitCode> {
    let Some(dir) = waves_dir(flag, std::env::var_os(ENV_CI)) else {
        eprintln!(
            "error: no waves directory: pass --waves DIR or set {ENV_CI} to a rustyfarian-ci checkout"
        );
        return Err(ExitCode::from(EXIT_CONFIG));
    };
    match load_waves(&dir) {
        Ok(waves) => Ok((dir, waves)),
        Err(e) => {
            eprintln!("error: {e}");
            Err(ExitCode::from(EXIT_CONFIG))
        }
    }
}

/// `--waves`, else `$RUSTYFARIAN_CI/conventions/waves`; an empty value counts as unset.
fn waves_dir(flag: Option<PathBuf>, env: Option<OsString>) -> Option<PathBuf> {
    flag.filter(|p| !p.as_os_str().is_empty()).or_else(|| {
        env.filter(|v| !v.is_empty())
            .map(|ci| Path::new(&ci).join("conventions").join("waves"))
    })
}

fn read(repo: &Path, rel: &Path) -> anyhow::Result<String> {
    let path = repo.join(rel);
    std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))
}

/// A path from the repo root with `/` separators, as findings show it.
fn display_path(rel: &Path) -> String {
    rel.components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Print the report; the exit code is 1 when a finding fails. A closed pipe is no failure.
fn emit(report: &Report, title: &str) -> anyhow::Result<ExitCode> {
    let annotate = std::env::var("GITHUB_ACTIONS").is_ok_and(|v| v == "true");
    let code = if report.failures() > 0 {
        ExitCode::from(EXIT_FINDINGS)
    } else {
        ExitCode::SUCCESS
    };
    match report.render(title, annotate, &mut io::stdout().lock()) {
        Ok(()) => Ok(code),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(code),
        Err(e) => Err(e).context("failed to write to stdout"),
    }
}

/// The repo's files, relative to `repo`: what git lists, else a walk. The walk is the fallback
/// when git fails or prints nothing (not a repo, nothing added yet); only paths that are files
/// are kept.
fn repo_files(repo: &Path) -> io::Result<Vec<PathBuf>> {
    let listed = proc::command("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-files", "-z"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            o.stdout
                .split(|b| *b == 0)
                .filter(|name| !name.is_empty())
                .map(|name| PathBuf::from(String::from_utf8_lossy(name).into_owned()))
                .collect::<Vec<_>>()
        })
        .filter(|names| !names.is_empty());
    match listed {
        Some(names) => Ok(names
            .into_iter()
            .filter(|n| repo.join(n).is_file())
            .collect()),
        None => walk(repo),
    }
}

/// Every file under `repo`. The root must be readable; an unreadable subdirectory is skipped.
fn walk(repo: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut dirs = vec![repo.to_path_buf()];
    let mut root = true;
    while let Some(dir) = dirs.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if root => return Err(e),
            Err(_) => continue,
        };
        root = false;
        for entry in entries.flatten() {
            if SKIP_DIRS.iter().any(|s| entry.file_name() == *s) {
                continue;
            }
            let path = entry.path();
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                dirs.push(path);
            } else if path.is_file()
                && let Ok(rel) = path.strip_prefix(repo)
            {
                files.push(rel.to_path_buf());
            }
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_waves_directory_is_the_flag_then_the_ci_checkout() {
        let some = |s: &str| Some(PathBuf::from(s));
        let env = |s: &str| Some(OsString::from(s));
        assert_eq!(waves_dir(some("w"), env("/ci")), some("w"));
        assert_eq!(waves_dir(None, env("/ci")), some("/ci/conventions/waves"));
        assert_eq!(
            waves_dir(some(""), env("/ci")),
            some("/ci/conventions/waves")
        );
        assert_eq!(waves_dir(None, env("")), None);
        assert_eq!(waves_dir(None, None), None);
    }

    #[test]
    fn the_walk_of_a_missing_root_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let e = walk(&dir.path().join("missing")).expect_err("no root");
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn the_walk_skips_the_listed_directories_and_keeps_hidden_ones() {
        let dir = tempfile::tempdir().expect("tempdir");
        for f in [
            "Cargo.toml",
            "a/Cargo.toml",
            ".github/workflows/rust.yml",
            "target/x/Cargo.toml",
            "a/tmp/Cargo.toml",
            "vendor/Cargo.toml",
            "node_modules/Cargo.toml",
            ".git/config",
            ".claude/x",
        ] {
            let path = dir.path().join(f);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, "").expect("write");
        }
        let names: Vec<_> = walk(dir.path())
            .expect("walk")
            .iter()
            .map(|p| display_path(p))
            .collect();
        assert_eq!(
            names,
            [".github/workflows/rust.yml", "Cargo.toml", "a/Cargo.toml"]
        );
    }
}

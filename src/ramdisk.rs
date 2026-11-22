//! `host ramdisk`: the shared build RAM disk at /Volumes/RustBuilds (macOS only).
//!
//! hdiutil, diskutil and lsof stay subprocesses; the prune scan is native Rust. The OS gate is
//! a runtime `cfg!`, so everything compiles and is unit-tested on Linux too. The prune core
//! takes the disk root and the "lock is held" check as parameters, so tests run it against a
//! temp directory and never touch a real volume.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{Context, bail};

use crate::proc;

const VOLUME_NAME: &str = "RustBuilds";
const VOLUME: &str = "/Volumes/RustBuilds";
const NAMESPACES: [&str; 3] = ["hal", "idf", "avr"];
const ENV_SIZE: &str = "RUSTBUILDS_RAMDISK_SIZE_GB";
const ENV_SIZE_LEGACY: &str = "RAMDISK_SIZE_GB";
const DEFAULT_SIZE_GIB: u64 = 6;
const BYTES_PER_GIB: u64 = 1 << 30;
const BYTES_PER_SECTOR: u64 = 512;
const SECS_PER_DAY: u64 = 86_400;
/// `find -maxdepth 3`: the tree root is depth 0.
const LOCK_MAX_DEPTH: usize = 3;
const LOCK_NAME: &str = ".cargo-lock";
/// Paths per lsof call, to stay far below the argument-size limit.
const LSOF_CHUNK: usize = 100;

fn require_macos_on(is_macos: bool) -> anyhow::Result<()> {
    if !is_macos {
        bail!(
            "ramdisk commands need macOS (hdiutil and diskutil are not available on this OS); \
             `host ramdisk mounted` still works and reports not mounted"
        );
    }
    Ok(())
}

fn require_macos() -> anyhow::Result<()> {
    require_macos_on(cfg!(target_os = "macos"))
}

/// A live mounted volume per `diskutil info`, never a bare directory check.
fn is_mounted() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    proc::command("diskutil")
        .args(["info", VOLUME])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Exit 0 when mounted, 1 when not; prints nothing.
pub fn mounted_exit() -> ExitCode {
    if is_mounted() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

// ---- attach / detach ----

/// Size in GiB: the new variable, else the legacy one, else 6. An empty value counts as unset.
fn parse_size_gib(primary: Option<&str>, legacy: Option<&str>) -> anyhow::Result<u64> {
    let chosen = primary
        .filter(|s| !s.is_empty())
        .map(|v| (ENV_SIZE, v))
        .or_else(|| {
            legacy
                .filter(|s| !s.is_empty())
                .map(|v| (ENV_SIZE_LEGACY, v))
        });
    let Some((var, value)) = chosen else {
        return Ok(DEFAULT_SIZE_GIB);
    };
    let valid = !value.starts_with('0') && value.bytes().all(|b| b.is_ascii_digit());
    let parsed = if valid {
        value.parse::<u64>().ok()
    } else {
        None
    };
    let Some(gib) = parsed else {
        bail!(
            "RAM disk size must be a positive integer of GiB; set {var} (got: {value:?}), \
             e.g. {ENV_SIZE}=6"
        );
    };
    sectors_for(gib).with_context(|| format!("RAM disk size {var}={value:?} is too large"))?;
    Ok(gib)
}

/// hdiutil `ram://` takes 512-byte sectors.
fn sectors_for(gib: u64) -> anyhow::Result<u64> {
    gib.checked_mul(BYTES_PER_GIB)
        .map(|bytes| bytes / BYTES_PER_SECTOR)
        .context("size overflows")
}

/// The single `/dev/...` token `hdiutil attach -nomount` prints.
fn parse_hdiutil_device(out: &str) -> anyhow::Result<String> {
    let mut tokens = out.split_whitespace();
    match (tokens.next(), tokens.next()) {
        (Some(dev), None) if dev.starts_with("/dev/disk") => Ok(dev.to_string()),
        _ => bail!("could not read the device from `hdiutil attach` output: {out:?}"),
    }
}

/// Create `targets/{hal,idf,avr}`, refusing to create anything through a symlink.
fn ensure_namespaces(root: &Path) -> anyhow::Result<()> {
    let targets = root.join("targets");
    refuse_symlink(root, &targets)?;
    for ns in NAMESPACES {
        let dir = targets.join(ns);
        fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
        refuse_symlink(root, &dir)?;
    }
    Ok(())
}

/// Bail when `path` exists and is a symlink; a missing path passes.
fn refuse_symlink(root: &Path, path: &Path) -> anyhow::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => bail!(
            "{} is a symlink; refusing to use it outside the RAM disk",
            path.strip_prefix(root).unwrap_or(path).display()
        ),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

pub fn attach() -> anyhow::Result<()> {
    require_macos()?;
    if is_mounted() {
        println!("RAM disk already attached at {VOLUME}");
    } else {
        // Only attach uses the size; detach and prune work with a bad setting.
        let env = |name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned());
        let gib = parse_size_gib(env(ENV_SIZE).as_deref(), env(ENV_SIZE_LEGACY).as_deref())?;
        let sectors = sectors_for(gib)?;
        let out = proc::command("hdiutil")
            .args(["attach", "-nomount"])
            .arg(format!("ram://{sectors}"))
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .context("failed to run hdiutil")?;
        if !out.status.success() {
            bail!("`hdiutil attach` failed ({})", out.status);
        }
        let dev = parse_hdiutil_device(&String::from_utf8_lossy(&out.stdout))?;
        // HFS+ is the one-step formatter for hdiutil RAM devices; APFS needs container steps.
        let status = proc::command("diskutil")
            .args(["erasevolume", "HFS+", VOLUME_NAME])
            .arg(&dev)
            .stdin(Stdio::null())
            .status()
            .context("failed to run diskutil");
        if !matches!(&status, Ok(s) if s.success()) {
            let cleanup = proc::command("hdiutil")
                .arg("detach")
                .arg(&dev)
                .stdin(Stdio::null())
                .status();
            let freed = matches!(&cleanup, Ok(s) if s.success());
            let how = match status {
                Ok(s) => format!("`diskutil erasevolume` failed ({s})"),
                Err(e) => format!("{e:#}"),
            };
            if freed {
                bail!("{how}; the RAM device {dev} was detached again");
            }
            bail!("{how}; free the RAM device by hand: hdiutil detach {dev}");
        }
        println!("RAM disk attached at {VOLUME} ({gib} GiB)");
    }
    ensure_namespaces(Path::new(VOLUME))
}

pub fn detach() -> anyhow::Result<()> {
    require_macos()?;
    if !is_mounted() {
        println!("RAM disk not attached.");
        return Ok(());
    }
    let status = proc::command("hdiutil")
        .arg("detach")
        .arg(VOLUME)
        .stdin(Stdio::null())
        .status()
        .context("failed to run hdiutil")?;
    if !status.success() {
        bail!(
            "`hdiutil detach {VOLUME}` failed ({status}); a process may still have files open \
             there, find it with `lsof +D {VOLUME}`"
        );
    }
    println!("RAM disk detached.");
    Ok(())
}

// ---- prune ----

#[derive(Debug, PartialEq)]
pub enum SkipReason {
    BuildInProgress,
    ScanFailed,
    LockCheckFailed(String),
    RemoveFailed(String),
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkipReason::BuildInProgress => write!(f, "build in progress"),
            SkipReason::ScanFailed => write!(f, "scan failed"),
            SkipReason::LockCheckFailed(why) => write!(f, "lock check failed: {why}"),
            SkipReason::RemoveFailed(why) => write!(f, "remove failed: {why}"),
        }
    }
}

#[derive(Debug)]
pub struct Pruned {
    pub rel: String,
    /// `None` when the size walk failed; display only.
    pub bytes: Option<u64>,
}

#[derive(Debug)]
pub struct Skipped {
    pub rel: String,
    pub reason: SkipReason,
}

#[derive(Debug, Default)]
pub struct PruneReport {
    pub pruned: Vec<Pruned>,
    pub skipped: Vec<Skipped>,
}

type LockHeld<'a> = &'a dyn Fn(&[PathBuf]) -> io::Result<bool>;

/// Prune the trees under `root/targets/{hal,idf,avr}/*` that hold no file newer than `days`.
///
/// A build that starts after the lock check is only partly guarded (the tree is re-checked
/// just before removal); this is not a transaction.
fn prune_root(
    root: &Path,
    days: u32,
    now: SystemTime,
    lock_held: LockHeld,
) -> anyhow::Result<PruneReport> {
    // `rm -rf` follows a symlinked parent: check every level before the first removal.
    let targets = root.join("targets");
    // The root too: `diskutil info` succeeds for a symlink to any mounted volume.
    let mut dirs = vec![root.to_path_buf(), targets.clone()];
    dirs.extend(NAMESPACES.iter().map(|ns| targets.join(ns)));
    for dir in &dirs {
        if fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
            let rel = dir.strip_prefix(root).unwrap_or(dir);
            let name = if rel.as_os_str().is_empty() {
                root.display()
            } else {
                rel.display()
            };
            bail!("{name} is a symlink; refusing to prune outside the RAM disk");
        }
    }
    let window = Duration::from_secs(u64::from(days) * SECS_PER_DAY);
    let mut report = PruneReport::default();
    for ns_dir in &dirs[2..] {
        let Ok(entries) = fs::read_dir(ns_dir) else {
            continue; // missing namespace: no trees
        };
        let mut trees: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
            .collect();
        trees.sort();
        for tree in trees {
            let rel = tree
                .strip_prefix(root)
                .unwrap_or(&tree)
                .display()
                .to_string();
            match prune_tree(&tree, now, window, lock_held) {
                Outcome::Keep => {}
                Outcome::Skip(reason) => report.skipped.push(Skipped { rel, reason }),
                Outcome::Pruned(bytes) => report.pruned.push(Pruned { rel, bytes }),
            }
        }
    }
    Ok(report)
}

enum Outcome {
    Keep,
    Skip(SkipReason),
    Pruned(Option<u64>),
}

fn prune_tree(tree: &Path, now: SystemTime, window: Duration, lock_held: LockHeld) -> Outcome {
    // A failed scan must never read as stale.
    match has_recent_file(tree, now, window) {
        Ok(true) => return Outcome::Keep,
        Ok(false) => {}
        Err(_) => return Outcome::Skip(SkipReason::ScanFailed),
    }
    // Cargo holds .cargo-lock open for a whole build; a no-op build writes no files.
    let locks = match find_cargo_locks(tree) {
        Ok(locks) => locks,
        Err(_) => return Outcome::Skip(SkipReason::ScanFailed),
    };
    if !locks.is_empty() {
        match lock_held(&locks) {
            Ok(false) => {}
            Ok(true) => return Outcome::Skip(SkipReason::BuildInProgress),
            Err(e) => return Outcome::Skip(SkipReason::LockCheckFailed(e.to_string())),
        }
    }
    let bytes = dir_size(tree);
    // Narrow the window: re-check just before removing.
    if !fs::symlink_metadata(tree).is_ok_and(|m| m.is_dir()) {
        return Outcome::Skip(SkipReason::ScanFailed);
    }
    match has_recent_file(tree, now, window) {
        Ok(true) => return Outcome::Keep,
        Ok(false) => {}
        Err(_) => return Outcome::Skip(SkipReason::ScanFailed),
    }
    match fs::remove_dir_all(tree) {
        Ok(()) => Outcome::Pruned(bytes),
        Err(e) => Outcome::Skip(SkipReason::RemoveFailed(e.to_string())),
    }
}

/// Is any regular file younger than `window` (as `find -type f -mtime -N`)? Symlinks are never
/// followed or counted; a future mtime counts as recent; any I/O error is an error.
fn has_recent_file(tree: &Path, now: SystemTime, window: Duration) -> io::Result<bool> {
    let mut stack = vec![tree.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let meta = fs::symlink_metadata(entry.path())?;
            if meta.is_dir() {
                stack.push(entry.path());
            } else if meta.is_file() {
                let recent = match now.duration_since(meta.modified()?) {
                    Ok(age) => age < window,
                    Err(_) => true,
                };
                if recent {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// `.cargo-lock` entries at depth <= 3 (tree root is 0), without following symlinks.
fn find_cargo_locks(tree: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut stack = vec![(tree.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let is_dir = entry.file_type()?.is_dir();
            if !is_dir && entry.file_name() == OsStr::new(LOCK_NAME) {
                found.push(path);
            } else if is_dir && depth + 1 < LOCK_MAX_DEPTH {
                stack.push((path, depth + 1));
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Sum of regular-file sizes; `None` if any step failed (the total would be partial).
fn dir_size(tree: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut complete = true;
    let mut stack = vec![tree.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            complete = false;
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            match fs::symlink_metadata(entry.path()) {
                Ok(m) if m.is_dir() => stack.push(entry.path()),
                Ok(m) if m.is_file() => total = total.saturating_add(m.len()),
                Ok(_) => {}
                Err(_) => complete = false,
            }
        }
    }
    complete.then_some(total)
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KiB", "MiB", "GiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Decide lsof's answer from its exit code and output. Anything unclear is an error, so the
/// caller skips the tree: a failed check must not read as "no holders".
fn classify_lsof(code: Option<i32>, stdout_empty: bool, stderr_empty: bool) -> io::Result<bool> {
    if !stdout_empty {
        return Ok(true); // lsof exits 1 on partial hits too; any output means held
    }
    match code {
        Some(1) if stderr_empty => Ok(false),
        other => Err(io::Error::other(format!(
            "lsof gave no answer (exit {})",
            other.map_or("signal".to_string(), |c| c.to_string())
        ))),
    }
}

/// Production lock check: is any of the `.cargo-lock` files open by a process?
fn lsof_holds(paths: &[PathBuf]) -> io::Result<bool> {
    for chunk in paths.chunks(LSOF_CHUNK) {
        let out = proc::command("lsof")
            .arg("-w") // warnings (e.g. unstat-able file systems) would read as a failed check
            .arg("-t")
            .arg("--")
            .args(chunk)
            .stdin(Stdio::null())
            .output()?;
        if classify_lsof(
            out.status.code(),
            out.stdout.is_empty(),
            out.stderr.is_empty(),
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `df -h` last line to the usage text, by whitespace columns 2, 3 and 4 (1-based).
fn parse_df_line(line: &str) -> Option<String> {
    let cols: Vec<&str> = line.split_whitespace().collect();
    match cols.as_slice() {
        [_, total, used, free, ..] => Some(format!("RAM disk {used} used of {total}, {free} free")),
        _ => None,
    }
}

fn usage_line() -> Option<String> {
    let out = proc::command("df")
        .args(["-h", VOLUME])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_df_line(text.lines().last()?)
}

pub fn prune(days: u32) -> anyhow::Result<()> {
    require_macos()?;
    if !is_mounted() {
        println!("RAM disk not attached.");
        return Ok(());
    }
    let report = prune_root(Path::new(VOLUME), days, SystemTime::now(), &lsof_holds)?;
    for s in &report.skipped {
        eprintln!("skipped {} ({})", s.rel, s.reason);
    }
    for p in &report.pruned {
        let size = p.bytes.map_or("?".to_string(), human_size);
        println!("pruned {} ({size}, no file newer than {days} days)", p.rel);
    }
    if report.pruned.is_empty() {
        println!("nothing to prune: every target tree has files newer than {days} days");
    }
    if let Some(line) = usage_line() {
        println!("{line}");
    }
    if let Some(s) = report
        .skipped
        .iter()
        .find(|s| matches!(s.reason, SkipReason::RemoveFailed(_)))
    {
        bail!("failed to remove {}; see the messages above", s.rel);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A unique directory under the OS temp dir, removed on drop (also on panic).
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "rustyfarian-cli-ramdisk-{}-{n}-{name}",
                std::process::id()
            ));
            assert!(!path.starts_with("/Volumes"), "tests never use /Volumes");
            fs::create_dir_all(&path).expect("create test dir");
            TestDir(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            assert!(self.0.starts_with(std::env::temp_dir()));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const DAY: Duration = Duration::from_secs(SECS_PER_DAY);

    /// Create `root/targets/<rel>` with a file `age` old (use `put_at` for an absolute mtime).
    fn put(root: &Path, rel: &str, now: SystemTime, age: Duration) {
        put_at(root, rel, now.checked_sub(age).expect("time"));
    }

    fn put_at(root: &Path, rel: &str, mtime: SystemTime) {
        let path = root.join("targets").join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        let file = fs::File::create(&path).expect("create");
        file.set_modified(mtime).expect("set mtime");
    }

    fn mk_ns(root: &Path) {
        for ns in NAMESPACES {
            fs::create_dir_all(root.join("targets").join(ns)).expect("ns");
        }
    }

    fn never(_: &[PathBuf]) -> io::Result<bool> {
        Ok(false)
    }

    fn run(root: &Path, days: u32, now: SystemTime) -> PruneReport {
        prune_root(root, days, now, &never).expect("prune")
    }

    // ---- size ----

    #[test]
    fn size_defaults_to_6() {
        assert_eq!(parse_size_gib(None, None).unwrap(), 6);
    }

    #[test]
    fn size_primary_wins_over_legacy() {
        assert_eq!(parse_size_gib(Some("3"), Some("9")).unwrap(), 3);
    }

    #[test]
    fn size_legacy_used_when_primary_unset() {
        assert_eq!(parse_size_gib(None, Some("9")).unwrap(), 9);
    }

    #[test]
    fn size_empty_primary_falls_through() {
        assert_eq!(parse_size_gib(Some(""), Some("9")).unwrap(), 9);
        assert_eq!(parse_size_gib(Some(""), Some("")).unwrap(), 6);
    }

    #[test]
    fn size_rejects_bad_values() {
        for bad in [
            "0",
            "-1",
            "+3",
            "1.5",
            "abc",
            "06",
            " 6",
            "99999999999999999999",
            "8796093022208",
        ] {
            assert!(parse_size_gib(Some(bad), None).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn size_error_names_variable_and_value() {
        let msg = parse_size_gib(None, Some("x")).unwrap_err().to_string();
        assert!(
            msg.contains(ENV_SIZE_LEGACY) && msg.contains("\"x\""),
            "{msg}"
        );
    }

    #[test]
    fn sectors_for_6_gib() {
        assert_eq!(sectors_for(6).unwrap(), 6 << 21);
        assert_eq!(sectors_for(6).unwrap(), 12_582_912);
        assert!(sectors_for(u64::MAX).is_err());
    }

    #[test]
    fn hdiutil_device_parsing() {
        assert_eq!(
            parse_hdiutil_device("/dev/disk5   \n").unwrap(),
            "/dev/disk5"
        );
        assert_eq!(
            parse_hdiutil_device("/dev/disk5\t\n").unwrap(),
            "/dev/disk5"
        );
        for bad in [
            "",
            "  \n",
            "/dev/disk5\n/dev/disk6\n",
            "garbage",
            "/dev/null",
        ] {
            assert!(parse_hdiutil_device(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn human_size_formats() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KiB");
        assert_eq!(human_size(1536), "1.5 KiB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024), "3.0 GiB");
        assert_eq!(human_size(2048 * 1024 * 1024 * 1024), "2048.0 GiB");
    }

    #[test]
    fn df_line_parsing() {
        assert_eq!(
            parse_df_line("/dev/disk5 6.0Gi 1.2Gi 4.8Gi 20% 100 200 1% /Volumes/RustBuilds"),
            Some("RAM disk 1.2Gi used of 6.0Gi, 4.8Gi free".to_string())
        );
        assert_eq!(parse_df_line("garbage"), None);
        assert_eq!(parse_df_line(""), None);
    }

    #[test]
    fn macos_gate() {
        assert!(
            require_macos_on(false)
                .unwrap_err()
                .to_string()
                .contains("macOS")
        );
        assert!(require_macos_on(true).is_ok());
        assert_eq!(require_macos().is_err(), !cfg!(target_os = "macos"));
    }

    #[test]
    fn lsof_classification() {
        assert!(classify_lsof(Some(0), false, true).unwrap());
        assert!(classify_lsof(Some(1), false, true).unwrap());
        assert!(!classify_lsof(Some(1), true, true).unwrap());
        assert!(classify_lsof(Some(1), true, false).is_err());
        assert!(classify_lsof(Some(0), true, true).is_err());
        assert!(classify_lsof(Some(2), true, true).is_err());
        assert!(classify_lsof(None, true, true).is_err());
    }

    #[test]
    fn ensure_namespaces_is_idempotent() {
        let dir = TestDir::new("ns");
        ensure_namespaces(dir.path()).unwrap();
        ensure_namespaces(dir.path()).unwrap();
        for ns in NAMESPACES {
            assert!(dir.path().join("targets").join(ns).is_dir());
        }
    }

    #[cfg(unix)]
    #[test]
    fn ensure_namespaces_refuses_symlinked_targets() {
        let dir = TestDir::new("ns-link");
        let outside = TestDir::new("ns-outside");
        std::os::unix::fs::symlink(outside.path(), dir.path().join("targets")).unwrap();
        assert!(ensure_namespaces(dir.path()).is_err());
        assert!(!outside.path().join("hal").exists());
    }

    // ---- prune core ----

    #[test]
    fn prune_removes_tree_with_only_old_files() {
        let dir = TestDir::new("old");
        let now = SystemTime::now();
        put(dir.path(), "hal/repo-a/debug/a.o", now, 10 * DAY);
        let report = run(dir.path(), 7, now);
        assert_eq!(report.pruned.len(), 1);
        assert_eq!(report.pruned[0].rel, "targets/hal/repo-a");
        assert!(!dir.path().join("targets/hal/repo-a").exists());
    }

    #[test]
    fn prune_keeps_tree_with_one_recent_file() {
        let dir = TestDir::new("recent");
        let now = SystemTime::now();
        put(dir.path(), "hal/repo-a/old.o", now, 30 * DAY);
        put(dir.path(), "hal/repo-a/deep/new.o", now, DAY);
        let report = run(dir.path(), 7, now);
        assert!(report.pruned.is_empty() && report.skipped.is_empty());
        assert!(dir.path().join("targets/hal/repo-a").exists());
    }

    #[test]
    fn prune_boundary_matches_find_mtime() {
        let dir = TestDir::new("boundary");
        let now = SystemTime::now();
        put(
            dir.path(),
            "hal/just-inside/a",
            now,
            7 * DAY - Duration::from_secs(1),
        );
        put(
            dir.path(),
            "hal/just-outside/a",
            now,
            7 * DAY + Duration::from_secs(1),
        );
        let report = run(dir.path(), 7, now);
        assert!(dir.path().join("targets/hal/just-inside").exists());
        assert_eq!(report.pruned.len(), 1);
        assert_eq!(report.pruned[0].rel, "targets/hal/just-outside");
    }

    #[test]
    fn prune_treats_future_mtime_as_recent() {
        let dir = TestDir::new("future");
        let now = SystemTime::now();
        put_at(dir.path(), "hal/skewed/a", now + 30 * DAY);
        let report = run(dir.path(), 7, now);
        assert!(report.pruned.is_empty());
        assert!(dir.path().join("targets/hal/skewed").exists());
    }

    #[test]
    fn prune_huge_days_deletes_nothing_and_does_not_panic() {
        let dir = TestDir::new("huge");
        let now = SystemTime::now();
        put(dir.path(), "hal/r/a", now, 400 * DAY);
        let report = run(dir.path(), u32::MAX, now);
        assert!(report.pruned.is_empty());
    }

    #[test]
    fn prune_empty_tree_is_pruned() {
        let dir = TestDir::new("empty");
        mk_ns(dir.path());
        fs::create_dir_all(dir.path().join("targets/idf/empty")).unwrap();
        let report = run(dir.path(), 7, SystemTime::now());
        assert_eq!(report.pruned.len(), 1);
        assert_eq!(report.pruned[0].bytes, Some(0));
    }

    #[test]
    fn prune_reports_size_bytes() {
        let dir = TestDir::new("size");
        let now = SystemTime::now();
        put(dir.path(), "avr/r/a", now, 10 * DAY);
        let f = dir.path().join("targets/avr/r/sub");
        fs::create_dir_all(&f).unwrap();
        let big = f.join("b");
        fs::write(&big, [0u8; 1000]).unwrap();
        fs::File::options()
            .write(true)
            .open(&big)
            .unwrap()
            .set_modified(now - 10 * DAY)
            .unwrap();
        let report = run(dir.path(), 7, now);
        assert_eq!(report.pruned[0].bytes, Some(1000));
    }

    #[test]
    fn prune_skips_tree_when_lock_held() {
        let dir = TestDir::new("lock-held");
        let now = SystemTime::now();
        put(dir.path(), "hal/r/release/.cargo-lock", now, 10 * DAY);
        let report = prune_root(dir.path(), 7, now, &|_| Ok(true)).unwrap();
        assert!(report.pruned.is_empty());
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].reason, SkipReason::BuildInProgress);
        assert!(dir.path().join("targets/hal/r").exists());
    }

    #[test]
    fn prune_skips_tree_when_lock_check_errors() {
        let dir = TestDir::new("lock-err");
        let now = SystemTime::now();
        put(dir.path(), "hal/r/.cargo-lock", now, 10 * DAY);
        let report = prune_root(dir.path(), 7, now, &|_| Err(io::Error::other("no lsof"))).unwrap();
        assert!(matches!(
            report.skipped[0].reason,
            SkipReason::LockCheckFailed(_)
        ));
        assert!(dir.path().join("targets/hal/r").exists());
    }

    #[test]
    fn prune_lock_depth_3_is_found_and_depth_4_is_not() {
        let dir = TestDir::new("lock-depth");
        let now = SystemTime::now();
        put(
            dir.path(),
            "hal/near/x86/release/.cargo-lock",
            now,
            10 * DAY,
        );
        put(dir.path(), "hal/far/a/b/c/.cargo-lock", now, 10 * DAY);
        let calls = Cell::new(0);
        let seen = std::cell::RefCell::new(Vec::new());
        let report = prune_root(dir.path(), 7, now, &|paths| {
            calls.set(calls.get() + 1);
            seen.borrow_mut().extend(paths.iter().cloned());
            Ok(false)
        })
        .unwrap();
        assert_eq!(calls.get(), 1, "only the shallow lock reaches the check");
        assert_eq!(seen.borrow().len(), 1);
        assert!(seen.borrow()[0].ends_with("x86/release/.cargo-lock"));
        assert_eq!(report.pruned.len(), 2);
    }

    #[test]
    fn prune_does_not_consult_lock_check_for_recent_or_lockless_trees() {
        let dir = TestDir::new("lock-calls");
        let now = SystemTime::now();
        put(dir.path(), "hal/fresh/.cargo-lock", now, DAY);
        put(dir.path(), "hal/nolock/a", now, 10 * DAY);
        let calls = Cell::new(0);
        prune_root(dir.path(), 7, now, &|_| {
            calls.set(calls.get() + 1);
            Ok(false)
        })
        .unwrap();
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn prune_keeps_tree_when_a_build_writes_during_the_lock_check() {
        let dir = TestDir::new("toctou");
        let now = SystemTime::now();
        put(dir.path(), "hal/r/.cargo-lock", now, 10 * DAY);
        let fresh = dir.path().join("targets/hal/r/fresh.o");
        let report = prune_root(dir.path(), 7, now, &|_| {
            let f = fs::File::create(&fresh).unwrap();
            f.set_modified(now).unwrap();
            Ok(false)
        })
        .unwrap();
        assert!(report.pruned.is_empty());
        assert!(dir.path().join("targets/hal/r").exists());
    }

    #[cfg(unix)]
    #[test]
    fn prune_refuses_symlinked_targets_and_namespace() {
        let now = SystemTime::now();
        // targets/ is a link
        let dir = TestDir::new("link-targets");
        let outside = TestDir::new("link-targets-out");
        put(outside.path(), "hal/r/a", now, 10 * DAY);
        std::os::unix::fs::symlink(outside.path().join("targets"), dir.path().join("targets"))
            .unwrap();
        let err = prune_root(dir.path(), 7, now, &never)
            .unwrap_err()
            .to_string();
        assert!(err.contains("targets is a symlink"), "{err}");
        assert!(outside.path().join("targets/hal/r/a").exists());
        // a namespace is a link
        let dir = TestDir::new("link-ns");
        let outside = TestDir::new("link-ns-out");
        put(outside.path(), "r/a", now, 10 * DAY);
        fs::create_dir_all(dir.path().join("targets/idf")).unwrap();
        put(dir.path(), "avr/ok/a", now, 10 * DAY);
        std::os::unix::fs::symlink(
            outside.path().join("targets"),
            dir.path().join("targets/hal"),
        )
        .unwrap();
        let err = prune_root(dir.path(), 7, now, &never)
            .unwrap_err()
            .to_string();
        assert!(err.contains("targets/hal is a symlink"), "{err}");
        assert!(outside.path().join("targets/r/a").exists());
        assert!(
            dir.path().join("targets/avr/ok/a").exists(),
            "nothing deleted before refusal"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prune_refuses_symlinked_root() {
        let now = SystemTime::now();
        let real = TestDir::new("link-root-real");
        put(real.path(), "hal/r/a", now, 10 * DAY);
        let holder = TestDir::new("link-root-holder");
        let link = holder.path().join("RustBuilds");
        std::os::unix::fs::symlink(real.path(), &link).unwrap();
        let err = prune_root(&link, 7, now, &never).unwrap_err().to_string();
        assert!(err.contains("is a symlink"), "{err}");
        assert!(real.path().join("targets/hal/r/a").exists());
    }

    #[cfg(unix)]
    #[test]
    fn prune_skips_symlinked_tree_and_leaves_target_intact() {
        let dir = TestDir::new("link-tree");
        let outside = TestDir::new("link-tree-out");
        let now = SystemTime::now();
        put(outside.path(), "x/a", now, 100 * DAY);
        mk_ns(dir.path());
        std::os::unix::fs::symlink(
            outside.path().join("targets/x"),
            dir.path().join("targets/hal/linked"),
        )
        .unwrap();
        let report = run(dir.path(), 7, now);
        assert!(report.pruned.is_empty() && report.skipped.is_empty());
        assert!(outside.path().join("targets/x/a").exists());
    }

    #[cfg(unix)]
    #[test]
    fn prune_ignores_symlinks_inside_a_tree_for_recency() {
        let dir = TestDir::new("link-inside");
        let outside = TestDir::new("link-inside-out");
        let now = SystemTime::now();
        put(outside.path(), "x/fresh", now, Duration::ZERO);
        put(dir.path(), "hal/r/old", now, 10 * DAY);
        std::os::unix::fs::symlink(
            outside.path().join("targets/x/fresh"),
            dir.path().join("targets/hal/r/link"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("targets/x"),
            dir.path().join("targets/hal/r/dirlink"),
        )
        .unwrap();
        let report = run(dir.path(), 7, now);
        assert_eq!(report.pruned.len(), 1);
        assert!(outside.path().join("targets/x/fresh").exists());
    }

    /// Restores permissions on drop so the TestDir cleanup can run.
    #[cfg(unix)]
    struct Restore(PathBuf);

    #[cfg(unix)]
    impl Drop for Restore {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    #[cfg(unix)]
    fn chmod(path: &Path, mode: u32) -> Restore {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        Restore(path.to_path_buf())
    }

    #[cfg(unix)]
    #[test]
    fn prune_skips_tree_when_scan_fails() {
        let dir = TestDir::new("scan-fail");
        let now = SystemTime::now();
        put(dir.path(), "hal/r/old", now, 10 * DAY);
        let sub = dir.path().join("targets/hal/r/locked");
        fs::create_dir_all(&sub).unwrap();
        let _guard = chmod(&sub, 0o000);
        if fs::read_dir(&sub).is_ok() {
            return; // root ignores permissions
        }
        let report = run(dir.path(), 7, now);
        assert!(report.pruned.is_empty());
        assert_eq!(report.skipped[0].reason, SkipReason::ScanFailed);
        assert!(dir.path().join("targets/hal/r").exists());
    }

    #[cfg(unix)]
    #[test]
    fn prune_remove_failure_is_reported_not_counted() {
        let dir = TestDir::new("rm-fail");
        let now = SystemTime::now();
        put(dir.path(), "hal/r/old", now, 10 * DAY);
        let ns = dir.path().join("targets/hal");
        let _guard = chmod(&ns, 0o555);
        if fs::File::create(ns.join("probe")).is_ok() {
            return; // root ignores permissions
        }
        let report = run(dir.path(), 7, now);
        assert!(report.pruned.is_empty());
        assert!(matches!(
            report.skipped[0].reason,
            SkipReason::RemoveFailed(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn prune_handles_non_utf8_tree_names() {
        use std::os::unix::ffi::OsStrExt;
        let dir = TestDir::new("non-utf8");
        let now = SystemTime::now();
        mk_ns(dir.path());
        let tree = dir
            .path()
            .join("targets/hal")
            .join(OsStr::from_bytes(b"repo-\xff"));
        if fs::create_dir_all(&tree).is_err() {
            return; // APFS rejects non-UTF-8 names; nothing to test there
        }
        let f = fs::File::create(tree.join("a")).unwrap();
        f.set_modified(now - 10 * DAY).unwrap();
        let report = run(dir.path(), 7, now);
        assert_eq!(report.pruned.len(), 1);
        assert!(!tree.exists());
    }

    #[test]
    fn prune_ignores_stray_files_and_missing_namespaces() {
        let dir = TestDir::new("stray");
        assert!(run(dir.path(), 7, SystemTime::now()).pruned.is_empty());
        mk_ns(dir.path());
        fs::write(dir.path().join("targets/hal/stray.txt"), "x").unwrap();
        let report = run(dir.path(), 7, SystemTime::now());
        assert!(report.pruned.is_empty() && report.skipped.is_empty());
        assert!(dir.path().join("targets/hal/stray.txt").exists());
    }

    #[test]
    fn prune_visits_namespaces_in_order() {
        let dir = TestDir::new("order");
        let now = SystemTime::now();
        put(dir.path(), "avr/b/a", now, 10 * DAY);
        put(dir.path(), "idf/a/a", now, 10 * DAY);
        put(dir.path(), "hal/z/a", now, 10 * DAY);
        put(dir.path(), "hal/c/a", now, 10 * DAY);
        let rels: Vec<_> = run(dir.path(), 7, now)
            .pruned
            .into_iter()
            .map(|p| p.rel)
            .collect();
        assert_eq!(
            rels,
            [
                "targets/hal/c",
                "targets/hal/z",
                "targets/idf/a",
                "targets/avr/b"
            ]
        );
    }
}

//! The sops store of `portal psk`: its git-ignore check, the pid-file lock and the sops calls.
//!
//! A value goes to sops on stdin only; the index argument holds the MAC and the field name.
//! Decrypted text comes back on a pipe and is parsed as untyped JSON, so no parse error can quote a
//! value. A failed decrypt is an error: only a key that is absent from a decrypted document means
//! "not on file".

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context as _, anyhow, bail};
use serde_json::Value;

use super::{Captured, Redactor, run_tool, tool_said};
use crate::proc;

/// The store is mode 600 after every sops write.
const PRIVATE_MODE: u32 = 0o600;

/// A failed [`Store::set`]: `written` is true when sops stored the value and only the chmod failed.
#[derive(Debug)]
pub(super) struct SetError {
    pub written: bool,
    pub error: anyhow::Error,
}

// ---- git ------------------------------------------------------------------------------------

/// The store lists every board's device id and password, so it must never be committable:
/// refuse when it lies in a git work tree and git does not ignore it. Outside a work tree there is
/// nothing to track. A missing git is its own error, never "not ignored".
pub(super) fn check_ignored(store: &Path) -> anyhow::Result<()> {
    let absolute = std::path::absolute(store)
        .with_context(|| format!("cannot resolve the store path {}", store.display()))?;
    // git needs a directory to run in; the store's own may not exist yet.
    let mut base = absolute.parent().map(Path::to_path_buf).unwrap_or_default();
    while !base.is_dir() {
        if !base.pop() {
            bail!("no directory above {} exists", store.display());
        }
    }
    let rest = absolute
        .strip_prefix(&base)
        .context("cannot place the store below its directory")?;
    // Canonical, so git (which resolves symlinks in the work tree's path) sees the same path.
    let target = fs::canonicalize(&base)
        .with_context(|| format!("cannot resolve {}", base.display()))?
        .join(rest);

    let git = |args: &[&str]| {
        let mut cmd = proc::command("git");
        cmd.arg("-C")
            .arg(&base)
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        cmd
    };
    let ask = "failed to run git to check that the store is ignored — is git installed?";
    let probe = git(&["rev-parse", "--is-inside-work-tree"])
        .output()
        .context(ask)?;
    let stdout = String::from_utf8_lossy(&probe.stdout);
    let stderr = String::from_utf8_lossy(&probe.stderr);
    match probe.status.code() {
        Some(0) if stdout.trim() == "true" => {}
        // Inside a .git directory or a bare repository: no work tree to track the store.
        Some(0) => return Ok(()),
        Some(128) if stderr.contains("not a git repository") => return Ok(()),
        _ => bail!(
            "`git rev-parse --is-inside-work-tree` failed ({}): {}; cannot tell whether {} is ignored",
            probe.status,
            stderr.trim(),
            store.display()
        ),
    }
    let mut check = git(&["check-ignore", "-q", "--"]);
    check.arg(&target).stderr(Stdio::null());
    let status = check.status().context(ask)?;
    match status.code() {
        Some(0) => Ok(()),
        Some(1) => bail!(
            "{} is not git-ignored; add it (or its directory) to .gitignore first (nothing was stored or written)",
            store.display()
        ),
        other => bail!(
            "`git check-ignore` failed ({other:?}); cannot tell whether {} is ignored",
            store.display()
        ),
    }
}

// ---- lock -----------------------------------------------------------------------------------

/// One run at a time per store: `sops set` rewrites the whole file, and the pending entry must not
/// change between this run's write and its promotion. The lock is `<store>.lock` and names the
/// owner's pid. It is created atomically: the pid goes into a private file first, which is then
/// hard-linked to the lock name, so the lock never exists without its pid and two runs can never
/// both create it. A lock this run did not create is never removed, not even a stale one, because
/// deciding "stale" and removing it is itself a race: the run stops and names the file.
#[derive(Debug)]
pub(super) struct Lock {
    path: PathBuf,
    /// The inode of the pid file, which the lock name shares after the hard link.
    dev: u64,
    ino: u64,
}

impl Drop for Lock {
    /// Removes the lock only while the name still points at the inode this run created, so a lock
    /// somebody replaced meanwhile (say, by hand) is left alone. A window remains between the check
    /// and the unlink: POSIX has no "unlink this name only if it is this inode". With the store's
    /// directory private to its owner (see [`private_dir`]) only this user can win that race.
    fn drop(&mut self) {
        if let Ok(now) = fs::symlink_metadata(&self.path)
            && now.dev() == self.dev
            && now.ino() == self.ino
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// The directory a store file lives in: its parent, or `.` for a bare file name.
pub(super) fn store_dir(store: &Path) -> PathBuf {
    match store.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Refuses a store directory that another user could write to. sops opens the store by path, so
/// nothing can pin the file between our check and sops's open; the defence is that nobody else can
/// create, rename or replace entries in its directory. Only this directory is checked, not its
/// ancestors (ADR-014).
pub(super) fn private_dir(dir: &Path) -> anyhow::Result<()> {
    let shown = dir.display();
    let meta = fs::metadata(dir).with_context(|| {
        format!("cannot inspect the store directory {shown} (nothing was stored or written)")
    })?;
    if !meta.is_dir() {
        bail!("the store directory {shown} is not a directory (nothing was stored or written)");
    }
    // SAFETY: `getuid` has no arguments and cannot fail.
    let me = unsafe { libc::getuid() };
    let mode = meta.mode() & 0o7777;
    if meta.uid() != me || mode & 0o022 != 0 {
        bail!(
            "the store directory {shown} is owned by uid {} with mode {mode:04o}, but it must be owned by you (uid {me}) and not writable by group or others, because sops opens the store by path; use a directory you own or run `chmod go-w {shown}` (nothing was stored or written)",
            meta.uid()
        );
    }
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut text = path.as_os_str().to_owned();
    text.push(suffix);
    PathBuf::from(text)
}

impl Lock {
    pub(super) fn take(store: &Path) -> anyhow::Result<Lock> {
        let lock = with_suffix(store, ".lock");
        let prepare = || {
            format!(
                "could not prepare the store lock {}; nothing was stored or written",
                lock.display()
            )
        };
        let dir = store_dir(store);
        // Created directories are private from the start; an existing one is checked below.
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .with_context(prepare)?;
        private_dir(&dir)?;
        let mine = with_suffix(store, &format!(".lock.{}", std::process::id()));
        // Never write through something a leftover of the same name points at.
        let _ = fs::remove_file(&mine);
        let written = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_MODE)
            .open(&mine)
            .and_then(|mut f| {
                writeln!(f, "{}", std::process::id())?;
                f.metadata()
            });
        let meta = match written {
            Ok(meta) => meta,
            Err(e) => {
                let _ = fs::remove_file(&mine);
                return Err(e).with_context(prepare);
            }
        };
        let linked = fs::hard_link(&mine, &lock);
        let _ = fs::remove_file(&mine);
        match linked {
            Ok(()) => Ok(Lock {
                path: lock,
                dev: meta.dev(),
                ino: meta.ino(),
            }),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(held(&lock)),
            Err(e) => Err(e).with_context(prepare),
        }
    }
}

/// The error for a lock somebody else made: live holder, dead holder or no readable pid.
fn held(lock: &Path) -> anyhow::Error {
    let holder = fs::read_to_string(lock)
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        // 0 would make `kill -0` signal the whole process group.
        .filter(|&pid| pid != 0);
    match holder {
        Some(pid) if pid_alive(pid) => anyhow!(
            "another portal psk run (pid {pid}) holds {}; nothing was stored or written",
            lock.display()
        ),
        _ => anyhow!(
            "the store lock {} is held by pid {}, which is not running; remove it by hand once no other portal psk run is active (nothing was stored or written)",
            lock.display(),
            holder.map_or_else(|| "<none>".to_string(), |p| p.to_string())
        ),
    }
}

fn pid_alive(pid: u32) -> bool {
    proc::command("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

// ---- the decrypted document -----------------------------------------------------------------

/// The decrypted store, untyped. No `Debug` output of it shows a value.
pub(super) struct Doc(Value);

impl fmt::Debug for Doc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Doc(***)")
    }
}

impl Doc {
    /// The text of `field` in the entry of `mac`; `None` when the entry or the key is absent.
    pub(super) fn text(&self, mac: &str, field: &str) -> anyhow::Result<Option<&str>> {
        let Value::Object(top) = &self.0 else {
            bail!("the decrypted store is not a mapping of MAC addresses to entries");
        };
        let Some(entry) = top.get(mac) else {
            return Ok(None);
        };
        let Value::Object(entry) = entry else {
            bail!("the store entry of {mac} is not a mapping");
        };
        match entry.get(field) {
            None => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => bail!("the {field} of {mac} in the store is not text"),
        }
    }
}

// ---- sops -----------------------------------------------------------------------------------

/// `["<mac>"]["<field>"]`, sops's index syntax. A MAC holds only hex digits and colons.
pub(super) fn index(mac: &str, field: &str) -> String {
    format!("[\"{mac}\"][\"{field}\"]")
}

fn spawn_error(e: io::Error) -> anyhow::Error {
    if e.kind() == ErrorKind::NotFound {
        anyhow::Error::new(e)
            .context("failed to run sops — is it installed? (https://getsops.io) and on PATH")
    } else {
        anyhow::Error::new(e).context("failed to run sops")
    }
}

pub(super) struct Store<'a> {
    path: &'a Path,
    /// The path as sops gets it: never starts with `-`, so it cannot read as an option.
    arg: PathBuf,
    redact: &'a Redactor,
}

impl<'a> Store<'a> {
    pub(super) fn new(path: &'a Path, redact: &'a Redactor) -> Store<'a> {
        let arg = if path.as_os_str().as_bytes().first() == Some(&b'-') {
            Path::new(".").join(path)
        } else {
            path.to_path_buf()
        };
        Store { path, arg, redact }
    }

    pub(super) fn encrypt_args(&self) -> Vec<OsString> {
        vec![
            "--encrypt".into(),
            "--in-place".into(),
            self.arg.clone().into(),
        ]
    }

    pub(super) fn decrypt_args(&self) -> Vec<OsString> {
        vec![
            "decrypt".into(),
            "--output-type".into(),
            "json".into(),
            self.arg.clone().into(),
        ]
    }

    pub(super) fn set_args(&self, index: &str) -> Vec<OsString> {
        vec![
            "set".into(),
            "--value-stdin".into(),
            self.arg.clone().into(),
            index.into(),
        ]
    }

    pub(super) fn unset_args(&self, index: &str) -> Vec<OsString> {
        vec!["unset".into(), self.arg.clone().into(), index.into()]
    }

    fn run(
        &self,
        what: &str,
        args: Vec<OsString>,
        input: Option<&[u8]>,
    ) -> anyhow::Result<Captured> {
        let mut cmd = proc::sops_command("sops");
        cmd.args(&args);
        let out = run_tool(cmd, input).map_err(spawn_error)?;
        if out.success {
            return Ok(out);
        }
        // Only stderr: the stdout of `decrypt` is the whole document.
        let said = tool_said(&out.stderr, self.redact);
        if said.is_empty() {
            bail!("sops {what} failed");
        }
        bail!("sops {what} failed: {said}")
    }

    /// Back to mode 600: sops rewrites the file and may not keep the mode.
    ///
    /// The chmod goes to the opened handle, not the path, and the open refuses a symlink
    /// (`O_NOFOLLOW`), so a store swapped for a symlink after the check cannot redirect it.
    /// `O_NONBLOCK` keeps a store swapped for a FIFO from hanging the open; the regular-file
    /// check on the handle then refuses it.
    fn make_private(&self) -> anyhow::Result<()> {
        let shown = self.path.display();
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.path)
            .map_err(|e| {
                if e.raw_os_error() == Some(libc::ELOOP) {
                    anyhow!("{shown} is a symlink; refusing to use it")
                } else {
                    anyhow::Error::new(e)
                        .context(format!("could not open {shown} to make it private"))
                }
            })?;
        let meta = file
            .metadata()
            .with_context(|| format!("cannot inspect {shown}"))?;
        if !meta.is_file() {
            bail!("{shown} is not a regular file; refusing to use it");
        }
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_MODE))
            .with_context(|| format!("could not make {shown} private (chmod 600)"))
    }

    /// A private regular file, created and encrypted when missing. A symlink is refused: it could
    /// point the encrypted store anywhere.
    pub(super) fn prepare(&self) -> anyhow::Result<()> {
        let shown = self.path.display();
        match fs::symlink_metadata(self.path) {
            Ok(m) if m.file_type().is_symlink() => {
                bail!("{shown} is a symlink; refusing to use it (nothing was stored or written)")
            }
            Ok(m) if !m.is_file() => {
                bail!(
                    "{shown} is not a regular file; refusing to use it (nothing was stored or written)"
                )
            }
            Ok(_) => self
                .make_private()
                .map_err(|e| anyhow!("{e:#}; nothing was stored or written")),
            Err(e) if e.kind() == ErrorKind::NotFound => self.create(),
            Err(e) => Err(e)
                .with_context(|| format!("cannot inspect {shown}; nothing was stored or written")),
        }
    }

    fn create(&self) -> anyhow::Result<()> {
        let shown = self.path.display();
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(PRIVATE_MODE)
            .open(self.path)
            .and_then(|mut f| f.write_all(b"{}\n"))
            .with_context(|| {
                format!("could not create the store {shown}; nothing was stored or written")
            })?;
        let encrypted = self.run("--encrypt", self.encrypt_args(), None);
        let private = self.make_private();
        if let Err(e) = encrypted {
            // An unencrypted `{}` left behind would pass for a store on the next run.
            let _ = fs::remove_file(self.path);
            return Err(e.context(format!(
                "could not create the encrypted store {shown}; nothing was written to the board"
            )));
        }
        private
    }

    /// The whole decrypted document. A failed decrypt is an error, never an empty document.
    pub(super) fn read(&self) -> anyhow::Result<Doc> {
        let out = self.run("decrypt", self.decrypt_args(), None)?;
        let value = serde_json::from_slice(&out.stdout).map_err(|_| {
            anyhow!("sops decrypt printed something that is not JSON (its output is not shown)")
        })?;
        Ok(Doc(value))
    }

    /// Sets one entry from stdin; the value never reaches an argument.
    ///
    /// The error says whether sops wrote the value anyway: a failed chmod afterwards must not hide
    /// that a password is on file.
    pub(super) fn set(&self, mac: &str, field: &str, value: &str) -> Result<(), SetError> {
        let not_written = |error| SetError {
            written: false,
            error,
        };
        let input = serde_json::to_string(value)
            .context("cannot encode the value as JSON")
            .map_err(not_written)?;
        let done = self.run(
            "set",
            self.set_args(&index(mac, field)),
            Some(input.as_bytes()),
        );
        let private = self.make_private();
        done.map_err(not_written)?;
        private.map_err(|error| SetError {
            written: true,
            error,
        })
    }

    pub(super) fn unset(&self, mac: &str, field: &str) -> anyhow::Result<()> {
        let done = self.run("unset", self.unset_args(&index(mac, field)), None);
        let private = self.make_private();
        done?;
        private
    }

    /// Reads the store again and checks that `field` of `mac` holds `expected`.
    pub(super) fn verify(&self, mac: &str, field: &str, expected: &str) -> anyhow::Result<()> {
        let doc = self.read()?;
        match doc.text(mac, field)? {
            Some(found) if found == expected => Ok(()),
            _ => bail!("the {field} read back from the store differs from what was stored"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_holds_only_the_mac_and_the_field() {
        assert_eq!(
            index("a0:f2:62:a5:71:68", "pending_password"),
            "[\"a0:f2:62:a5:71:68\"][\"pending_password\"]"
        );
    }

    #[test]
    fn a_store_path_with_a_leading_dash_is_not_an_option() {
        let redact = Redactor::default();
        let plain = Store::new(Path::new("shared-secrets/s.yaml"), &redact);
        assert_eq!(plain.arg, Path::new("shared-secrets/s.yaml"));
        let dashed = Store::new(Path::new("-s.yaml"), &redact);
        assert_eq!(dashed.arg, Path::new("./-s.yaml"));
        assert!(dashed.set_args("i").contains(&OsString::from("./-s.yaml")));
    }

    #[test]
    fn a_document_tells_absent_from_wrong() {
        let doc = Doc(serde_json::json!({
            "aa:bb:cc:dd:ee:ff": {"ap_password": "x", "pending_password": 5},
            "11:22:33:44:55:66": "oops"
        }));
        assert_eq!(
            doc.text("aa:bb:cc:dd:ee:ff", "ap_password").unwrap(),
            Some("x")
        );
        assert_eq!(doc.text("aa:bb:cc:dd:ee:ff", "device_id").unwrap(), None);
        assert_eq!(doc.text("00:00:00:00:00:00", "ap_password").unwrap(), None);
        assert!(doc.text("aa:bb:cc:dd:ee:ff", "pending_password").is_err());
        assert!(doc.text("11:22:33:44:55:66", "ap_password").is_err());
        assert!(Doc(Value::Null).text("aa", "b").is_err());
    }

    fn private_tempdir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
        dir
    }

    #[test]
    fn a_lock_is_removed_when_it_is_still_ours() {
        let dir = private_tempdir();
        let store = dir.path().join("s.yaml");
        let lock = Lock::take(&store).expect("lock");
        assert!(dir.path().join("s.yaml.lock").exists());
        drop(lock);
        assert!(!dir.path().join("s.yaml.lock").exists());
    }

    #[test]
    fn a_replaced_lock_survives_the_drop_of_the_old_one() {
        let dir = private_tempdir();
        let store = dir.path().join("s.yaml");
        let lock = Lock::take(&store).expect("lock");
        let path = dir.path().join("s.yaml.lock");
        // The successor is made while the old lock still exists and renamed over it, so the
        // filesystem cannot hand it the old inode number (ext4 and tmpfs reuse freed ones).
        let successor = dir.path().join("successor");
        fs::write(&successor, "99999\n").expect("a successor's lock");
        fs::rename(&successor, &path).expect("replace by hand");
        drop(lock);
        assert_eq!(fs::read_to_string(&path).expect("kept"), "99999\n");
    }

    #[test]
    fn taking_the_lock_refuses_a_group_writable_directory() {
        let dir = private_tempdir();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o770)).expect("chmod");
        let err = Lock::take(&dir.path().join("s.yaml"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("mode 0770"), "{err}");
        assert!(!dir.path().join("s.yaml.lock").exists());
    }

    #[test]
    fn a_group_writable_directory_is_refused() {
        let dir = private_tempdir();
        assert!(private_dir(dir.path()).is_ok());
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o770)).expect("chmod");
        let err = private_dir(dir.path()).unwrap_err().to_string();
        assert!(err.contains("mode 0770"), "{err}");
        assert!(err.contains("chmod go-w"), "{err}");
        assert!(err.ends_with("(nothing was stored or written)"), "{err}");
    }

    #[test]
    fn a_file_is_not_a_store_directory() {
        let dir = private_tempdir();
        let file = dir.path().join("f");
        fs::write(&file, "").expect("file");
        assert!(private_dir(&file).is_err());
    }

    #[test]
    fn a_bare_file_name_has_the_current_directory() {
        assert_eq!(store_dir(Path::new("s.yaml")), Path::new("."));
        assert_eq!(store_dir(Path::new("a/s.yaml")), Path::new("a"));
    }

    #[test]
    fn a_document_does_not_show_its_values() {
        let doc = Doc(serde_json::json!({"aa": {"ap_password": "secretvalue"}}));
        assert!(!format!("{doc:?}").contains("secretvalue"));
    }
}

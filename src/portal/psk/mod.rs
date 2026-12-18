//! `portal psk`: give one board its own setup-portal password (ADR-014).
//!
//! The run order is `portal-psk.sh`'s, with four fixes: a failed sops decrypt is an error (only a
//! key absent from the decrypted document means "no pending password"); "not ignored" is told apart
//! from "git missing"; a board sector that matches neither the pending nor the stored password is
//! said so; and the store is back to mode 600 after every sops write.
//!
//! 1. Local checks, no board: the store is git-ignored, the `portal_psk` row of the local table
//!    has size 0x1000, the port is strict.
//! 2. A private temp directory (older ones of this command are swept).
//! 3. `espflash board-info`: the MAC is the store key.
//! 4. Unless `--no-board-table`: the board's own table at 0x8000 has the same row.
//! 5. The password and the 4096-byte sector, in-process.
//! 6. The store lock; the store is made private, or created.
//! 7. A leftover `pending_password` is reconciled with the board's sector.
//! 8. `device_id` and `pending_password` are stored and read back.
//! 9. The write and the read-back of the sector.
//! 10. `ap_password` is stored and read back; `pending_password` goes.
//!
//! Exit 3 is defined by state: a usable `pending_password` is on file at the failure, this run's
//! (every failure from its write onwards) or an earlier run's (every failure of its reconciliation),
//! so the next run reconciles it. Exit 1 means none was stored or found yet (a leftover counts only
//! once reconciliation has read it), or this board's `pending_password` or `ap_password` is not a
//! usable password: the next run cannot reconcile until it is corrected. The exit code of espflash or sops is never
//! passed on. The password lives in a [`Psk`], reaches sops on stdin only, and every captured line
//! of a child is shown with all known passwords replaced by `***`.

mod flash;
mod record;
mod store;

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, anyhow, bail};
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use super::PortalError;
use crate::bench_http::safe;
use crate::board::{self, Os, format_id, shell_quote};
use crate::cli::PortalPskArgs;
use crate::fleet::StdoutWrite;
use crate::partitions::{self, PartitionError};
use flash::Espflash;
use record::{Psk, SECTOR_LEN};
use store::{Doc, Lock, Store};

const PARTITION_LABEL: &str = "portal_psk";
const DEFAULT_TABLE: &str = "partitions.csv";
const DEFAULT_STORE: &str = "shared-secrets/portal-psk.yaml";
/// Where a board of the ESP-IDF tier keeps its partition table, and how much of it espflash reads.
const BOARD_TABLE_ADDR: u64 = 0x8000;
const BOARD_TABLE_LEN: u64 = 0xc00;
const TEMP_PREFIX: &str = "rustyfarian-portal-psk-";
/// A directory of this command older than this was left by a run that never cleaned up.
const STALE_AFTER: Duration = Duration::from_secs(60 * 60);
/// Longest piece of a child's output that is shown.
const MAX_TOOL_TEXT: usize = 500;

const FIELD_AP: &str = "ap_password";
const FIELD_PENDING: &str = "pending_password";
const FIELD_ID: &str = "device_id";

// ---- secrets and child output ---------------------------------------------------------------

/// Every password this run knows of. Child output is shown only after [`Redactor::scrub`].
#[derive(Default)]
struct Redactor {
    values: RefCell<Vec<String>>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Redactor(***)")
    }
}

impl Redactor {
    /// Remembers a password, and its JSON-escaped form for tools that quote it.
    fn add(&self, secret: &str) {
        if secret.is_empty() {
            return;
        }
        let mut values = self.values.borrow_mut();
        values.push(secret.to_owned());
        let escaped = serde_json::to_string(secret)
            .ok()
            .and_then(|q| q.get(1..q.len() - 1).map(str::to_owned));
        if let Some(escaped) = escaped.filter(|e| e != secret) {
            values.push(escaped);
        }
    }

    fn scrub(&self, text: &str) -> String {
        let values = self.values.borrow();
        // Longest first, so a password that contains another is not left half-visible.
        let mut ordered: Vec<&String> = values.iter().collect();
        ordered.sort_by_key(|v| Reverse(v.len()));
        let mut out = text.to_owned();
        for value in ordered {
            out = out.replace(value.as_str(), "***");
        }
        out
    }
}

/// What a child printed, on one line, scrubbed, control characters shown as `?`, and cut to its
/// last [`MAX_TOOL_TEXT`] characters.
fn tool_said(bytes: &[u8], redact: &Redactor) -> String {
    let text = redact.scrub(&String::from_utf8_lossy(bytes));
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown = safe(&one_line);
    let count = shown.chars().count();
    if count <= MAX_TOOL_TEXT {
        return shown;
    }
    let tail: String = shown.chars().skip(count - MAX_TOOL_TEXT).collect();
    format!("...{tail}")
}

struct Captured {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Runs a child with stdin set explicitly (`input` on a pipe, else nothing) and both outputs
/// captured, so nothing it prints reaches the terminal unscrubbed.
fn run_tool(mut cmd: Command, input: Option<&[u8]>) -> io::Result<Captured> {
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        // A tool that exits before it reads its input says why itself; its status decides.
        let _ = stdin.write_all(bytes);
    }
    let out = child.wait_with_output()?;
    Ok(Captured {
        success: out.status.success(),
        stdout: out.stdout,
        stderr: out.stderr,
    })
}

// ---- files ----------------------------------------------------------------------------------

/// A new file, mode 600, with `contents`: the sector and the read-back files are the only
/// clear-text copies of the password on disk.
fn private_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(contents))
        .with_context(|| format!("cannot write {}", path.display()))
}

/// Removes directories of this command that a killed run left behind (a power cut skips every
/// cleanup). Only directories with this command's prefix, never a symlink.
fn sweep_stale(dir: &Path, max_age: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age > max_age);
        if meta.is_dir() && old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

// ---- the table ------------------------------------------------------------------------------

/// The `portal_psk` row, as numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sector {
    offset: u64,
    size: u64,
}

/// The `portal_psk` row of `table`; `whose` names the table in messages.
fn sector_of(table: &str, whose: &str) -> anyhow::Result<Sector> {
    let row = match partitions::locate(table, PARTITION_LABEL) {
        Ok(row) => row,
        Err(PartitionError::NoSuchLabel { .. }) => bail!("{whose} has no {PARTITION_LABEL} row"),
        Err(PartitionError::DuplicateLabel { .. }) => bail!(
            "{whose} lists {PARTITION_LABEL} more than once; refusing to guess which row is the sector"
        ),
        Err(e) => bail!("{whose}: {e}"),
    };
    // The same checks as `board erase-parts`: espflash rounds a write to whole 4 KiB sectors, so an
    // unaligned, zero-sized or 32-bit-overflowing row must never reach it.
    let region = partitions::resolve(PARTITION_LABEL, &row).map_err(|e| anyhow!("{whose}: {e}"))?;
    Ok(Sector {
        offset: region.offset,
        size: region.size,
    })
}

/// The local table's row, which must be one 0x1000 sector.
fn local_sector(table: Option<&Path>) -> anyhow::Result<Sector> {
    let path = table.unwrap_or(Path::new(DEFAULT_TABLE));
    let text = fs::read_to_string(path).map_err(|e| PartitionError::TableUnreadable {
        path: path.display().to_string(),
        reason: e.to_string(),
        hint: table.is_none(),
    })?;
    let sector = sector_of(&text, &path.display().to_string())?;
    if sector.size != SECTOR_LEN as u64 {
        bail!(
            "{} gives {PARTITION_LABEL} the size {:#x}; the record sector must be exactly {SECTOR_LEN:#x} (nothing was stored or written)",
            path.display(),
            sector.size
        );
    }
    Ok(sector)
}

// ---- the run --------------------------------------------------------------------------------

/// What the local checks found, before any board or store is touched.
struct Local {
    sector: Sector,
    port: PathBuf,
    store: PathBuf,
}

fn local_checks(args: &PortalPskArgs) -> anyhow::Result<Local> {
    let store = args
        .store
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_STORE));
    store::check_ignored(&store)?;
    // A missing directory is created private by the run itself; an existing one must already be.
    let dir = store::store_dir(&store);
    if dir.is_dir() {
        store::private_dir(&dir)?;
    }
    let sector = local_sector(args.partition_table.as_deref())?;
    let port = board::strict_port(
        args.port.as_deref(),
        std::env::var_os("ESPFLASH_PORT").as_deref(),
        Os::current(),
        &board::dev_dir(),
    )?;
    Ok(Local {
        sector,
        port,
        store,
    })
}

/// Ctrl-C, SIGTERM and SIGHUP (a closed terminal) set the returned flag; the run polls it between steps, so the temp directory
/// and the lock go on every way out. The conditional shutdown goes first: it looks at the flag
/// before the plain registration sets it, so the second signal ends the process at once even when a
/// child is stuck (and then nothing is cleaned up).
fn install_stop() -> anyhow::Result<Arc<AtomicBool>> {
    let flag = Arc::new(AtomicBool::new(false));
    for signal in [SIGINT, SIGTERM, SIGHUP] {
        signal_hook::flag::register_conditional_shutdown(signal, 128 + signal, Arc::clone(&flag))
            .context("cannot install the signal handler")?;
        signal_hook::flag::register(signal, Arc::clone(&flag))
            .context("cannot install the signal handler")?;
    }
    Ok(flag)
}

pub fn run(args: PortalPskArgs) -> anyhow::Result<ExitCode> {
    let local = local_checks(&args)?;
    if args.dry_run {
        dry_run(&args, &local)?;
        return Ok(ExitCode::SUCCESS);
    }
    let run = Run {
        args: &args,
        local,
        stop: install_stop()?,
        pending_on_file: Cell::new(false),
        redact: Redactor::default(),
    };
    match run.execute() {
        Ok(done) => {
            let mut out = io::stdout().lock();
            writeln!(out, "{done}").context(StdoutWrite("failed to write to stdout"))?;
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => Err(run.classify(&e).into()),
    }
}

struct Run<'a> {
    args: &'a PortalPskArgs,
    local: Local,
    stop: Arc<AtomicBool>,
    /// A usable `pending_password` is on file, this run's or an earlier one's: every failure while
    /// it is exits 3. Set when reconcile finds a usable leftover or this run stores its own, and
    /// cleared when the leftover is gone.
    pending_on_file: Cell<bool>,
    redact: Redactor,
}

impl Run<'_> {
    /// The exit class of a failure: 3 while a usable `pending_password` is on file (this run's or an
    /// earlier one's), else 1.
    fn classify(&self, err: &anyhow::Error) -> PortalError {
        let message = format!("{err:#}");
        if self.pending_on_file.get() {
            let note = if message.contains(FIELD_PENDING) {
                ""
            } else {
                "; a password stays on file as pending_password and the next run reconciles it"
            };
            PortalError::unknown_outcome(format!("{message}{note}"))
        } else {
            PortalError::refused(message)
        }
    }

    /// Stops the run when a signal came in; polled between steps.
    fn check(&self, before: &str) -> anyhow::Result<()> {
        if !self.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        if self.pending_on_file.get() {
            bail!("interrupted before {before}");
        }
        bail!("interrupted before {before}; nothing was written to the board")
    }

    /// Stops before `before` when the board on the port is not the one the run began with.
    fn same_board(
        &self,
        flash: &Espflash<'_>,
        mac: &str,
        device_id: &str,
        before: &str,
    ) -> anyhow::Result<()> {
        let port = self.local.port.display();
        let now = flash.mac().with_context(|| {
            format!("the board on {port} did not answer; stopped before {before}")
        })?;
        if now != mac {
            bail!(
                "the board on {port} is no longer {device_id}; stopped before {before} (it now answers with MAC {now}, not {mac})"
            );
        }
        Ok(())
    }

    /// Sets one store entry and reads it back. The pending entry is marked on file as soon as sops
    /// has written it, before a failed chmod or read-back can end the run: those no longer change
    /// the exit class.
    fn put(&self, store: &Store<'_>, mac: &str, field: &str, value: &str) -> anyhow::Result<()> {
        if let Err(failed) = store.set(mac, field, value) {
            if failed.written && field == FIELD_PENDING {
                self.pending_on_file.set(true);
            }
            return Err(failed.error);
        }
        if field == FIELD_PENDING {
            self.pending_on_file.set(true);
        }
        store.verify(mac, field, value)
    }

    /// A password of the store; remembered for scrubbing before it is checked.
    fn secret(&self, doc: &Doc, mac: &str, field: &str) -> anyhow::Result<Option<Psk>> {
        let Some(text) = doc.text(mac, field)? else {
            return Ok(None);
        };
        self.redact.add(text);
        Psk::new(text.to_owned()).map(Some).map_err(|e| {
            anyhow!(
                "the {field} of {mac} in {} is not a usable portal password ({e}); correct or remove it first (nothing was stored or written)",
                self.local.store.display()
            )
        })
    }

    fn execute(&self) -> anyhow::Result<String> {
        let sector_at = self.local.sector.offset;
        let shown_at = format!("{sector_at:#x}");
        let store_shown = self.local.store.display();

        sweep_stale(&std::env::temp_dir(), STALE_AFTER);
        let work = tempfile::Builder::new()
            .prefix(TEMP_PREFIX)
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .context("cannot make a private temp directory; nothing was stored or written")?;
        let flash = Espflash {
            port: &self.local.port,
            chip: self.args.chip,
            redact: &self.redact,
        };

        self.check("reading the board")?;
        let mac = flash.mac().with_context(|| {
            format!(
                "could not read the board on {}; is it attached and not held by a monitor? (nothing was stored or written)",
                self.local.port.display()
            )
        })?;
        let suffix = board::device_suffix(&mac, self.args.id_mac)?;
        let device_id = format_id(self.args.prefix.as_deref(), &suffix);
        eprintln!(
            "Board {device_id} (MAC {mac}) on {}",
            self.local.port.display()
        );

        if !self.args.no_board_table {
            self.check("reading the board's partition table")?;
            self.check_board_table(&flash, work.path())?;
        }

        let psk = Psk::generate()
            .map_err(|_| anyhow!("the random source failed; nothing was stored or written"))?;
        self.redact.add(psk.expose());
        let sector = record::sector(&psk).map_err(|e| {
            anyhow!("the record encoder refused the generated password ({e}); nothing was stored or written")
        })?;
        // The encoder's output must read back as the password it was made from.
        if !record::parse(&sector).is_ok_and(|p| p.expose() == psk.expose()) {
            bail!(
                "the record encoder's sector does not read back as the password; nothing was stored or written"
            );
        }
        let sector_file = work.path().join("psk-record.bin");
        private_file(&sector_file, &sector)?;

        self.check("taking the store lock")?;
        // Declared after `work`, so the lock goes first.
        let _lock = Lock::take(&self.local.store)?;
        let store = Store::new(&self.local.store, &self.redact);
        store.prepare()?;

        self.reconcile(&store, &flash, &mac, &device_id, work.path())?;

        self.check("storing the device id")?;
        self.put(&store, &mac, FIELD_ID, &device_id).with_context(|| {
            format!("could not record the device id {device_id} in {store_shown}; nothing was written to the board")
        })?;
        self.check("storing the password")?;
        self.put(&store, &mac, FIELD_PENDING, psk.expose())
            .with_context(|| {
                format!("could not store the password in {store_shown}; nothing was written to the board")
            })?;

        self.check("the write")?;
        self.same_board(
            &flash,
            &mac,
            &device_id,
            "the write; the new password stays on file as pending_password and the next run drops it",
        )?;
        eprintln!("Writing the portal PSK record at {shown_at}...");
        flash.write(sector_at, &sector_file).with_context(|| {
            format!("the write to {shown_at} failed; the board holds its previous password (ap_password) or none, and the new one stays on file as pending_password until the next run")
        })?;

        self.check("reading the sector back")?;
        let after = work.path().join("board-after.bin");
        private_file(&after, &[])?;
        flash
            .read(sector_at, SECTOR_LEN as u64, &after)
            .with_context(|| {
                format!("the sector at {shown_at} could not be read back; the new password stays on file as pending_password and the next run reconciles it")
            })?;
        let read_back =
            fs::read(&after).with_context(|| format!("cannot read {}", after.display()))?;
        if read_back.as_slice() != sector.as_slice() {
            bail!(
                "the sector read back from {shown_at} differs from the record; the previous password stays as ap_password and the new one as pending_password until the next run"
            );
        }

        self.check("storing the password as ap_password")?;
        self.same_board(
            &flash,
            &mac,
            &device_id,
            "storing the password as ap_password; it stays on file as pending_password and the next run reconciles it",
        )?;
        self.put(&store, &mac, FIELD_AP, psk.expose()).context(
            "the board holds the new password, but it could not be stored as ap_password; it stays on file as pending_password and the next run promotes it",
        )?;
        store.unset(&mac, FIELD_PENDING).with_context(|| {
            format!("the new password is stored as ap_password, but pending_password could not be removed from {store_shown}; the next run drops it")
        })?;
        self.pending_on_file.set(false);

        Ok(format!(
            "Portal PSK for {device_id} (MAC {mac}) written at {shown_at}, read back and stored in {store_shown}; it replaces any earlier password for this board."
        ))
    }

    /// The board's own table must hold the same `portal_psk` row as the local one.
    fn check_board_table(&self, flash: &Espflash<'_>, work: &Path) -> anyhow::Result<()> {
        let table = work.join("table.bin");
        let csv = work.join("table.csv");
        private_file(&table, &[])?;
        flash
            .read(BOARD_TABLE_ADDR, BOARD_TABLE_LEN, &table)
            .with_context(|| {
                format!("could not read the partition table at {BOARD_TABLE_ADDR:#x}; nothing was stored or written")
            })?;
        flash.table_to_csv(&table, &csv).context(
            "the board has no readable partition table; flash its partition table first (nothing was stored or written)",
        )?;
        let text =
            fs::read_to_string(&csv).with_context(|| format!("cannot read {}", csv.display()))?;
        let want = self.local.sector;
        let found = sector_of(&text, "the board's partition table").map_err(|e| {
            anyhow!("{e}; flash its partition table first (nothing was stored or written)")
        })?;
        if found != want {
            bail!(
                "the board's {PARTITION_LABEL} is at {:#x} (size {:#x}), not {:#x} (size {:#x}); flash its partition table first (nothing was stored or written)",
                found.offset,
                found.size,
                want.offset,
                want.size
            );
        }
        Ok(())
    }

    /// A pending password left by an interrupted run is either on the board or nowhere: promote it
    /// when the board's sector holds it, else drop it.
    fn reconcile(
        &self,
        store: &Store<'_>,
        flash: &Espflash<'_>,
        mac: &str,
        device_id: &str,
        work: &Path,
    ) -> anyhow::Result<()> {
        let store_shown = self.local.store.display();
        let (pending, stored) = {
            let doc = store.read().with_context(|| {
                format!("could not read {store_shown}; nothing was stored or written")
            })?;
            (
                self.secret(&doc, mac, FIELD_PENDING)?,
                self.secret(&doc, mac, FIELD_AP)?,
            )
        };
        let Some(pending) = pending else {
            return Ok(());
        };
        if record::sector(&pending).is_err() {
            bail!("the pending password from an earlier run does not encode; nothing was changed");
        }
        // A usable leftover is on file from here on: every failure exits 3 until it is gone.
        self.pending_on_file.set(true);

        let what = "reconciling the earlier run's pending password; nothing was changed";
        self.check(what)?;
        self.same_board(flash, mac, device_id, what)?;
        let before = work.join("board-before.bin");
        private_file(&before, &[])?;
        flash
            .read(self.local.sector.offset, SECTOR_LEN as u64, &before)
            .context("a pending password from an earlier run is on file, but the board sector could not be read; nothing was changed")?;
        let on_board =
            fs::read(&before).with_context(|| format!("cannot read {}", before.display()))?;
        let holds =
            |psk: &Psk| record::sector(psk).is_ok_and(|s| s.as_slice() == on_board.as_slice());

        if holds(&pending) {
            self.put(store, mac, FIELD_AP, pending.expose()).context(
                "could not promote the earlier run's password, which the board holds; it stays on file as pending_password",
            )?;
            eprintln!(
                "An earlier run had written its password to the board; it is now the stored ap_password."
            );
        } else {
            eprintln!("An earlier run did not reach the board; its pending password is dropped.");
            if !stored.as_ref().is_some_and(holds) {
                eprintln!(
                    "note: the sector on the board matches neither that pending password nor the stored ap_password; this run's password replaces whatever the board holds"
                );
            }
        }
        store.unset(mac, FIELD_PENDING).with_context(|| {
            format!("could not drop the earlier run's pending password from {store_shown}; nothing was written to the board")
        })?;
        self.pending_on_file.set(false);
        Ok(())
    }
}

// ---- dry run --------------------------------------------------------------------------------

/// The local checks have passed. Prints each step the run would take; touches neither the board,
/// sops nor the store, and makes no password.
fn dry_run(args: &PortalPskArgs, local: &Local) -> anyhow::Result<()> {
    let redact = Redactor::default();
    let store = Store::new(&local.store, &redact);
    let port = local.port.as_path();
    let at = local.sector.offset;
    let work = Path::new("<work>");
    let table = work.join("table.bin");
    let csv = work.join("table.csv");
    let record = work.join("psk-record.bin");
    let after = work.join("board-after.bin");
    let id = format_id(args.prefix.as_deref(), "<4 hex digits of the MAC>");

    let mut out = io::stdout().lock();
    let mut line = |text: String| {
        writeln!(out, "[dry-run] {text}").context(StdoutWrite("failed to write to stdout"))
    };
    let command_line = |program: &str, argv: Vec<std::ffi::OsString>| {
        let shown: Vec<String> = argv
            .iter()
            .map(|a| shell_quote(&a.to_string_lossy()))
            .collect();
        format!("{program} {}", shown.join(" "))
    };
    let tool = |program: &str, argv: Vec<std::ffi::OsString>| {
        format!("would run: {}", command_line(program, argv))
    };
    let entry = |field: &str| store::index("<MAC>", field);

    line(format!(
        "{} is git-ignored, or outside a git work tree",
        local.store.display()
    ))?;
    line(format!(
        "{PARTITION_LABEL} is at {at:#x}, size {:#x}, in the local partition table",
        local.sector.size
    ))?;
    line(format!("port {}", port.display()))?;
    line(tool("espflash", flash::board_info_args(port)))?;
    line(format!(
        "  the MAC names the store entry; the device id is {id}"
    ))?;
    if args.no_board_table {
        line("--no-board-table: the board's partition table is not read".to_string())?;
    } else {
        line(tool(
            "espflash",
            flash::read_flash_args(args.chip, port, BOARD_TABLE_ADDR, BOARD_TABLE_LEN, &table),
        ))?;
        line(tool("espflash", flash::to_csv_args(&table, &csv)))?;
        line(format!(
            "  the board's table must have {PARTITION_LABEL} at {at:#x}, size {:#x}",
            local.sector.size
        ))?;
    }
    line(format!(
        "a lock {}.lock is taken for the run",
        local.store.display()
    ))?;
    line(format!(
        "if {} is missing, it is created as an empty store: {}",
        local.store.display(),
        command_line("sops", store.encrypt_args())
    ))?;
    line(tool("sops", store.decrypt_args()))?;
    line(format!(
        "  a leftover {FIELD_PENDING} is compared with the board's sector at {at:#x}: kept as {FIELD_AP} on a match, else dropped"
    ))?;
    line(tool("sops", store.set_args(&entry(FIELD_ID))))?;
    line(tool("sops", store.set_args(&entry(FIELD_PENDING))))?;
    line("  the password goes on stdin, never on the command line".to_string())?;
    line(tool("espflash", flash::board_info_args(port)))?;
    line(tool(
        "espflash",
        flash::write_bin_args(args.chip, port, at, &record),
    ))?;
    line(tool(
        "espflash",
        flash::read_flash_args(args.chip, port, at, SECTOR_LEN as u64, &after),
    ))?;
    line("  the sector read back must equal the record".to_string())?;
    line(tool("espflash", flash::board_info_args(port)))?;
    line(tool("sops", store.set_args(&entry(FIELD_AP))))?;
    line(tool("sops", store.unset_args(&entry(FIELD_PENDING))))?;
    line(format!(
        "nothing was stored or written: the board and {} are untouched",
        local.store.display()
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_redactor_replaces_every_known_password_and_its_json_form() {
        let redact = Redactor::default();
        redact.add("Abcd1234Efgh");
        redact.add("with\"quote\\x");
        redact.add("");
        let said = redact.scrub("a Abcd1234Efgh b \"with\\\"quote\\\\x\" c with\"quote\\x");
        assert_eq!(said, "a *** b \"***\" c ***");
    }

    #[test]
    fn the_longer_password_goes_first() {
        let redact = Redactor::default();
        redact.add("secret12");
        redact.add("secret12secret34");
        assert_eq!(redact.scrub("x secret12secret34 y"), "x *** y");
    }

    #[test]
    fn debug_shows_no_value() {
        let redact = Redactor::default();
        redact.add("secretvalue");
        assert!(!format!("{redact:?}").contains("secretvalue"));
        let doc = format!("{:?}", Psk::new("secretvalue".to_owned()).unwrap());
        assert!(!doc.contains("secretvalue"));
    }

    #[test]
    fn tool_text_is_one_scrubbed_line_with_a_cap() {
        let redact = Redactor::default();
        redact.add("secretvalue");
        assert_eq!(
            tool_said(b"boom\n secretvalue\x1b[0m\n", &redact),
            "boom ***?[0m"
        );
        let long = "x".repeat(2 * MAX_TOOL_TEXT);
        let said = tool_said(long.as_bytes(), &redact);
        assert_eq!(said.chars().count(), MAX_TOOL_TEXT + 3);
        assert!(said.starts_with("..."));
    }

    #[test]
    fn the_table_row_is_read_as_numbers() {
        let text =
            "nvs, data, nvs, 0x9000, 0x6000,\nportal_psk, data, undefined, 0x3a0000, 0x1000,\n";
        assert_eq!(
            sector_of(text, "t").unwrap(),
            Sector {
                offset: 0x3a0000,
                size: 0x1000
            }
        );
        assert!(
            sector_of("nvs, data, nvs, 0x9000, 0x6000,\n", "t")
                .unwrap_err()
                .to_string()
                .contains("has no portal_psk row")
        );
        let twice = "portal_psk,data,x,0x1000,0x1000,\nportal_psk,data,x,0x2000,0x1000,\n";
        assert!(
            sector_of(twice, "t")
                .unwrap_err()
                .to_string()
                .contains("more than once")
        );
        assert!(sector_of("portal_psk,data,x,0x1000,4K,\n", "t").is_err());
    }

    #[test]
    fn only_old_directories_of_this_command_are_swept() {
        let root = tempfile::tempdir().unwrap();
        let make = |name: &str, age: Duration| {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            let when = SystemTime::now() - age;
            fs::File::open(&dir).unwrap().set_modified(when).unwrap();
            dir
        };
        let two_hours = Duration::from_secs(2 * 3600);
        let old = make("rustyfarian-portal-psk-old", two_hours);
        let fresh = make("rustyfarian-portal-psk-fresh", Duration::from_secs(60));
        let other = make("someone-elses-dir", two_hours);
        sweep_stale(root.path(), STALE_AFTER);
        assert!(!old.exists());
        assert!(fresh.exists());
        assert!(other.exists());
    }
}

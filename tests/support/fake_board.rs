//! A stateful fake `espflash` and a fake `sops` for `portal psk`, on PATH of the binary under test.
//!
//! The board is a directory: `mac`, `table` (the partition table as CSV text, which stands for the
//! binary a real board holds) and `psk` (the 4096-byte sector). The store is a plain db file of
//! `mac<TAB>field<TAB>value` lines that the fake sops sets, unsets and prints as JSON; the store file
//! the CLI names only has to exist. Values in the db are letters, digits and dashes (no tabs, no
//! quotes). The logs hold argv only: the fake sops never logs stdin, and `seen` (state, not a log)
//! remembers every password a fake was handed so a test can look for it in the output.
//!
//! Switches, all environment variables of the binary under test:
//!
//! | variable | effect |
//! |:--|:--|
//! | `FAKE_SWAP_AFTER=n` | `board-info` answers with `FAKE_SWAP_MAC` from call n+1 on |
//! | `FAKE_CHIP=esp32c6` | espflash refuses a `--chip` that differs |
//! | `FAKE_PSK_WRITE_FAIL=1`, `FAKE_PSK_WRITE_CORRUPT=1`, `FAKE_WRITE_DELAY=s` | the sector write |
//! | `FAKE_PSK_READ_FAIL=1` | every read of the sector fails |
//! | `FAKE_ECHO_STDOUT`, `FAKE_ECHO_STDERR`, `FAKE_ECHO_SECTOR=1` | espflash prints the text, or the password in the sector it is given |
//! | `FAKE_SOPS_FAIL_SET=1` or a field | `sops set` fails (for that field) |
//! | `FAKE_SOPS_FAIL_UNSET=1` | `sops unset` fails (after counting the call) |
//! | `FAKE_SOPS_LOCK_AFTER_SET=field` | after setting that field, the store gets the immutable flag (`chflags uchg`, macOS), so the CLI's chmod fails |
//! | `FAKE_SOPS_SYMLINK_AFTER_SET=field` | after setting that field, the store is replaced by a symlink to the db (a swap after the CLI's check) |
//! | `FAKE_SOPS_IGNORE_SET=field` | `sops set` succeeds and stores nothing |
//! | `FAKE_SOPS_FAIL_DECRYPT=n` | `sops decrypt` fails from its n-th call on |
//! | `FAKE_SOPS_GARBAGE=1` | `sops decrypt` prints the db, not JSON |
//! | `FAKE_SOPS_FAIL_ENCRYPT=1`, `FAKE_SOPS_RESET_MODE=1` | the in-place encryption fails; every write leaves mode 644 |
//! | `FAKE_SOPS_ECHO=text`, `FAKE_SOPS_ECHO_STDIN=1` | a failing sops prints the text, and the value it was given |
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use std::process::Command;

use tempfile::TempDir;

pub const MAC: &str = "40:4c:ca:00:ab:cc";
pub const TWIN_MAC: &str = "40:4c:ca:01:ab:cc";
pub const SWAP_MAC: &str = "40:4c:ca:00:00:01";
pub const PORT: &str = "/dev/fake-port";
/// MAC 40:4c:ca:00:ab:cc with the softap rule (byte 5 plus one), and the prefix `rgb-clock`.
pub const DEVICE_ID: &str = "rgb-clock-abcd";
pub const OLD: &str = "Oldpass0Oldpass0Oldpass0";
pub const MID: &str = "Midpass0Midpass0Midpass0";

/// What the consumer's `partitions.csv` and a migrated board both say.
pub const TABLE: &str = "nvs,data,nvs,0x9000,0x6000,\nphy_init,data,phy,0xf000,0x1000,\nfactory,app,factory,0x10000,0x300000,\nportal_psk,data,undefined,0x3a0000,0x1000,\n";

const ESPFLASH: &str = r#"#!/bin/sh
export LC_ALL=C
sub="$1"
shift
printf '%s %s\n' "$sub" "$*" >> "$FAKE_ESPFLASH_LOG"
if [ "$ESPFLASH_SKIP_UPDATE_CHECK" != true ]; then
    echo "fake espflash: the update check is on" >&2
    exit 98
fi
chip=""
out=""
n=0
while [ $# -gt 0 ]; do
    case "$1" in
        --chip) chip="$2"; shift 2 ;;
        --port) shift 2 ;;
        -o) out="$2"; shift 2 ;;
        --to-csv) shift ;;
        *) n=$((n + 1)); eval "a$n=\$1"; shift ;;
    esac
done
if [ -n "$chip" ] && [ -n "$FAKE_CHIP" ] && [ "$chip" != "$FAKE_CHIP" ]; then
    echo "fake espflash: the board is a $FAKE_CHIP, not a $chip" >&2
    exit 1
fi
[ -z "$FAKE_ECHO_STDOUT" ] || printf '%s\n' "$FAKE_ECHO_STDOUT"
[ -z "$FAKE_ECHO_STDERR" ] || printf '%s\n' "$FAKE_ECHO_STDERR" >&2
psk_addr="${FAKE_PSK_ADDR:-0x3a0000}"
case "$sub" in
    read-flash|write-bin) printf 'espflash %s %s\n' "$sub" "$a1" >> "$FAKE_ORDER" ;;
    *) printf 'espflash %s\n' "$sub" >> "$FAKE_ORDER" ;;
esac
blank() { head -c "$(($1))" /dev/zero | tr '\0' '\377' > "$2"; }
case "$sub" in
    board-info)
        count=$(( $(cat "$FAKE_BOARD/info-count" 2>/dev/null || echo 0) + 1 ))
        echo "$count" > "$FAKE_BOARD/info-count"
        mac=$(cat "$FAKE_BOARD/mac")
        if [ -n "$FAKE_SWAP_AFTER" ] && [ "$count" -gt "$FAKE_SWAP_AFTER" ]; then
            mac="${FAKE_SWAP_MAC:-40:4c:ca:00:00:01}"
        fi
        printf 'Chip type:         %s (revision v0.0)\nMAC address:       %s\n' "${FAKE_CHIP:-esp32c3}" "$mac"
        ;;
    read-flash)
        case "$a1" in
            0x8000)
                if [ -f "$FAKE_BOARD/table" ]; then cp "$FAKE_BOARD/table" "$a3"; else blank "$a2" "$a3"; fi
                ;;
            "$psk_addr")
                [ "$FAKE_PSK_READ_FAIL" != 1 ] || { echo "fake espflash: read failed" >&2; exit 1; }
                if [ -f "$FAKE_BOARD/psk" ]; then cp "$FAKE_BOARD/psk" "$a3"; else blank "$a2" "$a3"; fi
                ;;
            *) echo "fake espflash: unexpected read at $a1" >&2; exit 99 ;;
        esac
        ;;
    write-bin)
        case "$a1" in
            "$psk_addr")
                len=$(od -An -tu1 -j5 -N1 "$a2" | tr -d ' ')
                psk=$(dd if="$a2" bs=1 skip=8 count="$len" 2>/dev/null)
                printf '%s\n' "$psk" >> "$FAKE_SEEN"
                if [ "$FAKE_ECHO_SECTOR" = 1 ]; then
                    printf 'wrote %s\n' "$psk"
                    printf 'wrote %s\n' "$psk" >&2
                fi
                [ -z "$FAKE_WRITE_DELAY" ] || sleep "$FAKE_WRITE_DELAY"
                [ "$FAKE_PSK_WRITE_FAIL" != 1 ] || { echo "fake espflash: write failed" >&2; exit 1; }
                if [ "$FAKE_PSK_WRITE_CORRUPT" = 1 ]; then
                    { printf 'X'; tail -c +2 "$a2"; } > "$FAKE_BOARD/psk"
                else
                    cp "$a2" "$FAKE_BOARD/psk"
                fi
                ;;
            *) echo "fake espflash: unexpected write at $a1" >&2; exit 99 ;;
        esac
        ;;
    partition-table)
        if [ -z "$(tr -d '\377\n\r ' < "$a1")" ]; then
            echo "fake espflash: not a partition table" >&2
            exit 1
        fi
        { echo '# ESP-IDF Partition Table'; echo '# Name,Type,SubType,Offset,Size,Flags'; tr -d ' ' < "$a1" | grep -v '^#' || true; } > "$out"
        ;;
    *)
        echo "fake espflash: unexpected subcommand $sub" >&2
        exit 99
        ;;
esac
"#;

const SOPS: &str = r#"#!/bin/sh
export LC_ALL=C
printf '%s\n' "$*" >> "$FAKE_SOPS_LOG"
db="$FAKE_SOPS_DB"
tab=$(printf '\t')
reset_mode() { [ "$FAKE_SOPS_RESET_MODE" != 1 ] || chmod 644 "$1"; }
fail() {
    [ -z "$FAKE_SOPS_ECHO" ] || printf '%s\n' "$FAKE_SOPS_ECHO" >&2
    [ "$FAKE_SOPS_ECHO_STDIN" != 1 ] || [ -z "$val" ] || printf 'value: %s\n' "$val" >&2
    printf 'fake sops: %s\n' "$1" >&2
    exit 1
}
parts() {
    mac=$(printf '%s' "$1" | awk -F'"' '{print $2}')
    field=$(printf '%s' "$1" | awk -F'"' '{print $4}')
}
val=""
case "$1" in
    set)
        store="$3"
        parts "$4"
        printf 'sops set %s\n' "$field" >> "$FAKE_ORDER"
        val=$(awk '{ sub(/^"/, ""); sub(/"$/, ""); print }')
        [ -f "$store" ] || fail "no such file $store"
        [ "$field" = device_id ] || printf '%s\n' "$val" >> "$FAKE_SEEN"
        case "$FAKE_SOPS_FAIL_SET" in
            "") ;;
            1) fail "set failed" ;;
            "$field") fail "set failed" ;;
        esac
        if [ "$FAKE_SOPS_IGNORE_SET" != "$field" ]; then
            touch "$db"
            awk -F'\t' -v m="$mac" -v f="$field" '!($1 == m && $2 == f)' "$db" > "$db.new"
            printf '%s\t%s\t%s\n' "$mac" "$field" "$val" >> "$db.new"
            mv "$db.new" "$db"
        fi
        reset_mode "$store"
        [ "$FAKE_SOPS_LOCK_AFTER_SET" != "$field" ] || chflags uchg "$store"
        if [ "$FAKE_SOPS_SYMLINK_AFTER_SET" = "$field" ]; then
            rm -f "$store"
            ln -s "$db" "$store"
        fi
        ;;
    decrypt)
        store="$4"
        echo 'sops decrypt' >> "$FAKE_ORDER"
        count=$(( $(cat "$db.decrypts" 2>/dev/null || echo 0) + 1 ))
        echo "$count" > "$db.decrypts"
        if [ -n "$FAKE_SOPS_FAIL_DECRYPT" ] && [ "$count" -ge "$FAKE_SOPS_FAIL_DECRYPT" ]; then
            fail "decrypt failed: no matching key"
        fi
        [ -f "$store" ] || fail "no such file $store"
        if [ "$FAKE_SOPS_GARBAGE" = 1 ]; then
            echo "not json:"
            cat "$db" 2>/dev/null
            exit 0
        fi
        if [ ! -s "$db" ]; then echo '{}'; exit 0; fi
        sort -s -t "$tab" -k1,1 "$db" | awk -F'\t' '
            BEGIN { printf "{" }
            { if ($1 != cur) { if (cur != "") printf "}"; if (n++) printf ","; printf "\"%s\":{", $1; cur = $1; first = 1 }
              if (!first) printf ","; first = 0; printf "\"%s\":\"%s\"", $2, $3 }
            END { if (cur != "") printf "}"; printf "}\n" }'
        ;;
    unset)
        store="$2"
        parts "$3"
        printf 'sops unset %s\n' "$field" >> "$FAKE_ORDER"
        [ -f "$store" ] || fail "no such file $store"
        [ "$FAKE_SOPS_FAIL_UNSET" != 1 ] || fail "unset failed"
        [ -s "$db" ] || fail "key not found"
        before=$(wc -l < "$db")
        awk -F'\t' -v m="$mac" -v f="$field" '!($1 == m && $2 == f)' "$db" > "$db.new"
        mv "$db.new" "$db"
        after=$(wc -l < "$db")
        [ "$before" != "$after" ] || fail "key not found"
        reset_mode "$store"
        ;;
    --encrypt)
        [ "$FAKE_SOPS_FAIL_ENCRYPT" != 1 ] || fail "encrypt failed"
        [ -f "$3" ] || fail "no such file $3"
        reset_mode "$3"
        ;;
    *)
        echo "fake sops: unexpected $*" >&2
        exit 99
        ;;
esac
"#;

/// The binary under test, a clean environment, and the two fakes.
pub struct Rig {
    _root: TempDir,
    pub root: PathBuf,
    pub bin: PathBuf,
    pub board: PathBuf,
    pub dev: PathBuf,
    /// `TMPDIR` of the binary: where its private directory goes.
    pub tmp: PathBuf,
    /// The binary's working directory, with the consumer's `partitions.csv`.
    pub work: PathBuf,
    pub store: PathBuf,
    pub db: PathBuf,
    espflash_log: PathBuf,
    sops_log: PathBuf,
    seen: PathBuf,
    order: PathBuf,
}

/// What one run printed and how it ended.
pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    pub fn all(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }
}

fn script(path: &Path, text: &str) {
    fs::write(path, text).expect("write fake");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod fake");
}

impl Rig {
    pub fn new() -> Rig {
        let root = TempDir::new().expect("tempdir");
        // Canonical, so paths in logs match what the binary prints (macOS /var).
        let dir = fs::canonicalize(root.path()).expect("canonicalize");
        let rig = Rig {
            bin: dir.join("bin"),
            board: dir.join("board"),
            dev: dir.join("dev"),
            tmp: dir.join("tmp"),
            work: dir.join("work"),
            store: dir.join("work/store/portal-psk.yaml"),
            db: dir.join("sops-db"),
            espflash_log: dir.join("espflash.log"),
            sops_log: dir.join("sops.log"),
            seen: dir.join("seen"),
            order: dir.join("order"),
            root: dir,
            _root: root,
        };
        for d in [&rig.bin, &rig.board, &rig.dev, &rig.tmp, &rig.work] {
            fs::create_dir_all(d).expect("dir");
        }
        script(&rig.bin.join("espflash"), ESPFLASH);
        script(&rig.bin.join("sops"), SOPS);
        fs::write(rig.board.join("mac"), MAC).expect("mac");
        fs::write(rig.board.join("table"), TABLE).expect("table");
        fs::write(rig.work.join("partitions.csv"), TABLE).expect("partitions.csv");
        for f in [&rig.espflash_log, &rig.sops_log, &rig.seen, &rig.order] {
            fs::write(f, "").expect("log");
        }
        rig
    }

    /// `portal psk <args>` exactly as given, in the clean environment.
    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rustyfarian-cli"));
        c.args(["portal", "psk"])
            .args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("HOME", &self.root)
            .env("TMPDIR", &self.tmp)
            .env("RUSTYFARIAN_DEV_DIR", &self.dev)
            .env("FAKE_BOARD", &self.board)
            .env("FAKE_ESPFLASH_LOG", &self.espflash_log)
            .env("FAKE_SOPS_LOG", &self.sops_log)
            .env("FAKE_SOPS_DB", &self.db)
            .env("FAKE_SEEN", &self.seen)
            .env("FAKE_ORDER", &self.order)
            .current_dir(&self.work);
        c
    }

    /// The usual flags (chip, store, port, prefix) plus `extra`.
    pub fn std_cmd(&self, extra: &[&str]) -> Command {
        let store = self.store.display().to_string();
        let mut args = vec![
            "--chip",
            "c3",
            "--store",
            &store,
            "--port",
            PORT,
            "--prefix",
            "rgb-clock",
        ];
        args.extend_from_slice(extra);
        self.cmd(&args)
    }

    pub fn finish(&self, mut cmd: Command) -> Out {
        let out = Rig::collect(cmd.output().expect("run the binary"));
        self.assert_no_leak(&out);
        out
    }

    /// Exit code (-1 for a signal) and both streams as text.
    pub fn collect(out: std::process::Output) -> Out {
        Out {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }

    /// `std_cmd(extra)`, run, and checked: no password anywhere it must not be.
    pub fn go(&self, extra: &[&str]) -> Out {
        self.finish(self.std_cmd(extra))
    }

    pub fn go_env(&self, extra: &[&str], envs: &[(&str, &str)]) -> Out {
        let mut c = self.std_cmd(extra);
        for (k, v) in envs {
            c.env(k, v);
        }
        self.finish(c)
    }

    // ---- what the fakes saw --------------------------------------------------------------

    pub fn espflash_log(&self) -> String {
        fs::read_to_string(&self.espflash_log).unwrap_or_default()
    }

    pub fn sops_log(&self) -> String {
        fs::read_to_string(&self.sops_log).unwrap_or_default()
    }

    /// One line per call of either fake, in the order they happened: `espflash write-bin 0x3a0000`,
    /// `sops set pending_password`.
    pub fn order(&self) -> Vec<String> {
        fs::read_to_string(&self.order)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    pub fn clear_logs(&self) {
        for f in [&self.espflash_log, &self.sops_log, &self.order] {
            fs::write(f, "").expect("clear log");
        }
        let _ = fs::remove_file(self.board.join("info-count"));
        let _ = fs::remove_file(self.root.join("sops-db.decrypts"));
    }

    /// Every password a fake was handed, in the db now, or on the board now or when seeded.
    pub fn secrets(&self) -> Vec<String> {
        let mut found: Vec<String> = fs::read_to_string(&self.seen)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect();
        for line in fs::read_to_string(&self.db).unwrap_or_default().lines() {
            let mut cols = line.split('\t');
            if let (Some(_), Some(field), Some(value)) = (cols.next(), cols.next(), cols.next())
                && field != "device_id"
            {
                found.push(value.to_owned());
            }
        }
        found.extend(self.board_psk());
        found.sort();
        found.dedup();
        found
    }

    pub fn assert_no_leak(&self, out: &Out) {
        let logs = [
            ("stdout", out.stdout.clone()),
            ("stderr", out.stderr.clone()),
            ("espflash argv log", self.espflash_log()),
            ("sops argv log", self.sops_log()),
            ("call order", self.order().join("\n")),
        ];
        for secret in self.secrets() {
            for (name, text) in &logs {
                assert!(
                    !text.contains(&secret),
                    "a password appeared in the {name}:\n{text}"
                );
            }
        }
    }

    // ---- the board and the store ----------------------------------------------------------

    pub fn set_mac(&self, mac: &str) {
        fs::write(self.board.join("mac"), mac).expect("mac");
    }

    pub fn set_board_table(&self, csv: Option<&str>) {
        let path = self.board.join("table");
        match csv {
            Some(text) => fs::write(path, text).expect("table"),
            None => {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// The sector exactly as the record format lays it out, written independently of the CLI.
    pub fn sector(psk: &str) -> Vec<u8> {
        let mut rec = vec![0u8; 76];
        rec[..4].copy_from_slice(b"RCPK");
        rec[4] = 1;
        rec[5] = u8::try_from(psk.len()).expect("length");
        rec[8..8 + psk.len()].copy_from_slice(psk.as_bytes());
        let crc = crc32(&rec[..72]);
        rec[72..].copy_from_slice(&crc.to_le_bytes());
        let mut sector = vec![0xFFu8; 4096];
        sector[..76].copy_from_slice(&rec);
        sector
    }

    pub fn put_board_psk(&self, psk: Option<&str>) {
        let path = self.board.join("psk");
        match psk {
            Some(p) => {
                fs::write(path, Rig::sector(p)).expect("sector");
                self.remember(p);
            }
            None => {
                let _ = fs::remove_file(path);
            }
        }
    }

    pub fn board_sector(&self) -> Option<Vec<u8>> {
        fs::read(self.board.join("psk")).ok()
    }

    /// The password in the board's sector, when it holds a record.
    pub fn board_psk(&self) -> Option<String> {
        let sector = self.board_sector()?;
        if sector.len() < 8 || &sector[..4] != b"RCPK" {
            return None;
        }
        let len = usize::from(sector[5]);
        sector
            .get(8..8 + len)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    fn remember(&self, secret: &str) {
        let mut text = fs::read_to_string(&self.seen).unwrap_or_default();
        text.push_str(secret);
        text.push('\n');
        fs::write(&self.seen, text).expect("seen");
    }

    /// A store of mode 600 and its db: `ap` and `pending` for [`MAC`], and the board's sector.
    pub fn seed(&self, ap: Option<&str>, pending: Option<&str>, board: Option<&str>) {
        // Owner-only whatever the umask: the CLI refuses a group- or world-writable store directory.
        self.make_store_dir();
        fs::write(&self.store, "{}\n").expect("store");
        fs::set_permissions(&self.store, fs::Permissions::from_mode(0o600)).expect("chmod");
        let mut db = String::new();
        for (field, value) in [("ap_password", ap), ("pending_password", pending)] {
            if let Some(v) = value {
                db.push_str(&format!("{MAC}\t{field}\t{v}\n"));
                self.remember(v);
            }
        }
        fs::write(&self.db, db).expect("db");
        self.put_board_psk(board);
    }

    /// The store's directory, mode 700 (the umask of the test run does not matter).
    pub fn make_store_dir(&self) -> PathBuf {
        let dir = self.store.parent().expect("parent").to_path_buf();
        fs::create_dir_all(&dir).expect("store dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("chmod store dir");
        dir
    }

    pub fn db_get(&self, mac: &str, field: &str) -> Option<String> {
        fs::read_to_string(&self.db)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut c = l.split('\t');
                Some((c.next()?, c.next()?, c.next()?))
            })
            .find(|(m, f, _)| *m == mac && *f == field)
            .map(|(_, _, v)| v.to_owned())
    }

    pub fn ap(&self) -> Option<String> {
        self.db_get(MAC, "ap_password")
    }

    pub fn pending(&self) -> Option<String> {
        self.db_get(MAC, "pending_password")
    }

    pub fn store_mode(&self) -> u32 {
        fs::metadata(&self.store)
            .expect("store")
            .permissions()
            .mode()
            & 0o777
    }

    /// A port the binary's scan finds (`cu.usbmodemN` on macOS, `ttyACMN` on Linux).
    pub fn add_port(&self, n: u8) {
        let name = if cfg!(target_os = "macos") {
            format!("cu.usbmodem{n}")
        } else {
            format!("ttyACM{n}")
        };
        fs::write(self.dev.join(name), "").expect("port");
    }

    /// Names of the private directories of the command in the binary's `TMPDIR`.
    pub fn leftover_dirs(&self) -> Vec<String> {
        fs::read_dir(&self.tmp)
            .expect("tmp")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("rustyfarian-portal-psk-"))
            .collect()
    }

    /// Files next to the store that a run must not leave: its lock and the lock's private file.
    pub fn lock_files(&self) -> Vec<String> {
        let dir = self.store.parent().expect("parent");
        fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.contains(".lock"))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

//! `portal psk` against the real `sops`, with a throwaway age identity made by `age-keygen` in a
//! temp directory and a rules file written there (nothing of the user's key or config is read).
//! The fake `espflash` of `fake_board` stands in for the board.
//!
//! What the fake sops cannot show is what the real one does: whether `sops set --value-stdin`,
//! `sops unset`, `sops --encrypt --in-place` and `sops decrypt --output-type json` take the
//! arguments the command gives them, and how an absent key differs from a failed decrypt. The
//! second is the point of ADR-014. With sops 3.13.3, `decrypt --extract` exits non-zero both for an
//! absent key (1, "component ... not found") and for a failed decrypt (128, "Failed to get the data
//! key"): the script treated every failure as absent, and the exit codes are no contract to lean
//! on. The whole decrypted document is: with the right key it succeeds and lacks the key, with a
//! wrong one it fails.
//!
//! Skipped, with a note on stderr, when `sops` or `age-keygen` is not on PATH (as
//! `wave_real_cargo.rs` gates on its cargo).

#![cfg(any(target_os = "macos", target_os = "linux"))]

#[path = "support/fake_board.rs"]
mod fake_board;

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use fake_board::*;

/// The directory of `name` on PATH, when it is there.
fn find_tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).find(|dir| dir.join(name).is_file())
}

/// A new age identity file in `dir`, and its public recipient.
fn age_identity(age_keygen: &Path, dir: &Path, name: &str) -> (PathBuf, String) {
    let file = dir.join(name);
    let out = Command::new(age_keygen)
        .arg("-o")
        .arg(&file)
        .output()
        .expect("age-keygen");
    assert!(out.status.success(), "age-keygen failed");
    let text = String::from_utf8_lossy(&out.stderr);
    let recipient = text
        .lines()
        .find_map(|l| l.strip_prefix("Public key: "))
        .expect("age-keygen names the public key")
        .trim()
        .to_owned();
    (file, recipient)
}

struct Real {
    rig: Rig,
    sops: PathBuf,
}

impl Real {
    /// `portal psk` with the real sops and the age identity in `key`.
    fn run(&self, key: &Path) -> Out {
        let mut c = self.rig.std_cmd(&[]);
        c.env("SOPS_AGE_KEY_FILE", key).env(
            "PATH",
            format!(
                "{}:{}:/usr/bin:/bin",
                self.rig.bin.display(),
                self.sops.parent().expect("dir").display()
            ),
        );
        self.rig.finish(c)
    }

    /// The real sops called by the test itself: `sops <before> <store> <after>`.
    fn sops(&self, key: &Path, before: &[&str], after: &[&str], stdin: Option<&str>) -> Output {
        let mut child = Command::new(&self.sops)
            .args(before)
            .arg(&self.rig.store)
            .args(after)
            .env_clear()
            .env("HOME", &self.rig.root)
            .env("SOPS_AGE_KEY_FILE", key)
            .current_dir(&self.rig.work)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sops");
        if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(text.as_bytes()).expect("stdin");
        }
        child.wait_with_output().expect("sops output")
    }

    fn doc(&self, key: &Path) -> serde_json::Value {
        let out = self.sops(key, &["decrypt", "--output-type", "json"], &[], None);
        assert!(
            out.status.success(),
            "decrypt failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("JSON")
    }

    /// Exit code and first stderr line of `decrypt --extract <index>`.
    fn extract(&self, key: &Path, index: &str) -> (Option<i32>, String) {
        let out = self.sops(key, &["decrypt", "--extract", index], &[], None);
        let said = String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("")
            .to_owned();
        (out.status.code(), said)
    }
}

fn text(doc: &serde_json::Value, field: &str) -> Option<String> {
    doc[MAC][field].as_str().map(str::to_owned)
}

#[test]
fn a_store_round_trip_against_real_sops() {
    let (Some(sops_dir), Some(age_dir)) = (find_tool("sops"), find_tool("age-keygen")) else {
        eprintln!("skipped: sops or age-keygen is not on PATH");
        return;
    };
    let rig = Rig::new();
    // The fake would shadow the real sops that the PATH below reaches.
    fs::remove_file(rig.bin.join("sops")).expect("remove the fake sops");
    let age_keygen = age_dir.join("age-keygen");
    let (key, recipient) = age_identity(&age_keygen, &rig.root, "age-identity.txt");
    let (other, _) = age_identity(&age_keygen, &rig.root, "age-other.txt");
    // The rules file beside the store: every file is encrypted to this one recipient.
    fs::write(
        rig.work.join(".sops.yaml"),
        format!("creation_rules:\n  - age: {recipient}\n"),
    )
    .expect("rules");
    let real = Real {
        sops: sops_dir.join("sops"),
        rig,
    };

    // 1. The first run creates the store (`--encrypt --in-place` of `{}`) and fills it.
    let out = real.run(&key);
    assert_eq!(out.code, 0, "{}", out.all());
    let first = real.rig.board_psk().expect("the board holds a record");
    let on_disk = fs::read_to_string(&real.rig.store).expect("store");
    assert!(
        on_disk.contains("ENC["),
        "the store is encrypted:\n{on_disk}"
    );
    assert!(
        !on_disk.contains(&first),
        "the password is not in the file in clear text"
    );
    assert_eq!(
        fs::metadata(&real.rig.store).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let doc = real.doc(&key);
    assert_eq!(text(&doc, "ap_password").as_deref(), Some(first.as_str()));
    assert_eq!(text(&doc, "device_id").as_deref(), Some(DEVICE_ID));
    assert!(doc[MAC].get("pending_password").is_none(), "{doc}");

    // 2. An absent key and a failed decrypt, side by side.
    let absent = real.extract(&key, &format!("[\"{MAC}\"][\"pending_password\"]"));
    let wrong_key = real.extract(&other, &format!("[\"{MAC}\"][\"ap_password\"]"));
    eprintln!(
        "decrypt --extract, absent key: exit {:?}: {}",
        absent.0, absent.1
    );
    eprintln!(
        "decrypt --extract, wrong key:  exit {:?}: {}",
        wrong_key.0, wrong_key.1
    );
    assert!(
        absent.0 != Some(0) && wrong_key.0 != Some(0),
        "--extract fails for an absent key and for a failed decrypt, so its failure cannot mean absent"
    );
    let whole = real.sops(&other, &["decrypt", "--output-type", "json"], &[], None);
    eprintln!(
        "decrypt --output-type json, wrong key: exit {:?}: {}",
        whole.status.code(),
        String::from_utf8_lossy(&whole.stderr)
            .lines()
            .next()
            .unwrap_or("")
    );
    assert!(
        !whole.status.success(),
        "a wrong key fails the whole decrypt"
    );
    // The whole document with the right key succeeds and just lacks the key: that is "absent".
    assert!(real.doc(&key)[MAC].get("pending_password").is_none());

    // 3. The command with a wrong key stops: the board and the store are as they were.
    real.rig.clear_logs();
    let out = real.run(&other);
    assert_eq!(out.code, 1, "{}", out.all());
    assert!(out.stderr.contains("sops decrypt failed"), "{}", out.stderr);
    assert!(
        !real
            .rig
            .order()
            .iter()
            .any(|l| l == "espflash write-bin 0x3a0000")
    );
    assert_eq!(real.rig.board_psk().as_deref(), Some(first.as_str()));
    assert_eq!(
        text(&real.doc(&key), "ap_password").as_deref(),
        Some(first.as_str())
    );

    // 4. A pending password left by an earlier run that the board holds: put there by the real
    //    `sops set --value-stdin`, promoted, and removed with the real `sops unset`.
    let index = format!("[\"{MAC}\"][\"pending_password\"]");
    let set = real.sops(
        &key,
        &["set", "--value-stdin"],
        &[&index],
        Some(&format!("\"{MID}\"")),
    );
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    assert_eq!(
        text(&real.doc(&key), "pending_password").as_deref(),
        Some(MID)
    );
    real.rig.put_board_psk(Some(MID));
    real.rig.clear_logs();
    let out = real.run(&key);
    assert_eq!(out.code, 0, "{}", out.all());
    assert!(
        out.stderr.contains("it is now the stored ap_password"),
        "{}",
        out.stderr
    );
    let doc = real.doc(&key);
    let second = text(&doc, "ap_password").expect("ap_password");
    assert!(second != first && second != MID);
    assert_eq!(real.rig.board_psk().as_deref(), Some(second.as_str()));
    assert!(
        doc[MAC].get("pending_password").is_none(),
        "unset removed the key: {doc}"
    );
    assert_eq!(
        fs::metadata(&real.rig.store).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

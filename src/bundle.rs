//! `fleet bundle`: build the DDI lab image of an ESP-IDF binary and write the fleet's release
//! bundle. A native port of midway's `scripts/ddi-bundle.sh`, with the script's checks (the order
//! differs in places, see `docs/features/fleet-bundle-v1.md`), plus an optional version proposal
//! taken from the fleet backend.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::board;
use crate::flash::{self, Chip, Stack};
use crate::fleet::{self, Access, FleetError, Known, Version};
use crate::proc;

/// The lab flavour every bundle is built with.
const FEATURE: &str = "ota-ddi-lab";
const BUNDLE_DIR: &str = "tmp/ddi-bundle";
const NAME_MAX: usize = 64;
const IMAGE_MAGIC: u8 = 0xE9;
/// The app-image header is 24 bytes; the script only reads the first 14, and rejects below 16.
const IMAGE_MIN: u64 = 16;
const SIDECARS: [&str; 5] = [".sha256", ".version", ".chip", ".sig", ""];

pub struct BundleArgs {
    pub binary: String,
    pub version: Option<String>,
    pub device: Option<String>,
    pub mgmt_url: Option<String>,
    pub offline: bool,
    pub chip: Option<Chip>,
    pub target_dir: Option<PathBuf>,
    pub flash_size: String,
}

// ---- pure checks ----------------------------------------------------------------------------

/// The image chip id (`esp_chip_id_t`) the fleet's ingest compares with the sidecar.
fn chip_id(chip: Chip) -> u16 {
    match chip {
        Chip::C3 => 5,
        Chip::C6 => 13,
        Chip::S3 => 9,
        Chip::Esp32 => 0,
    }
}

/// `http://` or `https://` with something after it, no whitespace, no userinfo.
fn check_base_url(url: &str) -> Result<(), String> {
    if url.chars().any(char::is_whitespace) || url.contains('@') {
        return Err(
            "DDI_BASE_URL must not contain whitespace or userinfo (@); the image compiles it in"
                .into(),
        );
    }
    let has_host = ["http://", "https://"]
        .iter()
        .any(|p| url.strip_prefix(p).is_some_and(|rest| !rest.is_empty()));
    if has_host {
        Ok(())
    } else {
        Err("DDI_BASE_URL must be set to http://<host>:<port>/<tenant> in the environment; the image compiles it in. This tool does not read the consumer's dotenv file: export the variable, or run through the consumer's `just` recipe, which loads it".into())
    }
}

/// A `source = "git+file://` line: a dependency pinned to a local checkout.
fn lock_has_local_pin(lock: &str) -> bool {
    lock.lines()
        .any(|l| l.starts_with("source = \"git+file://"))
}

/// The bundle name is the file name the fleet receives: `^[A-Za-z0-9_][A-Za-z0-9._-]*$`, at most 64.
fn check_bundle_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && name.len() <= NAME_MAX;
    if ok {
        Ok(())
    } else {
        Err(format!(
            "bundle name {name:?} must match ^[A-Za-z0-9_][A-Za-z0-9._-]*$ and be at most {NAME_MAX} characters"
        ))
    }
}

/// Bash `$((size))` on a partition-table size: hex, leading-zero octal or decimal.
fn parse_arith(s: &str) -> Option<u64> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else if s.len() > 1 && s.starts_with('0') {
        u64::from_str_radix(&s[1..], 8).ok()
    } else {
        s.parse().ok()
    }
}

/// Port of `ota-slot-size.sh`: field 5 of the first `ota_0` row of a partition table.
fn slot_size(csv: &str) -> Result<u64, String> {
    let size = csv
        .lines()
        .map(|l| l.split(',').collect::<Vec<_>>())
        .find(|f| f.first().is_some_and(|n| n.trim() == "ota_0"))
        .and_then(|f| f.get(4).copied())
        .map(|s| s.chars().filter(|c| !c.is_whitespace()).collect::<String>())
        .filter(|s| !s.is_empty())
        .ok_or("no ota_0 partition in partitions.csv")?;
    parse_arith(&size).ok_or_else(|| {
        format!("cannot read the ota_0 size {size:?} in partitions.csv (use decimal or 0x hex)")
    })
}

/// The checks the fleet's ingest makes: fits the slot, long enough, magic byte, chip id (u16 LE at 12).
fn check_image(image: &[u8], slot: u64, chip_id: u16, mcu: &str) -> Result<(), String> {
    let size = image.len() as u64;
    if size > slot {
        return Err(format!(
            "image is {size} bytes, larger than the {slot}-byte OTA slot in partitions.csv"
        ));
    }
    if size < IMAGE_MIN {
        return Err(format!(
            "image is {size} bytes, too short to hold an app header"
        ));
    }
    if image[0] != IMAGE_MAGIC {
        return Err(format!(
            "image byte 0 is {}, expected 233 (0xE9, the ESP app-image magic)",
            image[0]
        ));
    }
    let found = u16::from_le_bytes([image[12], image[13]]);
    if found != chip_id {
        return Err(format!(
            "image chip id at offset 12 is {found}, expected {chip_id} for {mcu}"
        ));
    }
    Ok(())
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn workspace_root(metadata: &str) -> anyhow::Result<PathBuf> {
    let json: Value =
        serde_json::from_str(metadata).context("cannot parse `cargo metadata` output")?;
    json["workspace_root"]
        .as_str()
        .map(PathBuf::from)
        .context("`cargo metadata` output has no workspace_root")
}

/// Whether the package declares `feature`, read from `cargo metadata` (not the manifest text).
fn package_has_feature(metadata: &str, package: &str, feature: &str) -> anyhow::Result<bool> {
    let json: Value =
        serde_json::from_str(metadata).context("cannot parse `cargo metadata` output")?;
    let pkg = json["packages"]
        .as_array()
        .and_then(|ps| ps.iter().find(|p| p["name"].as_str() == Some(package)))
        .with_context(|| format!("package {package} is not in `cargo metadata` output"))?;
    Ok(pkg["features"].get(feature).is_some())
}

fn sidecar(bin: &Path, suffix: &str) -> PathBuf {
    let mut s: OsString = bin.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// Remove the image and every sidecar, so a refused image is never left where it could be uploaded.
fn remove_bundle(bin: &Path) -> anyhow::Result<()> {
    let mut failed = Vec::new();
    for suffix in SIDECARS {
        let p = sidecar(bin, suffix);
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => failed.push(format!("{}: {e}", p.display())),
        }
    }
    anyhow::ensure!(
        failed.is_empty(),
        "cannot remove {}; delete it by hand before uploading anything",
        failed.join(", ")
    );
    Ok(())
}

/// `tmp` and `tmp/ddi-bundle` must be real directories: through a symlink the bundle (and the
/// removal of an old one) would land somewhere else.
fn refuse_symlinks(root: &Path) -> anyhow::Result<()> {
    for rel in ["tmp", BUNDLE_DIR] {
        let p = root.join(rel);
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => anyhow::bail!(
                "{} is a symlink; the bundle would be written elsewhere. Replace it with a real directory",
                p.display()
            ),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot inspect {}", p.display())),
        }
    }
    Ok(())
}

/// Outside a git repository there is nothing to track; inside one, the bundle directory must be
/// ignored. `git check-ignore` exits 128 for any fatal error, so "outside" is decided by
/// `git rev-parse --is-inside-work-tree` (message matched under `LC_ALL=C`); every other git
/// failure is an error.
fn check_out_dir_ignored(root: &Path, out_dir: &Path) -> anyhow::Result<()> {
    let probe = proc::command("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--is-inside-work-tree"])
        .env("LC_ALL", "C")
        .output()
        .context("failed to run git to check that tmp/ is ignored — is git installed?")?;
    let stdout = String::from_utf8_lossy(&probe.stdout);
    let stderr = String::from_utf8_lossy(&probe.stderr);
    match probe.status.code() {
        Some(0) if stdout.trim() == "true" => {}
        // Inside a .git directory or a bare repository: no work tree to track the bundle.
        Some(0) => return Ok(()),
        Some(128) if stderr.contains("not a git repository") => return Ok(()),
        _ => anyhow::bail!(
            "`git rev-parse --is-inside-work-tree` failed ({}): {}; cannot tell whether {} is ignored",
            probe.status,
            stderr.trim(),
            out_dir.display()
        ),
    }
    // 1 = inside the repo and not ignored; 0 = ignored.
    let ignore = proc::command("git")
        .arg("-C")
        .arg(root)
        .args(["check-ignore", "-q"])
        .arg(out_dir)
        .stderr(std::process::Stdio::null())
        .status()
        .context("failed to run git to check that tmp/ is ignored — is git installed?")?;
    match ignore.code() {
        Some(0) => Ok(()),
        Some(1) => anyhow::bail!(
            "{} would be tracked by git; add tmp/ to .gitignore",
            out_dir.display()
        ),
        other => anyhow::bail!(
            "`git check-ignore` failed ({other:?}); cannot tell whether {} is ignored",
            out_dir.display()
        ),
    }
}

// ---- command --------------------------------------------------------------------------------

/// Version and bundle name checks, run on a given version before the fleet is asked and on a typed one after.
fn check_version_and_name(binary: &str, version: &str) -> anyhow::Result<Version> {
    let parsed = Version::parse(version)?;
    check_bundle_name(&format!("{binary}-v{version}")).map_err(anyhow::Error::msg)?;
    Ok(parsed)
}

/// A fleet failure is a warning here (the server refuses a bad version at push anyway), except
/// an unknown `--device`, which is the operator's typo.
fn soft_fleet_error(e: FleetError) -> anyhow::Result<()> {
    if matches!(e, FleetError::UnknownDevice(_)) {
        return Err(e.into());
    }
    eprintln!("warning: {e}");
    eprintln!("continuing without the fleet's version check (--offline skips it)");
    Ok(())
}

pub fn bundle(args: BundleArgs) -> anyhow::Result<ExitCode> {
    // Everything that can be refused before a connection or a prompt comes first.
    let access = if args.offline {
        None
    } else {
        Some(Access::resolve(args.mgmt_url.as_deref())?)
    };
    if let Some(id) = &args.device {
        fleet::validate_device_id(id).map_err(anyhow::Error::msg)?;
    }

    let binary = &args.binary;
    anyhow::ensure!(
        binary.starts_with("idf_"),
        "binary must start with \"idf_\" (the DDI runtime is ESP-IDF only), got {binary:?}"
    );
    // The prefix is checked above, so the stack is always ESP-IDF.
    let (_, chip) = flash::parse_name(binary, args.chip)?;
    let metadata = flash::cargo_metadata()?;

    let root = workspace_root(&metadata)?;
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    anyhow::ensure!(
        same(&cwd, &root),
        "run from the workspace root {} (Cargo.lock, partitions.csv and tmp/ are relative to it); now in {}",
        root.display(),
        cwd.display()
    );

    let found = flash::find_target(&metadata, binary)?;
    anyhow::ensure!(
        package_has_feature(&metadata, &found.package, FEATURE)?,
        "package {} has no `{FEATURE}` feature; a DDI bundle needs the DDI lab flavour",
        found.package
    );

    let mut version = match &args.version {
        Some(v) => {
            check_version_and_name(binary, v)?;
            Some(v.clone())
        }
        None => None,
    };

    let base_url = match std::env::var("DDI_BASE_URL") {
        Ok(v) => v,
        Err(std::env::VarError::NotPresent) => String::new(),
        Err(_) => anyhow::bail!("DDI_BASE_URL is not valid UTF-8"),
    };
    check_base_url(&base_url).map_err(anyhow::Error::msg)?;

    match std::fs::read_to_string("Cargo.lock") {
        Ok(lock) => {
            anyhow::ensure!(
                !lock_has_local_pin(&lock)
                    || std::env::var("DDI_ALLOW_LOCAL_PIN").as_deref() == Ok("1"),
                "Cargo.lock resolves a dependency from a local git+file:// source; pin a published version first, or set DDI_ALLOW_LOCAL_PIN=1 for a bench run on this machine"
            );
        }
        // As the script: no lock file, no pin.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("cannot read Cargo.lock"),
    }

    let out_dir = root.join(BUNDLE_DIR);
    refuse_symlinks(&root)?;
    check_out_dir_ignored(&root, &out_dir)?;

    // Read before the build (the script reads it after) so a missing table fails fast.
    let slot = slot_size(
        &std::fs::read_to_string("partitions.csv")
            .context("cannot read partitions.csv in the workspace root")?,
    )
    .map_err(anyhow::Error::msg)?;

    // The fleet: propose, or check the given version against it.
    let mut known: Option<Known> = None;
    if let Some(access) = access {
        match access.query(binary, args.device.as_deref()) {
            Ok(mut k) => {
                // The module list is kept when only the device could not be read.
                if let Some(e) = k.device_error.take() {
                    if matches!(e, FleetError::UnknownDevice(_)) {
                        return Err(e.into());
                    }
                    eprintln!("warning: the device's version could not be read: {e}");
                    eprintln!(
                        "continuing with the versions of the modules alone; the used-version check still applies"
                    );
                }
                known = Some(k);
            }
            Err(e) => soft_fleet_error(e)?,
        }
    }
    let version = match version.take() {
        Some(v) => v,
        None => {
            let proposal = match &known {
                Some(k) => Some(fleet::propose(&k.all())?),
                None => None,
            };
            let typed = fleet::prompt_version(proposal, &mut io::stdin().lock())?;
            check_version_and_name(binary, &typed)?;
            typed
        }
    };
    let parsed = Version::parse(&version)?;
    if let Some(k) = &known {
        anyhow::ensure!(
            !k.used.contains(&parsed),
            "version {version} of {binary} is already used on the fleet; a bundle name and version are refused for good once used, deleted bundles included. Pick a higher version"
        );
        if let Some(high) = k.highest().filter(|h| *h >= parsed) {
            eprintln!(
                "warning: version {version} is not above every known version (highest: {high})"
            );
        }
    }

    let name = format!("{binary}-v{version}");
    let mcu = chip.mcu();
    let target = chip.target(Stack::Idf);
    let target_dir = args
        .target_dir
        .unwrap_or_else(|| PathBuf::from("target/idf"));
    anyhow::ensure!(
        target_dir.to_str().is_some(),
        "--target-dir is not valid UTF-8: {}",
        target_dir.display()
    );

    let mut plan = flash::build_plan(
        Stack::Idf,
        chip,
        &found,
        binary,
        &target_dir,
        &flash::BuildSpec {
            no_default_features: true,
            features: vec![FEATURE.to_string()],
            ..Default::default()
        },
    );
    plan.env.push(("FIRMWARE_VERSION", version.clone()));
    plan.env.push(("DDI_BASE_URL", base_url));

    // From here on the previous bundle of this name is gone, so a failed build or a refused image
    // never leaves files that look uploadable (the script left them after a failed build).
    let bin = out_dir.join(format!("{name}.bin"));
    remove_bundle(&bin)?;

    {
        let mut out = io::stdout().lock();
        writeln!(
            out,
            "== Building {binary} ({FEATURE}, release, version {version}) =="
        )
        .and_then(|()| out.flush())
        .context(fleet::StdoutWrite("failed to write to stdout"))?;
    }
    let status = proc::command("cargo")
        .args(&plan.args)
        .envs(plan.env.iter().cloned())
        .status()
        .map_err(flash::cargo_error)?;
    if !status.success() {
        return match status.code() {
            Some(code) => Ok(ExitCode::from(u8::try_from(code).unwrap_or(1))),
            None => anyhow::bail!("cargo terminated by signal"),
        };
    }

    let elf = flash::elf_path(&target_dir, target, Stack::Idf, found.kind, binary);
    anyhow::ensure!(elf.is_file(), "{} not found after the build", elf.display());

    std::fs::create_dir_all(&out_dir)
        .with_context(|| format!("cannot create {}", out_dir.display()))?;
    let written = match finish(
        &bin,
        &elf,
        mcu,
        &args.flash_size,
        slot,
        chip_id(chip),
        &version,
    ) {
        Ok(w) => w,
        Err(e) => {
            // A refused image must not stay where it could be uploaded.
            if let Err(rm) = remove_bundle(&bin) {
                eprintln!("error: {rm:#}");
            }
            return Err(e);
        }
    };
    // The bundle is complete: a stdout failure now is reported, but removes nothing.
    print_summary(&mut io::stdout().lock(), &bin, &written, slot)
        .context("the bundle is complete, but the summary could not be written to stdout")?;
    Ok(ExitCode::SUCCESS)
}

struct Written {
    size: u64,
    sha: String,
}

/// The three sidecars `fleet bundles push` reads back, each a value and a newline, never a `.sig`.
pub(crate) fn write_sidecars(
    bin: &Path,
    sha: &str,
    version: &str,
    mcu: &str,
) -> anyhow::Result<()> {
    for (suffix, text) in [(".sha256", sha), (".version", version), (".chip", mcu)] {
        let p = sidecar(bin, suffix);
        std::fs::write(&p, format!("{text}\n"))
            .with_context(|| format!("cannot write {}", p.display()))?;
    }
    Ok(())
}

/// save-image, the image checks, the hash and the sidecars. Any error makes the caller remove the bundle.
fn finish(
    bin: &Path,
    elf: &Path,
    mcu: &str,
    flash_size: &str,
    slot: u64,
    chip_id: u16,
    version: &str,
) -> anyhow::Result<Written> {
    let status = proc::command("espflash")
        .args(["save-image", "--chip", mcu, "--flash-size", flash_size])
        .args(["--partition-table", "partitions.csv"])
        .arg(elf)
        .arg(bin)
        .env("ESPFLASH_SKIP_UPDATE_CHECK", "true")
        .status()
        .map_err(board::spawn_error)?;
    anyhow::ensure!(status.success(), "espflash save-image failed ({status})");

    let image = std::fs::read(bin).with_context(|| format!("cannot read {}", bin.display()))?;
    check_image(&image, slot, chip_id, mcu).map_err(anyhow::Error::msg)?;
    let size = image.len() as u64;
    let sha = sha256_hex(&image);

    write_sidecars(bin, &sha, version, mcu)?;

    Ok(Written { size, sha })
}

fn print_summary(out: &mut impl Write, bin: &Path, w: &Written, slot: u64) -> io::Result<()> {
    let bin = bin.display();
    let (size, sha) = (w.size, &w.sha);
    writeln!(
        out,
        "Image:    {bin} ({size} of {slot} bytes, {} free; sha256 {sha})",
        slot - size
    )?;
    writeln!(out, "Sha256:   {bin}.sha256")?;
    writeln!(out, "Version:  {bin}.version")?;
    writeln!(out, "Chip:     {bin}.chip")?;
    writeln!(
        out,
        "Note:     DDI LAB IMAGE for lab boards only, never a release image"
    )?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// midway's partitions.csv as of 2026-11-28, comments trimmed.
    const MIDWAY_CSV: &str = "# Active partition table\n#   0x010000 - 0x1F0000  ota_0 (1.875 MiB)\n\
# Name,    Type, SubType, Offset,   Size\n\
nvs,       data, nvs,     0x9000,   0x4000\n\
otadata,   data, ota,     0xd000,   0x2000\n\
phy_init,  data, phy,     0xf000,   0x1000\n\
ota_0,     app,  ota_0,   0x10000,  0x1E0000\n\
ota_1,     app,  ota_1,   0x1F0000, 0x1E0000\n";

    #[test]
    fn s3_image_chip_id_is_9() {
        assert_eq!(chip_id(Chip::S3), 9);
    }

    #[test]
    fn slot_size_of_midways_table() {
        assert_eq!(slot_size(MIDWAY_CSV), Ok(0x1E0000));
    }

    #[test]
    fn slot_size_forms_and_errors() {
        assert_eq!(
            slot_size("ota_0,app,ota_0,0x10000,1966080\n"),
            Ok(1_966_080)
        );
        assert_eq!(slot_size("  ota_0 , app,ota_0,0x1, 0X10 \n"), Ok(16));
        assert_eq!(slot_size("ota_0,app,ota_0,0,010\n"), Ok(8));
        // The first ota_0 row wins, as awk's `exit`.
        assert_eq!(slot_size("ota_0,a,b,c,0x10\nota_0,a,b,c,0x20\n"), Ok(16));
        assert!(slot_size("ota_1,app,ota_1,0x1,0x10\n").is_err());
        assert!(slot_size("ota_0,app,ota_0,0x1\n").is_err());
        assert!(slot_size("ota_0,app,ota_0,0x1,\n").is_err());
        assert!(slot_size("ota_0,app,ota_0,0x1,1920K\n").is_err());
        assert!(slot_size("").is_err());
    }

    fn image(len: usize, chip: u16) -> Vec<u8> {
        let mut v = vec![0u8; len];
        v[0] = 0xE9;
        v[12..14].copy_from_slice(&chip.to_le_bytes());
        v
    }

    #[test]
    fn image_checks() {
        assert!(check_image(&image(100, 5), 1000, 5, "esp32c3").is_ok());
        assert!(check_image(&image(1000, 5), 1000, 5, "esp32c3").is_ok());
        assert!(check_image(&image(1001, 5), 1000, 5, "esp32c3").is_err());
        assert!(check_image(&image(16, 0), 1000, 0, "esp32").is_ok());
        assert!(check_image(&image(15, 5), 1000, 5, "esp32c3").is_err());
        let mut bad_magic = image(100, 5);
        bad_magic[0] = 0xE8;
        let e = check_image(&bad_magic, 1000, 5, "esp32c3").expect_err("magic");
        assert!(e.contains("232"), "{e}");
        let e = check_image(&image(100, 13), 1000, 5, "esp32c3").expect_err("chip");
        assert!(e.contains("13") && e.contains("expected 5"), "{e}");
        // The high byte counts: 0x0105 is not 5.
        assert!(check_image(&image(100, 0x0105), 1000, 5, "esp32c3").is_err());
    }

    #[test]
    fn chip_ids() {
        assert_eq!(
            (chip_id(Chip::C3), chip_id(Chip::C6), chip_id(Chip::Esp32)),
            (5, 13, 0)
        );
    }

    #[test]
    fn base_url_rule() {
        for ok in ["http://10.0.0.5:8080/DEFAULT", "https://x", "http://h"] {
            assert!(check_base_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "http://",
            "https://",
            "ftp://x",
            "10.0.0.5",
            "http://a b",
            "http://u@h",
            "http://h\n",
        ] {
            assert!(check_base_url(bad).is_err(), "{bad:?}");
        }
        assert!(
            check_base_url("")
                .expect_err("unset")
                .contains("does not read")
        );
    }

    #[test]
    fn lock_pin_rule() {
        let pinned = "[[package]]\nname = \"x\"\nsource = \"git+file:///Users/me/x#abc\"\n";
        let registry = "[[package]]\nname = \"x\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        assert!(lock_has_local_pin(pinned));
        assert!(!lock_has_local_pin(registry));
        assert!(!lock_has_local_pin(
            "# source = \"git+file://x\"\nsource = \"git+https://github.com/x/y\"\n"
        ));
    }

    #[test]
    fn bundle_name_rule() {
        assert!(check_bundle_name("idf_c3_watchtower_spiel-v0.1.1").is_ok());
        assert!(check_bundle_name("_a").is_ok());
        assert!(check_bundle_name("-a").is_err());
        assert!(check_bundle_name(".a").is_err());
        assert!(check_bundle_name("a b").is_err());
        assert!(check_bundle_name("a/b").is_err());
        assert!(check_bundle_name("").is_err());
        assert!(check_bundle_name(&"a".repeat(64)).is_ok());
        assert!(check_bundle_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn version_and_name_checks_together() {
        assert!(check_version_and_name("idf_c3_x", "0.1.0").is_ok());
        assert!(check_version_and_name("idf_c3_x", "0.1.0\n").is_err());
        assert!(check_version_and_name(&"i".repeat(60), "10.10.10").is_err());
    }

    #[test]
    fn sha256_of_known_input() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn metadata_helpers() {
        let m = r#"{"workspace_root":"/w","packages":[
            {"name":"a","features":{"ota-ddi-lab":[],"x":[]}},
            {"name":"b","features":{"x":[]}}]}"#;
        assert_eq!(workspace_root(m).expect("root"), PathBuf::from("/w"));
        assert!(package_has_feature(m, "a", FEATURE).expect("a"));
        assert!(!package_has_feature(m, "b", FEATURE).expect("b"));
        assert!(package_has_feature(m, "c", FEATURE).is_err());
    }

    #[test]
    fn a_failing_stdout_is_an_error_not_a_panic() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("full"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let w = Written {
            size: 10,
            sha: "ab".into(),
        };
        assert!(print_summary(&mut Full, Path::new("/t/x.bin"), &w, 100).is_err());
        let mut buf = Vec::new();
        print_summary(&mut buf, Path::new("/t/x.bin"), &w, 100).expect("ok");
        let text = String::from_utf8(buf).expect("utf8");
        assert!(text.starts_with("Image:    /t/x.bin (10 of 100 bytes, 90 free; sha256 ab)\n"));
    }

    #[test]
    fn sidecar_names_append_to_the_image_name() {
        assert_eq!(
            sidecar(Path::new("/t/x-v0.1.0.bin"), ".sha256"),
            PathBuf::from("/t/x-v0.1.0.bin.sha256")
        );
    }
}

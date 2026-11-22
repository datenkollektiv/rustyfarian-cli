//! `board flash`: build one consumer binary with cargo, then flash it with `espflash`.
//!
//! Everything the consumer's scripts hardcoded is derived (stack and chip from the name,
//! package and kind from `cargo metadata`) or arrives as a flag. There is no config file.

use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::Context;
use clap::ValueEnum;

use crate::board::{self, PortChoice};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Stack {
    Idf,
    Hal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Chip {
    C3,
    C6,
    S3,
    Esp32,
}

impl Chip {
    /// The MCU name for ESP-IDF's `MCU` variable and the esp-hal chip feature.
    pub(crate) fn mcu(self) -> &'static str {
        match self {
            Chip::C3 => "esp32c3",
            Chip::C6 => "esp32c6",
            Chip::S3 => "esp32s3",
            Chip::Esp32 => "esp32",
        }
    }

    pub(crate) fn target(self, stack: Stack) -> &'static str {
        match (stack, self) {
            (Stack::Idf, Chip::C3) => "riscv32imc-esp-espidf",
            (Stack::Idf, Chip::C6) => "riscv32imac-esp-espidf",
            (Stack::Idf, Chip::S3) => "xtensa-esp32s3-espidf",
            (Stack::Idf, Chip::Esp32) => "xtensa-esp32-espidf",
            (Stack::Hal, Chip::C3) => "riscv32imc-unknown-none-elf",
            (Stack::Hal, Chip::C6) => "riscv32imac-unknown-none-elf",
            (Stack::Hal, Chip::S3) => "xtensa-esp32s3-none-elf",
            (Stack::Hal, Chip::Esp32) => "xtensa-esp32-none-elf",
        }
    }
}

/// Stack from the name prefix, chip from the second token unless overridden.
pub(crate) fn parse_name(name: &str, chip: Option<Chip>) -> anyhow::Result<(Stack, Chip)> {
    let mut parts = name.split('_');
    let prefix = parts.next().unwrap_or_default();
    let stack = match prefix {
        "idf" => Stack::Idf,
        "hal" => Stack::Hal,
        _ => anyhow::bail!(
            "Unknown stack prefix \"{prefix}\" in \"{name}\". Expected hal or idf (e.g., hal_c3_hello_world)"
        ),
    };
    if let Some(chip) = chip {
        return Ok((stack, chip));
    }
    let token = parts.next().unwrap_or_default();
    Ok((stack, chip_from_token(name, token)?))
}

fn chip_from_token(name: &str, token: &str) -> anyhow::Result<Chip> {
    <Chip as ValueEnum>::from_str(token, true).map_err(|_| {
        anyhow::anyhow!(
            "cannot derive the chip from \"{name}\" (token \"{token}\"); pass --chip c3, c6, s3 or esp32"
        )
    })
}

/// Without `--stack` the name prefix decides (`parse_name`). With it the name is free:
/// the chip is `--chip`, else the second `_` token.
pub(crate) fn resolve(
    name: &str,
    stack: Option<Stack>,
    chip: Option<Chip>,
) -> anyhow::Result<(Stack, Chip)> {
    let Some(stack) = stack else {
        return parse_name(name, chip);
    };
    if let Some(chip) = chip {
        return Ok((stack, chip));
    }
    let token = name.split('_').nth(1).unwrap_or_default();
    Ok((stack, chip_from_token(name, token)?))
}

/// Comma- or whitespace-separated list to a clean list; empty items are dropped.
fn normalise_features(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or_default()
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|f| !f.is_empty())
        .map(str::to_string)
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub package: String,
    pub kind: &'static str,
    pub manifest_dir: PathBuf,
    /// `required-features` of the target in `cargo metadata`; cargo refuses to build it without.
    pub required_features: Vec<String>,
}

/// Find the single bin or example target called `name` in `cargo metadata` JSON.
pub(crate) fn find_target(metadata: &str, name: &str) -> anyhow::Result<Found> {
    let json: serde_json::Value =
        serde_json::from_str(metadata).context("cannot parse `cargo metadata` output")?;
    let packages = json["packages"]
        .as_array()
        .context("`cargo metadata` output has no packages list")?;
    let mut found = Vec::new();
    for pkg in packages {
        let (Some(pkg_name), Some(manifest)) =
            (pkg["name"].as_str(), pkg["manifest_path"].as_str())
        else {
            continue;
        };
        let Some(targets) = pkg["targets"].as_array() else {
            continue;
        };
        for target in targets.iter().filter(|t| t["name"].as_str() == Some(name)) {
            let kinds: Vec<&str> = target["kind"]
                .as_array()
                .map(|k| k.iter().filter_map(|k| k.as_str()).collect())
                .unwrap_or_default();
            let kind = if kinds.contains(&"bin") {
                "bin"
            } else if kinds.contains(&"example") {
                "example"
            } else {
                continue;
            };
            let manifest_dir = Path::new(manifest)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            let required_features = target["required-features"]
                .as_array()
                .map(|f| {
                    f.iter()
                        .filter_map(|f| f.as_str())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            found.push(Found {
                package: pkg_name.to_string(),
                kind,
                manifest_dir,
                required_features,
            });
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => anyhow::bail!(
            "no bin or example named \"{name}\" in this workspace (run from the workspace root; check `cargo metadata`)"
        ),
        _ => {
            let list: Vec<String> = found
                .iter()
                .map(|f| format!("{} ({})", f.package, f.kind))
                .collect();
            anyhow::bail!(
                "\"{name}\" is ambiguous, found in: {}; rename one of the targets",
                list.join(", ")
            )
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BuildPlan {
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(&'static str, String)>,
}

/// The knobs of one cargo build; `Default` is the plain build `fleet bundle` relies on.
#[derive(Debug, Default)]
pub(crate) struct BuildSpec {
    pub(crate) no_default_features: bool,
    pub(crate) features: Vec<String>,
    /// hal only; idf is always release.
    pub(crate) release: bool,
    pub(crate) build_std: Option<String>,
}

/// What the hal build turns on by itself: the chip, then `rt` and `unstable` (needed by
/// esp_hal::delay and similar gated modules).
fn hal_implied(chip: Chip) -> Vec<String> {
    vec![chip.mcu().to_string(), "rt".into(), "unstable".into()]
}

/// The features to pass besides the implied ones: the user's, then the target's required ones
/// that are still missing. First occurrence wins; `dep:` and `pkg/feat` forms are kept as is.
pub(crate) fn merge_features(
    implied: &[String],
    user: &[String],
    required: &[String],
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for f in user.iter().chain(required) {
        if !implied.contains(f) && !out.contains(f) {
            out.push(f.clone());
        }
    }
    out
}

pub(crate) fn build_plan(
    stack: Stack,
    chip: Chip,
    found: &Found,
    name: &str,
    target_dir: &Path,
    spec: &BuildSpec,
) -> BuildPlan {
    let target = chip.target(stack);
    let dir = target_dir.display().to_string();
    let kind_flag = format!("--{}", found.kind);
    let pkg = found.package.clone();
    let features = &spec.features;
    let std_flag = spec.build_std.as_ref().map(|c| format!("-Zbuild-std={c}"));
    match stack {
        Stack::Idf => {
            let mut args: Vec<String> = vec!["+esp".into(), "build".into(), "--release".into()];
            args.extend(std_flag);
            args.extend([
                "--target".into(),
                target.into(),
                "--target-dir".into(),
                dir,
                kind_flag,
                name.into(),
                "-p".into(),
                pkg.clone(),
            ]);
            if spec.no_default_features {
                args.push("--no-default-features".into());
            }
            if !features.is_empty() {
                args.push("--features".into());
                args.push(features.join(","));
            }
            BuildPlan {
                args,
                env: vec![
                    ("MCU", chip.mcu().to_string()),
                    ("ESP_IDF_SYS_ROOT_CRATE", pkg),
                ],
            }
        }
        Stack::Hal => {
            let mut list = hal_implied(chip);
            for f in features {
                if !list.contains(f) {
                    list.push(f.clone());
                }
            }
            let mut args: Vec<String> = vec!["build".into()];
            if spec.release {
                args.push("--release".into());
            }
            args.extend(std_flag);
            args.extend([
                "-p".into(),
                pkg,
                "--target".into(),
                target.into(),
                "--target-dir".into(),
                dir,
                kind_flag,
                name.into(),
                "--no-default-features".into(),
                "--features".into(),
                list.join(","),
            ]);
            BuildPlan {
                args,
                env: Vec::new(),
            }
        }
    }
}

pub(crate) fn elf_path(
    target_dir: &Path,
    target: &str,
    stack: Stack,
    kind: &str,
    name: &str,
) -> PathBuf {
    elf_path_in(target_dir, target, stack, false, kind, name)
}

/// `release` matters for hal only; idf is always built in release.
fn elf_path_in(
    target_dir: &Path,
    target: &str,
    stack: Stack,
    release: bool,
    kind: &str,
    name: &str,
) -> PathBuf {
    let profile = if stack == Stack::Idf || release {
        "release"
    } else {
        "debug"
    };
    let mut p = target_dir.join(target).join(profile);
    if kind == "example" {
        p.push("examples");
    }
    p.join(name)
}

/// The IDF-built bootloader: `None` if absent, an error if the choice is ambiguous.
fn find_bootloader(target_dir: &Path, target: &str) -> anyhow::Result<Option<PathBuf>> {
    let build = target_dir.join(target).join("release").join("build");
    let mut found = Vec::new();
    match std::fs::read_dir(&build) {
        Ok(entries) => {
            for entry in entries {
                // An unreadable entry must not read as "no bootloader".
                let entry = entry.with_context(|| format!("cannot read {}", build.display()))?;
                if !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("esp-idf-sys-")
                {
                    continue;
                }
                let candidate = entry.path().join("out/build/bootloader/bootloader.bin");
                if candidate.is_file() {
                    found.push(candidate);
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("cannot read {}", build.display()));
        }
    }
    found.sort();
    match found.len() {
        0 => Ok(None),
        1 => Ok(Some(found.remove(0))),
        _ => {
            let list: Vec<String> = found.iter().map(|p| format!("  {}", p.display())).collect();
            anyhow::bail!(
                "multiple IDF-built bootloaders found for target \"{target}\" (nothing flashed); remove the unused esp-idf-sys-* build directories or pass --bootloader <FILE>. Candidates:\n{}",
                list.join("\n")
            )
        }
    }
}

/// Flag wins (and must exist); else IDF uses `partitions.csv` in `cwd`, HAL the one
/// next to the package manifest; else none.
fn choose_partition_table(
    flag: Option<&Path>,
    stack: Stack,
    cwd: &Path,
    manifest_dir: &Path,
) -> anyhow::Result<Option<PathBuf>> {
    if let Some(f) = flag {
        anyhow::ensure!(
            f.is_file(),
            "--partition-table {} does not exist or is not a file",
            f.display()
        );
        return Ok(Some(f.to_path_buf()));
    }
    let candidate = match stack {
        Stack::Idf => cwd.join("partitions.csv"),
        Stack::Hal => manifest_dir.join("partitions.csv"),
    };
    Ok(candidate.is_file().then(|| match stack {
        // Keep the workspace-root file relative, as the script printed it.
        Stack::Idf => PathBuf::from("partitions.csv"),
        Stack::Hal => candidate,
    }))
}

fn espflash_args(
    chip: &str,
    port: Option<&Path>,
    partition_table: Option<&Path>,
    bootloader: Option<&Path>,
    elf: &Path,
) -> Vec<OsString> {
    // Always `--chip`: espflash would otherwise flash whatever board is attached.
    let mut args: Vec<OsString> = vec!["flash".into(), "--chip".into(), chip.into()];
    for (flag, value) in [
        ("--port", port),
        ("--partition-table", partition_table),
        ("--bootloader", bootloader),
    ] {
        if let Some(v) = value {
            args.push(flag.into());
            args.push(v.as_os_str().to_owned());
        }
    }
    args.push(elf.as_os_str().to_owned());
    args
}

/// The bootloader and partition table both `flash` and `save-image` use. The bootloader
/// lookup (and its multiple-bootloader error) comes first. Pure: warnings are the caller's.
fn choose_boot_inputs(
    stack: Stack,
    target_dir: &Path,
    target: &str,
    bootloader_flag: Option<PathBuf>,
    table_flag: Option<&Path>,
    cwd: &Path,
    manifest_dir: &Path,
) -> anyhow::Result<(Option<PathBuf>, Option<PathBuf>)> {
    let bootloader = match (bootloader_flag, stack) {
        // An explicit file is used as is, for either stack.
        (Some(bl), _) => Some(bl),
        (None, Stack::Idf) => find_bootloader(target_dir, target)?,
        (None, Stack::Hal) => None,
    };
    let table = choose_partition_table(table_flag, stack, cwd, manifest_dir)?;
    Ok((bootloader, table))
}

/// Arguments of `espflash save-image --merge`; never a port.
fn save_image_args(
    chip: &str,
    partition_table: Option<&Path>,
    bootloader: Option<&Path>,
    elf: &Path,
    output: &Path,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "save-image".into(),
        "--merge".into(),
        "--chip".into(),
        chip.into(),
    ];
    for (flag, value) in [
        ("--partition-table", partition_table),
        ("--bootloader", bootloader),
    ] {
        if let Some(v) = value {
            args.push(flag.into());
            args.push(v.as_os_str().to_owned());
        }
    }
    args.push(elf.as_os_str().to_owned());
    args.push(output.as_os_str().to_owned());
    args
}

pub(crate) fn cargo_error(e: io::Error) -> anyhow::Error {
    if e.kind() == ErrorKind::NotFound {
        anyhow::Error::new(e).context("failed to run cargo — is it installed and on PATH?")
    } else {
        anyhow::Error::new(e).context("failed to run cargo")
    }
}

pub(crate) fn cargo_metadata() -> anyhow::Result<String> {
    let output = crate::proc::command("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(cargo_error)?;
    anyhow::ensure!(
        output.status.success(),
        "`cargo metadata` failed; run from the consumer's workspace root"
    );
    String::from_utf8(output.stdout).context("`cargo metadata` output is not UTF-8")
}

/// The build flags `board flash` and `board build` share.
pub struct BuildArgs {
    pub name: String,
    pub features: Option<String>,
    pub no_default_features: bool,
    pub chip: Option<Chip>,
    pub target_dir: Option<PathBuf>,
    pub stack: Option<Stack>,
    pub release: bool,
    pub build_std: Option<String>,
}

pub struct SaveImageArgs {
    pub build: BuildArgs,
    pub partition_table: Option<PathBuf>,
    pub bootloader: Option<PathBuf>,
    pub output: PathBuf,
}

pub struct FlashArgs {
    pub build: BuildArgs,
    pub partition_table: Option<PathBuf>,
    pub port: Option<PathBuf>,
    pub bootloader: Option<PathBuf>,
}

/// `BuildArgs` after the stack, chip and target directory are settled (resolved once).
struct Prepared {
    args: BuildArgs,
    stack: Stack,
    chip: Chip,
    target_dir: PathBuf,
}

fn prepare(args: BuildArgs) -> anyhow::Result<Prepared> {
    let (stack, chip) = resolve(&args.name, args.stack, args.chip)?;
    let target_dir = args.target_dir.clone().unwrap_or_else(|| {
        PathBuf::from(match stack {
            Stack::Idf => "target/idf",
            Stack::Hal => "target/hal",
        })
    });
    // The dir is passed to cargo as text and joined as a path afterwards; both must agree.
    anyhow::ensure!(
        target_dir.to_str().is_some(),
        "--target-dir is not valid UTF-8: {}",
        target_dir.display()
    );
    Ok(Prepared {
        args,
        stack,
        chip,
        target_dir,
    })
}

struct Built {
    elf: PathBuf,
    target: &'static str,
    found: Found,
}

enum BuildOutcome {
    Built(Built),
    /// cargo's own failure; its exit code is passed through.
    CargoFailed(ExitCode),
}

/// Look the target up, run cargo and check the ELF is there. Shared by flash and build.
fn build(p: &Prepared) -> anyhow::Result<BuildOutcome> {
    let (stack, chip, target_dir) = (p.stack, p.chip, &p.target_dir);
    let name = &p.args.name;
    let user_features = normalise_features(p.args.features.as_deref());
    let found = find_target(&cargo_metadata()?, name)?;
    let implied = if stack == Stack::Hal {
        hal_implied(chip)
    } else {
        Vec::new()
    };
    let features = merge_features(&implied, &user_features, &found.required_features);
    // The HAL build always passes --no-default-features, so the flag is redundant there.
    let spec = BuildSpec {
        no_default_features: p.args.no_default_features && stack == Stack::Idf,
        features,
        release: p.args.release,
        build_std: p.args.build_std.clone(),
    };
    let plan = build_plan(stack, chip, &found, name, target_dir, &spec);
    let target = chip.target(stack);
    let profile = if stack == Stack::Idf || p.args.release {
        "release"
    } else {
        "debug"
    };
    let feature_note = if spec.features.is_empty() {
        String::new()
    } else {
        format!(", features {}", spec.features.join(","))
    };
    println!("Building {name} for {target} ({profile}{feature_note})...");
    let mut cargo = crate::proc::command("cargo");
    cargo.args(&plan.args).envs(plan.env.iter().cloned());
    let xtensa = matches!(chip, Chip::Esp32 | Chip::S3);
    if xtensa {
        use crate::toolchain::Discovery;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        match crate::toolchain::discover(std::env::var_os("PATH").as_deref(), home.as_deref())? {
            Discovery::OnPath => {}
            Discovery::Prepend { dir, path } => {
                eprintln!(
                    "Note: xtensa-esp32-elf-gcc is not on PATH; using {} for the build",
                    dir.display()
                );
                cargo.env("PATH", path);
            }
            Discovery::NotFound => eprintln!(
                "Hint: xtensa-esp32-elf-gcc not found on PATH or under ~/.rustup/toolchains/esp or ~/.espressif; if the link fails, run `. ~/export-esp.sh` or `espup install`"
            ),
        }
    }
    let status = cargo.status().map_err(cargo_error)?;
    if !status.success() {
        if xtensa && stack == Stack::Hal {
            eprintln!(
                "Hint: Xtensa hal targets need the esp toolchain (rust-toolchain.toml with channel \"esp\", or `espup install`)"
            );
        }
        return match status.code() {
            Some(code) => Ok(BuildOutcome::CargoFailed(ExitCode::from(
                u8::try_from(code).unwrap_or(1),
            ))),
            None => anyhow::bail!("cargo terminated by signal"),
        };
    }

    let elf = elf_path_in(target_dir, target, stack, p.args.release, found.kind, name);
    anyhow::ensure!(
        elf.is_file(),
        "build succeeded but the ELF is missing: {}",
        elf.display()
    );
    Ok(BuildOutcome::Built(Built { elf, target, found }))
}

/// `board build`: the same build as `board flash`, then stop.
pub fn build_only(args: BuildArgs) -> anyhow::Result<ExitCode> {
    Ok(match build(&prepare(args)?)? {
        BuildOutcome::Built(_) => ExitCode::SUCCESS,
        BuildOutcome::CargoFailed(code) => code,
    })
}

pub fn flash(args: FlashArgs) -> anyhow::Result<ExitCode> {
    let prepared = prepare(args.build)?;
    let (stack, chip, target_dir) = (prepared.stack, prepared.chip, prepared.target_dir.clone());
    let name = prepared.args.name.clone();
    // Fail before the long build if the flag is wrong.
    if let Some(pt) = &args.partition_table {
        choose_partition_table(Some(pt), stack, Path::new("."), Path::new("."))?;
    }
    if let Some(bl) = &args.bootloader {
        anyhow::ensure!(
            bl.is_file(),
            "--bootloader {} does not exist or is not a file",
            bl.display()
        );
    }
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;

    let Built { elf, target, found } = match build(&prepared)? {
        BuildOutcome::Built(b) => b,
        BuildOutcome::CargoFailed(code) => return Ok(code),
    };
    let (bootloader, partition_table) = choose_boot_inputs(
        stack,
        &target_dir,
        target,
        args.bootloader,
        args.partition_table.as_deref(),
        &cwd,
        &found.manifest_dir,
    )?;
    if stack == Stack::Idf && bootloader.is_none() {
        eprintln!(
            "Warning: built bootloader not found, using espflash default (may fail on page-size mismatch)"
        );
    }
    if stack == Stack::Idf && partition_table.is_none() {
        eprintln!(
            "Warning: no partitions.csv in the current directory, using espflash's default partition table (run from the workspace root, or pass --partition-table)"
        );
    }
    let choice = match args.port {
        Some(p) => PortChoice::Explicit(p),
        None => board::select_port(),
    };
    let port = board::chosen(&choice);

    let show = |p: Option<&Path>| {
        p.map_or("(espflash default)".to_string(), |p| {
            p.display().to_string()
        })
    };
    {
        let mut out = io::stdout().lock();
        writeln!(
            out,
            "Flashing {name}\n  chip            = {}\n  bootloader      = {}\n  partition table = {}",
            chip.mcu(),
            show(bootloader.as_deref()),
            partition_table
                .as_deref()
                .map_or("(none)".to_string(), |p| p.display().to_string())
        )
        .context("failed to write to stdout")?;
        out.flush().context("failed to write to stdout")?;
    }
    // Never a monitor: flashing and monitoring are separate steps.
    let status = crate::proc::command("espflash")
        .args(espflash_args(
            chip.mcu(),
            port,
            partition_table.as_deref(),
            bootloader.as_deref(),
            &elf,
        ))
        .env("ESPFLASH_SKIP_UPDATE_CHECK", "true")
        .status()
        .map_err(board::spawn_error)?;
    board::exit_code(status)
}

/// `board save-image`: build as `flash` does, then write a merged image. Never opens a port.
pub fn save_image(args: SaveImageArgs) -> anyhow::Result<ExitCode> {
    let prepared = prepare(args.build)?;
    let (stack, chip, target_dir) = (prepared.stack, prepared.chip, prepared.target_dir.clone());
    let name = prepared.args.name.clone();
    // Everything that can be wrong with the flags fails before the long build.
    if let Some(pt) = &args.partition_table {
        choose_partition_table(Some(pt), stack, Path::new("."), Path::new("."))?;
    }
    if let Some(bl) = &args.bootloader {
        anyhow::ensure!(
            bl.is_file(),
            "--bootloader {} does not exist or is not a file",
            bl.display()
        );
    }
    let output = &args.output;
    let parent = match output.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    anyhow::ensure!(
        parent.is_dir(),
        "--output {}: the directory {} does not exist; create it first",
        output.display(),
        parent.display()
    );
    anyhow::ensure!(
        !output.is_dir(),
        "--output {} is a directory; give a file name",
        output.display()
    );
    let cwd = std::env::current_dir().context("cannot determine the current directory")?;

    let Built { elf, target, found } = match build(&prepared)? {
        BuildOutcome::Built(b) => b,
        BuildOutcome::CargoFailed(code) => return Ok(code),
    };
    let (bootloader, partition_table) = choose_boot_inputs(
        stack,
        &target_dir,
        target,
        args.bootloader,
        args.partition_table.as_deref(),
        &cwd,
        &found.manifest_dir,
    )?;
    if stack == Stack::Idf && bootloader.is_none() {
        eprintln!(
            "Warning: built bootloader not found, using espflash default (image may not boot)"
        );
    }
    if stack == Stack::Idf && partition_table.is_none() {
        eprintln!(
            "Warning: no partitions.csv in the current directory, using espflash's default partition table (run from the workspace root, or pass --partition-table)"
        );
    }
    {
        let show =
            |p: Option<&Path>, none: &str| p.map_or(none.to_string(), |p| p.display().to_string());
        let mut out = io::stdout().lock();
        writeln!(
            out,
            "Saving image of {name}\n  chip            = {}\n  bootloader      = {}\n  partition table = {}\n  output          = {}",
            chip.mcu(),
            show(bootloader.as_deref(), "(espflash default)"),
            show(partition_table.as_deref(), "(none)"),
            output.display()
        )
        .context("failed to write to stdout")?;
        out.flush().context("failed to write to stdout")?;
    }
    // A stale file must not pass for the result of this run, but it must survive a run that
    // fails: the old image moves aside and comes back unless espflash wrote a new one.
    let previous = set_aside(output)?;
    let run = crate::proc::command("espflash")
        .args(save_image_args(
            chip.mcu(),
            partition_table.as_deref(),
            bootloader.as_deref(),
            &elf,
            output,
        ))
        .env("ESPFLASH_SKIP_UPDATE_CHECK", "true")
        .status();
    let written = matches!(&run, Ok(status) if status.success() && output.is_file());
    finish_set_aside(output, previous, written);
    let status = run.map_err(board::spawn_error)?;
    if status.success() {
        anyhow::ensure!(
            written,
            "espflash exited 0 but wrote no image at {}; check the espflash output above",
            output.display()
        );
    }
    board::exit_code(status)
}

/// Move an existing `output` to a hidden sibling and return where it went; `None` when there
/// was nothing to move.
fn set_aside(output: &Path) -> anyhow::Result<Option<PathBuf>> {
    if !output.exists() {
        return Ok(None);
    }
    let mut name = std::ffi::OsString::from(".");
    name.push(output.file_name().unwrap_or_default());
    name.push(".previous");
    let aside = output.with_file_name(name);
    std::fs::rename(output, &aside)
        .with_context(|| format!("cannot replace the old {}", output.display()))?;
    Ok(Some(aside))
}

/// After the run: drop the old image when a new one was written, else put it back over whatever
/// partial file the run left. Best effort; a failure here must not hide the run's own result.
fn finish_set_aside(output: &Path, aside: Option<PathBuf>, written: bool) {
    if written {
        if let Some(aside) = aside {
            let _ = std::fs::remove_file(aside);
        }
        return;
    }
    let _ = std::fs::remove_file(output);
    if let Some(aside) = aside {
        let _ = std::fs::rename(aside, output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("rf-flash-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create dir");
            Dir(dir)
        }
        fn file(&self, rel: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            fs::write(&p, "").expect("write");
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn name_table() {
        let cases = [
            ("idf_c3_x", Stack::Idf, Chip::C3, "riscv32imc-esp-espidf"),
            ("idf_c6_x", Stack::Idf, Chip::C6, "riscv32imac-esp-espidf"),
            (
                "idf_esp32_x",
                Stack::Idf,
                Chip::Esp32,
                "xtensa-esp32-espidf",
            ),
            (
                "hal_c3_x",
                Stack::Hal,
                Chip::C3,
                "riscv32imc-unknown-none-elf",
            ),
            (
                "hal_c6_x",
                Stack::Hal,
                Chip::C6,
                "riscv32imac-unknown-none-elf",
            ),
            (
                "hal_esp32_x",
                Stack::Hal,
                Chip::Esp32,
                "xtensa-esp32-none-elf",
            ),
        ];
        for (name, stack, chip, target) in cases {
            let (s, c) = parse_name(name, None).expect(name);
            assert_eq!((s, c), (stack, chip));
            assert_eq!(c.target(s), target);
        }
        assert_eq!(Chip::C6.mcu(), "esp32c6");
    }

    #[test]
    fn s3_names_targets_and_mcu() {
        for (name, stack, target) in [
            ("idf_s3_x", Stack::Idf, "xtensa-esp32s3-espidf"),
            ("hal_s3_x", Stack::Hal, "xtensa-esp32s3-none-elf"),
        ] {
            let (s, c) = parse_name(name, None).expect(name);
            assert_eq!((s, c), (stack, Chip::S3));
            assert_eq!(c.target(s), target);
        }
        assert_eq!(Chip::S3.mcu(), "esp32s3");
    }

    #[test]
    fn resolve_without_stack_is_parse_name() {
        for (name, chip) in [
            ("idf_c3_x", None),
            ("hal_s3_x", None),
            ("idf_b3f_button", Some(Chip::C6)),
            ("idf_b3f_button", None),
            ("idf", None),
            ("foo_c3_x", None),
        ] {
            let a = resolve(name, None, chip).map_err(|e| e.to_string());
            let b = parse_name(name, chip).map_err(|e| e.to_string());
            assert_eq!(a, b, "{name}");
        }
        let e = resolve("idf_b3f_button", None, None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("pass --chip c3, c6, s3 or esp32"), "{e}");
    }

    #[test]
    fn resolve_with_stack_takes_free_names() {
        assert_eq!(
            resolve("vault_fw", Some(Stack::Idf), Some(Chip::S3)).expect("flag"),
            (Stack::Idf, Chip::S3)
        );
        // The flag beats the second token.
        assert_eq!(
            resolve("vault_c3_fw", Some(Stack::Hal), Some(Chip::S3)).expect("flag"),
            (Stack::Hal, Chip::S3)
        );
        assert_eq!(
            resolve("vault_s3_fw", Some(Stack::Idf), None).expect("token"),
            (Stack::Idf, Chip::S3)
        );
        // The prefix is not interpreted when --stack is given.
        assert_eq!(
            resolve("idf_c3_x", Some(Stack::Hal), None).expect("token"),
            (Stack::Hal, Chip::C3)
        );
        for name in ["vault_fw", "vault"] {
            let e = resolve(name, Some(Stack::Idf), None)
                .unwrap_err()
                .to_string();
            assert!(e.contains("--chip"), "{e}");
        }
    }

    #[test]
    fn chip_override_and_errors() {
        assert_eq!(
            parse_name("idf_b3f_button", Some(Chip::C3)).expect("ok"),
            (Stack::Idf, Chip::C3)
        );
        let e = parse_name("idf_b3f_button", None).unwrap_err().to_string();
        assert!(e.contains("--chip"), "{e}");
        let e = parse_name("idf", None).unwrap_err().to_string();
        assert!(e.contains("--chip"), "{e}");
        let e = parse_name("foo_c3_x", None).unwrap_err().to_string();
        assert!(e.contains("Unknown stack prefix \"foo\""), "{e}");
        assert!(e.contains("Expected hal or idf"), "{e}");
    }

    #[test]
    fn features_are_normalised() {
        assert!(normalise_features(None).is_empty());
        assert!(normalise_features(Some("")).is_empty());
        assert!(normalise_features(Some(" , ")).is_empty());
        assert_eq!(normalise_features(Some("a b,,c")), ["a", "b", "c"]);
    }

    fn metadata(extra_pkg: bool) -> String {
        let second = if extra_pkg {
            r#",{"name":"other","manifest_path":"/ws/other/Cargo.toml",
              "targets":[{"name":"dup","kind":["bin"]}]}"#
        } else {
            ""
        };
        format!(
            r#"{{"packages":[
              {{"name":"pkg-a","manifest_path":"/ws/crates/pkg-a/Cargo.toml",
               "targets":[{{"name":"pkg_a","kind":["lib"]}},
                          {{"name":"dup","kind":["bin"]}},
                          {{"name":"demo","kind":["example"]}}]}}
              {second}]}}"#
        )
    }

    #[test]
    fn metadata_bin_example_none_ambiguous() {
        let m = metadata(true);
        let f = find_target(&m, "demo").expect("example");
        assert_eq!(
            f,
            Found {
                package: "pkg-a".into(),
                kind: "example",
                manifest_dir: PathBuf::from("/ws/crates/pkg-a"),
                required_features: vec![],
            }
        );
        // A lib target of that name is not a flashable target.
        assert!(find_target(&m, "pkg_a").is_err());
        let e = find_target(&m, "missing").unwrap_err().to_string();
        assert!(e.contains("no bin or example named \"missing\""), "{e}");
        let e = find_target(&m, "dup").unwrap_err().to_string();
        assert!(
            e.contains("pkg-a (bin)") && e.contains("other (bin)"),
            "{e}"
        );
        assert_eq!(
            find_target(&metadata(false), "dup").expect("bin").kind,
            "bin"
        );
        assert!(find_target("not json", "x").is_err());
    }

    fn found(kind: &'static str) -> Found {
        Found {
            package: "pkg".into(),
            kind,
            manifest_dir: PathBuf::from("/ws/pkg"),
            required_features: vec![],
        }
    }

    fn spec(no_default_features: bool, features: &[&str]) -> BuildSpec {
        BuildSpec {
            no_default_features,
            features: features.iter().map(|f| f.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn idf_build_plan() {
        let p = build_plan(
            Stack::Idf,
            Chip::C3,
            &found("bin"),
            "idf_c3_x",
            Path::new("target/idf"),
            &spec(true, &["ota-ddi-lab"]),
        );
        assert_eq!(
            p.args.join(" "),
            "+esp build --release --target riscv32imc-esp-espidf --target-dir target/idf --bin idf_c3_x -p pkg --no-default-features --features ota-ddi-lab"
        );
        assert_eq!(
            p.env,
            [
                ("MCU", "esp32c3".to_string()),
                ("ESP_IDF_SYS_ROOT_CRATE", "pkg".to_string())
            ]
        );
        let p = build_plan(
            Stack::Idf,
            Chip::C6,
            &found("example"),
            "idf_c6_x",
            Path::new("d"),
            &BuildSpec::default(),
        );
        assert_eq!(
            p.args.join(" "),
            "+esp build --release --target riscv32imac-esp-espidf --target-dir d --example idf_c6_x -p pkg"
        );
    }

    #[test]
    fn hal_build_plan() {
        let p = build_plan(
            Stack::Hal,
            Chip::C3,
            &found("example"),
            "hal_c3_x",
            Path::new("target/hal"),
            &spec(false, &["jtag-serial", "embassy"]),
        );
        assert_eq!(
            p.args.join(" "),
            "build -p pkg --target riscv32imc-unknown-none-elf --target-dir target/hal --example hal_c3_x --no-default-features --features esp32c3,rt,unstable,jtag-serial,embassy"
        );
        assert!(p.env.is_empty());
    }

    #[test]
    fn release_and_build_std_reach_the_plan() {
        let with = BuildSpec {
            release: true,
            build_std: Some("core,alloc".into()),
            ..Default::default()
        };
        let p = build_plan(
            Stack::Hal,
            Chip::C3,
            &found("example"),
            "hal_c3_x",
            Path::new("d"),
            &with,
        );
        assert_eq!(
            p.args.join(" "),
            "build --release -Zbuild-std=core,alloc -p pkg --target riscv32imc-unknown-none-elf --target-dir d --example hal_c3_x --no-default-features --features esp32c3,rt,unstable"
        );
        // idf is always release; --release adds nothing, build-std goes after `build`.
        let p = build_plan(
            Stack::Idf,
            Chip::C3,
            &found("bin"),
            "idf_c3_x",
            Path::new("d"),
            &with,
        );
        assert_eq!(
            p.args.join(" "),
            "+esp build --release -Zbuild-std=core,alloc --target riscv32imc-esp-espidf --target-dir d --bin idf_c3_x -p pkg"
        );
    }

    #[test]
    fn merge_features_orders_and_dedupes() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let implied = v(&["esp32c3", "rt", "unstable"]);
        assert_eq!(
            merge_features(
                &implied,
                &v(&["a"]),
                &v(&["esp32c3", "examples", "a", "bench"])
            ),
            ["a", "examples", "bench"]
        );
        assert_eq!(
            merge_features(&[], &v(&["x", "x"]), &v(&["y", "x"])),
            ["x", "y"]
        );
        assert!(merge_features(&implied, &[], &[]).is_empty());
    }

    #[test]
    fn required_features_come_from_metadata() {
        let m = r#"{"packages":[{"name":"p","manifest_path":"/w/p/Cargo.toml","targets":[
            {"name":"a","kind":["example"],"required-features":["x","y"]},
            {"name":"b","kind":["example"]}]}]}"#;
        assert_eq!(
            find_target(m, "a").expect("a").required_features,
            ["x", "y"]
        );
        assert!(find_target(m, "b").expect("b").required_features.is_empty());
    }

    #[test]
    fn elf_paths() {
        let d = Path::new("d");
        assert_eq!(
            elf_path(d, "t", Stack::Idf, "bin", "n"),
            Path::new("d/t/release/n")
        );
        assert_eq!(
            elf_path(d, "t", Stack::Hal, "example", "n"),
            Path::new("d/t/debug/examples/n")
        );
        assert_eq!(
            elf_path_in(d, "t", Stack::Hal, true, "example", "n"),
            Path::new("d/t/release/examples/n")
        );
        assert_eq!(
            elf_path_in(d, "t", Stack::Idf, false, "bin", "n"),
            Path::new("d/t/release/n")
        );
    }

    #[test]
    fn bootloader_zero_one_several() {
        let d = Dir::new("bl");
        let t = "tgt";
        assert_eq!(find_bootloader(&d.0, t).expect("zero"), None);
        let one = d.file("tgt/release/build/esp-idf-sys-aaa/out/build/bootloader/bootloader.bin");
        // A directory without the file and an unrelated crate are ignored.
        fs::create_dir_all(d.0.join("tgt/release/build/esp-idf-sys-empty/out")).expect("mkdir");
        d.file("tgt/release/build/other-bbb/out/build/bootloader/bootloader.bin");
        assert_eq!(find_bootloader(&d.0, t).expect("one"), Some(one));
        d.file("tgt/release/build/esp-idf-sys-ccc/out/build/bootloader/bootloader.bin");
        let e = find_bootloader(&d.0, t).unwrap_err().to_string();
        assert!(
            e.contains("esp-idf-sys-aaa") && e.contains("esp-idf-sys-ccc"),
            "{e}"
        );
        assert!(e.contains("nothing flashed"), "{e}");
    }

    #[test]
    fn partition_table_precedence() {
        let d = Dir::new("pt");
        let cwd = d.0.join("ws");
        let man = d.0.join("ws/crates/pkg");
        fs::create_dir_all(&man).expect("mkdir");
        let none = |s| choose_partition_table(None, s, &cwd, &man).expect("ok");
        assert_eq!(none(Stack::Idf), None);
        assert_eq!(none(Stack::Hal), None);
        d.file("ws/partitions.csv");
        assert_eq!(none(Stack::Idf), Some(PathBuf::from("partitions.csv")));
        // The workspace file is not used for HAL.
        assert_eq!(none(Stack::Hal), None);
        d.file("ws/crates/pkg/partitions.csv");
        assert_eq!(none(Stack::Hal), Some(man.join("partitions.csv")));
        // The flag wins over both, and must exist.
        let flag = d.file("custom.csv");
        assert_eq!(
            choose_partition_table(Some(&flag), Stack::Idf, &cwd, &man).expect("flag"),
            Some(flag)
        );
        let e = choose_partition_table(Some(&d.0.join("nope.csv")), Stack::Hal, &cwd, &man)
            .unwrap_err()
            .to_string();
        assert!(e.contains("nope.csv"), "{e}");
    }

    #[test]
    fn espflash_argv() {
        let a = espflash_args(
            "esp32c3",
            Some(Path::new("/dev/p")),
            Some(Path::new("pt.csv")),
            Some(Path::new("bl.bin")),
            Path::new("app"),
        );
        let a: Vec<_> = a.iter().map(|s| s.to_string_lossy()).collect();
        assert_eq!(
            a.join(" "),
            "flash --chip esp32c3 --port /dev/p --partition-table pt.csv --bootloader bl.bin app"
        );
        let a = espflash_args("esp32s3", None, None, None, Path::new("app"));
        assert_eq!(a, ["flash", "--chip", "esp32s3", "app"]);
    }

    #[test]
    fn a_failed_save_image_run_gives_the_old_image_back() {
        let d = Dir::new("set-aside-failed");
        let out = d.0.join("app.bin");
        fs::write(&out, "old").expect("write");
        let aside = set_aside(&out).expect("aside");
        assert!(!out.exists(), "the stale image must not stay at OUTPUT");
        fs::write(&out, "partial").expect("write");
        finish_set_aside(&out, aside, false);
        assert_eq!(fs::read_to_string(&out).expect("read"), "old");
        assert!(!d.0.join(".app.bin.previous").exists());
    }

    #[test]
    fn a_good_save_image_run_drops_the_old_image() {
        let d = Dir::new("set-aside-ok");
        let out = d.0.join("app.bin");
        fs::write(&out, "old").expect("write");
        let aside = set_aside(&out).expect("aside");
        fs::write(&out, "new").expect("write");
        finish_set_aside(&out, aside, true);
        assert_eq!(fs::read_to_string(&out).expect("read"), "new");
        assert!(!d.0.join(".app.bin.previous").exists());
        assert!(set_aside(&d.0.join("none.bin")).expect("none").is_none());
    }
}

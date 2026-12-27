//! Command-line surface: clap derives `--help`, `--version` and usage errors (exit 2).

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::board::IdMac;
use crate::flash::{Chip, Stack};
use crate::portal::PortalUrl;

#[derive(Parser)]
#[command(version, about, arg_required_else_help = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
    /// Consumer repo with bench/bench.toml, read by `list`; the fallback of `wave check --repo` [default: current directory]
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum Command {
    /// List the bench scenarios
    List,
    /// Probe connected boards, or pick the port of one bench board
    #[command(after_help = DETECT_AFTER_HELP)]
    Detect(DetectArgs),
    /// Run a job on a bench board
    Run,
    /// Build here, run the check on a remote bench host
    #[command(after_help = SUBMIT_AFTER_HELP)]
    Submit(SubmitArgs),
    /// Host-machine tooling (toolchain and build environment)
    Host {
        #[command(subcommand)]
        command: HostCommand,
    },
    /// Attached-board tooling (via espflash)
    Board {
        #[command(subcommand)]
        command: BoardCommand,
    },
    /// Fleet tooling: version proposal and release bundles (Eclipse hawkBit Management API)
    Fleet {
        #[command(subcommand)]
        command: FleetCommand,
    },
    /// Wave version gate: requirements and pins against a rustyfarian-ci wave file
    Wave {
        #[command(subcommand)]
        command: WaveCommand,
    },
    /// Device provisioning through its setup portal: join the access point, submit the form
    Portal {
        #[command(subcommand)]
        command: PortalCommand,
    },
}

const WAVE_CHECK_AFTER_HELP: &str = "\
Reads files only: no cargo, no network, nothing is written (`git ls-files` lists the repo's files).
Wave files: --waves DIR, else $RUSTYFARIAN_CI/conventions/waves. The wave is the one the root
Cargo.toml declares in [workspace.metadata.rustyfarian] (or [package.metadata.rustyfarian]), unless
--wave names another. Findings go to stdout; with GITHUB_ACTIONS=true each also prints an annotation.

Exit codes:
  0  no failing finding (warnings are fine)
  1  at least one failing finding, or a runtime error (error: ...)
  2  bad usage (also a --repo that is not a directory), no wave files, or an unreadable wave file";

const WAVE_CANARY_AFTER_HELP: &str = "\
Resolves the latest published version of every [family] crate together, in a scratch crate with
every feature on, and runs `cargo generate-lockfile` and `cargo metadata` there (needs cargo and the
network). Nothing is built. Fails when a one-copy crate resolves twice, or outside the wave; the
crate that asked for a stray copy is named only when a crate resolves more than once. A completed
run names the scratch directory in its title (it is kept); the two early stops keep a short title.
Each --patch must resolve from its PATH: a patch cargo does not use fails W13 naming the crate and
the path, and a pre-release checkout cannot be canaried (the scratch requirement \"*\" skips it).
With --patch one more call, `cargo metadata --locked`, checks that the package cargo took is the one
at PATH: another checkout (a [patch] in a `.cargo/config.toml`, or a path dependency) fails W13
naming both directories. A family or one-copy crate that resolves from a local path without its own
--patch also fails W13. The scratch crate is its own workspace root, so --keep DIR inside a Cargo
workspace works. $CARGO_HOME/config.toml and every `.cargo/config.toml` above DIR (or the
temporary directory) still reach the resolve. A non-empty DIR that is not an earlier scratch crate
is refused. Wave files: --waves DIR, else $RUSTYFARIAN_CI/conventions/waves.

Exit codes:
  0  no failing finding
  1  at least one failing finding (also: the family does not resolve), or a runtime error
     (error: ...), such as an unknown --wave, a refused --keep or cargo not runnable
  2  bad usage (also the same --patch crate twice), no wave files, or an unreadable wave file";

const SUBMIT_AFTER_HELP: &str = "\
Environment:
  RUSTYFARIAN_BENCH_URL    the bench host's base URL, when --bench is not given (empty = unset)
  RUSTYFARIAN_BENCH_TOKEN  bearer token, printable ASCII; over plain http only to loopback
  RUSTYFARIAN_BENCH_CA     PEM file with the one CA that signed the bench's certificate (https)

Exit codes:
  0    submitted; with --wait, the verdict is pass
  1    a build or image command failed; with --wait, any other verdict
  2    bad config, a scenario the bench cannot run, or the bench refused or was unreachable
  3    with --wait: the verdict is unverified or incomplete
  130  stopped with Ctrl-C (a job already submitted keeps running on the bench host)";

const DETECT_AFTER_HELP: &str = "\
Without TARGET: probes every candidate serial port once with `espflash board-info` and prints
one line per port. With TARGET (an example, `board/check` or a board key): finds that board by
chip and MAC, or by USB VID:PID for boards with detect = false, and prints only its port.
Diagnostics then go to stderr, so `port=$(rustyfarian-cli detect s3)` is safe.

Exit codes:
  0  ports listed, or the board's port printed
  1  no candidate port, espflash not runnable, or no board chosen (error: ...)
  2  bad bench definition, unknown target, or bad usage";

/// What `--detect-timeout` takes: seconds, above zero. The messages are the Python client's.
fn positive_seconds(text: &str) -> Result<f64, String> {
    let seconds: f64 = text
        .trim()
        .parse()
        .map_err(|_| format!("not a number: '{text}'"))?;
    // `x > 0.0` rather than `x <= 0.0` on the failing side: NaN must be refused too.
    if seconds > 0.0 {
        Ok(seconds)
    } else {
        Err(format!("must be greater than 0: '{text}'"))
    }
}

/// The flags of `detect`: bare it is a diagnostic, with TARGET it selects a board.
#[derive(clap::Args)]
pub struct DetectArgs {
    /// Example, `board/check` or board key: print the port of that board
    pub target: Option<String>,
    /// Use this port for the board; checked against usb_id/usb_serial when the board has them
    #[arg(long, value_name = "PORT", requires = "target")]
    pub port: Option<String>,
    /// Give up on a missing board after this long [default: wait for it]
    #[arg(
        long,
        value_name = "SECONDS",
        value_parser = positive_seconds,
        allow_negative_numbers = true,
        requires = "target"
    )]
    pub detect_timeout: Option<f64>,
    /// Refuse to guess between boards of the same chip; pin one with `mac`
    #[arg(long, requires = "target")]
    pub unique_board: bool,
}

/// The flags of `submit`, as the Python client's `submit` takes them.
#[derive(clap::Args)]
pub struct SubmitArgs {
    /// Board key, e.g. `s3`
    pub board: String,
    /// Example name
    pub example: String,
    /// The bench host's base URL [default: $RUSTYFARIAN_BENCH_URL]
    #[arg(long, value_name = "URL")]
    pub bench: Option<String>,
    /// Check on the board, when several list the example
    #[arg(long)]
    pub check: Option<String>,
    /// Flash image to upload instead of building one (skips the build and the `image` command)
    #[arg(long, value_name = "PATH")]
    pub image: Option<PathBuf>,
    /// Skip the build; the `image` command still runs
    #[arg(long)]
    pub no_build: bool,
    /// Wait for the verdict and exit with it
    #[arg(long)]
    pub wait: bool,
}

/// What `board flash` and `board build` share, so the two cannot drift apart.
#[derive(clap::Args)]
pub struct BuildOpts {
    /// Binary or example name, e.g. idf_c3_watchtower_spiel
    pub name: String,
    /// Cargo features, comma- or space-separated (may be empty); the target's
    /// `required-features` are added automatically
    pub features: Option<String>,
    /// Pass --no-default-features to the IDF build (always on for hal_*)
    #[arg(long)]
    pub no_default_features: bool,
    /// Chip, when the name does not carry it as its second `_` token
    #[arg(long, value_enum)]
    pub chip: Option<Chip>,
    /// Cargo target directory [default: target/idf for idf_*, target/hal for hal_*]
    #[arg(long, value_name = "DIR")]
    pub target_dir: Option<PathBuf>,
    /// Stack, instead of the `idf_`/`hal_` name prefix; the name is then free
    #[arg(long, value_enum)]
    pub stack: Option<Stack>,
    /// Build hal in release mode [default: debug]; idf is always release, so this has no
    /// effect there
    #[arg(long)]
    pub release: bool,
    /// Pass -Zbuild-std=CRATES to cargo, e.g. core,alloc; needs a nightly or esp toolchain
    #[arg(long, value_name = "CRATES")]
    pub build_std: Option<String>,
}

#[derive(Subcommand)]
pub enum WaveCommand {
    /// Check one repo's requirements and pins against its wave
    #[command(after_help = WAVE_CHECK_AFTER_HELP)]
    Check(WaveCheckArgs),
    /// Resolve the latest published family crates together and look for a second copy
    #[command(after_help = WAVE_CANARY_AFTER_HELP)]
    Canary(WaveCanaryArgs),
}

/// `CRATE=PATH`: split at the first `=`, both halves non-empty.
fn patch_arg(text: &str) -> Result<(String, PathBuf), String> {
    match text.split_once('=') {
        Some((krate, path))
            if !krate.is_empty()
                && krate
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && !path.is_empty() =>
        {
            Ok((krate.to_string(), PathBuf::from(path)))
        }
        _ => Err("expected CRATE=PATH, with CRATE of letters, digits, `_` and `-`".to_string()),
    }
}

/// A path that is not empty: `""` would resolve to the current directory.
fn non_empty_path(text: &str) -> Result<PathBuf, String> {
    if text.is_empty() {
        Err("must not be empty".to_string())
    } else {
        Ok(PathBuf::from(text))
    }
}

/// The flags of `wave canary`, as the prototype's `canary` takes them.
#[derive(clap::Args)]
pub struct WaveCanaryArgs {
    /// Directory of wave files [default: $RUSTYFARIAN_CI/conventions/waves]
    #[arg(long, value_name = "DIR")]
    pub waves: Option<PathBuf>,
    /// Canary this wave [default: the current wave]
    #[arg(long, value_name = "NAME")]
    pub wave: Option<String>,
    /// Resolve CRATE from a checkout, before publishing; fails if cargo does not use it (repeatable, once per crate)
    #[arg(long, value_name = "CRATE=PATH", value_parser = patch_arg)]
    pub patch: Vec<(String, PathBuf)>,
    /// Write the scratch crate here instead of a temporary directory
    #[arg(long, value_name = "DIR", value_parser = non_empty_path)]
    pub keep: Option<PathBuf>,
}

/// The flags of `wave check`, as the prototype's `check` takes them.
#[derive(clap::Args)]
pub struct WaveCheckArgs {
    /// Repo to check [default: the top-level --repo, else the current directory]
    #[arg(long, value_name = "DIR")]
    pub repo: Option<PathBuf>,
    /// Directory of wave files [default: $RUSTYFARIAN_CI/conventions/waves]
    #[arg(long, value_name = "DIR")]
    pub waves: Option<PathBuf>,
    /// Check against this wave instead of the declared one
    #[arg(long, value_name = "NAME")]
    pub wave: Option<String>,
    /// Release gate: any wave other than the current one fails
    #[arg(long)]
    pub release: bool,
}

/// The longest partition label ESP-IDF allows.
const MAX_LABEL_BYTES: usize = 16;

/// A partition label as ESP-IDF allows: 1 to 16 bytes, ASCII graphic, and no comma (the CSV separator).
fn parse_label(s: &str) -> Result<String, String> {
    if s.is_empty() || s.len() > MAX_LABEL_BYTES {
        return Err(format!("must be 1 to {MAX_LABEL_BYTES} bytes long"));
    }
    if !s.bytes().all(|b| b.is_ascii_graphic() && b != b',') {
        return Err("must be printable ASCII without spaces or commas".to_string());
    }
    Ok(s.to_string())
}

#[derive(Subcommand)]
pub enum BoardCommand {
    /// Show chip and flash info of the attached board
    Info,
    /// Print the device id: the SoftAP MAC's last two bytes, optionally prefixed
    ///
    /// With MAC (the base MAC as `espflash board-info` prints it) nothing touches the
    /// board. Without it, the MAC is read from the attached board, which RESETS the
    /// board. The port is picked as in `board info` (ESPFLASH_PORT, else the single
    /// USB serial port). The id is the last two bytes of base MAC + 1, e.g.
    /// 02:00:00:00:97:28 gives 9729. Only the id goes to stdout.
    DeviceId {
        /// Base MAC address, six colon-separated hex bytes; read from the board if omitted
        mac: Option<String>,
        /// Text and a dash put before the id, e.g. `rgb-clock` gives rgb-clock-9729
        #[arg(long, value_parser = clap::builder::NonEmptyStringValueParser::new())]
        prefix: Option<String>,
    },
    /// Build a binary with cargo and flash it with espflash; never opens a monitor
    ///
    /// Run from the consumer's workspace root, or from a standalone package. NAME is
    /// `idf_<chip>_<demo>` (ESP-IDF stack, release build) or `hal_<chip>_<demo>`
    /// (esp-hal stack, debug build); the package and bin/example kind are looked up with
    /// `cargo metadata`. With `--stack` NAME is free (e.g. vault_fw) and the chip is
    /// `--chip`, else the second `_` token. FEATURES is comma- or space-separated and
    /// may be empty. The port is `--port`, else as in `board info`. The bootloader is
    /// the IDF-built one of the build, or `--bootloader`. espflash always gets
    /// `--chip <mcu>`, so a different attached board fails instead of being flashed.
    /// This command never opens a monitor; use `board monitor`.
    Flash {
        #[command(flatten)]
        build: BuildOpts,
        /// Partition table CSV [default: ./partitions.csv (idf) or the package's (hal), if present]
        #[arg(long, value_name = "FILE")]
        partition_table: Option<PathBuf>,
        /// Serial port; wins over ESPFLASH_PORT and detection
        #[arg(long)]
        port: Option<PathBuf>,
        /// Bootloader image, used as is instead of the IDF-built one (either stack)
        #[arg(long, value_name = "FILE")]
        bootloader: Option<PathBuf>,
    },
    /// Build a binary exactly as `board flash` would, then stop; never touches a port
    ///
    /// Takes the same NAME, FEATURES and build flags as `board flash` and runs the same
    /// cargo command (stack, chip, required-features and Xtensa toolchain handling
    /// included), but has none of flash's port, partition-table or bootloader options
    /// and never runs espflash. The exit code is cargo's.
    Build {
        #[command(flatten)]
        build: BuildOpts,
    },
    /// Build a binary as `board flash` would, then write a merged image file; never touches a port
    ///
    /// Takes the same NAME, FEATURES and build flags as `board flash`, with the same
    /// bootloader and partition-table choice, then runs `espflash save-image --merge`
    /// into OUTPUT. No port is looked up or opened, so no board needs to be attached.
    /// OUTPUT's directory must exist. An existing OUTPUT is moved aside to `.<name>.previous`,
    /// restored if espflash fails or writes nothing, and deleted on success; after a Ctrl-C
    /// the old image stays at `.<name>.previous`. The exit code is cargo's or espflash's.
    SaveImage {
        #[command(flatten)]
        build: BuildOpts,
        /// Partition table CSV [default: ./partitions.csv (idf) or the package's (hal), if present]
        #[arg(long, value_name = "FILE")]
        partition_table: Option<PathBuf>,
        /// Bootloader image, used as is instead of the IDF-built one (either stack)
        #[arg(long, value_name = "FILE")]
        bootloader: Option<PathBuf>,
        /// Image file to write; an existing one is kept as `.<name>.previous` until espflash succeeds
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
    },
    /// Erase one named partition of the attached board: wraps `espflash erase-region`
    ///
    /// LABEL is looked up in the partition table (--partition-table, default
    /// ./partitions.csv) by exact, case-sensitive name: `nvs` never matches `nvs_keys`, and a
    /// label that is missing or listed twice is refused. The table is read once and only the
    /// row's offset and size go to espflash (`erase-region`), so the file cannot change
    /// between the check and the erase. A blank, suffixed (24K), non-numeric, zero, 4 KiB
    /// unaligned offset or size is refused, and so is an end beyond 32 bits. --chip is required and passed on, so a
    /// different attached board fails instead of being erased. With --expect-offset and
    /// --expect-size (both, decimal or 0x-hex) the row must match exactly, else nothing runs;
    /// without them a note says no location check was made. The port is `--port`, else
    /// ESPFLASH_PORT, else the single USB serial port; no port or several is refused and
    /// espflash is never started. --dry-run does every check, prints the espflash command
    /// line on stdout and runs nothing.
    ///
    /// Exit codes: 0 success or dry run; espflash's own code if it fails; 1 refusal or
    /// runtime error; 2 bad usage.
    #[command(name = "erase-parts")]
    ErasePart {
        /// Partition name, 1 to 16 printable ASCII characters, no comma
        #[arg(value_name = "LABEL", value_parser = parse_label)]
        label: String,
        /// Chip of the attached board
        #[arg(long, value_enum)]
        chip: Chip,
        /// Partition table CSV [default: ./partitions.csv]
        #[arg(long, value_name = "FILE")]
        partition_table: Option<PathBuf>,
        /// Serial port; wins over ESPFLASH_PORT and detection
        #[arg(long)]
        port: Option<PathBuf>,
        /// Refuse unless the table puts LABEL at this offset (decimal or 0x-hex); needs --expect-size
        #[arg(long, value_name = "N", value_parser = crate::partitions::parse_number, requires = "expect_size")]
        expect_offset: Option<u64>,
        /// Refuse unless the table gives LABEL this size (decimal or 0x-hex); needs --expect-offset
        #[arg(long, value_name = "N", value_parser = crate::partitions::parse_number, requires = "expect_offset")]
        expect_size: Option<u64>,
        /// Run every check and print the espflash command line, but do not run it
        #[arg(long)]
        dry_run: bool,
    },
    /// Show the board's serial log: wraps `espflash monitor`
    ///
    /// Runs `--non-interactive` (plain log, no key handling) unless `--interactive` is
    /// given. espflash resets the board before it listens, so the first seconds of the
    /// boot log may already be gone. The port is `--port`, else as in `board info`.
    /// Without `--seconds` it runs until Ctrl-C. With `--seconds` it stops after that
    /// time and exits 0; if espflash ends first, its own exit code is passed through.
    /// The log is espflash's stdout; with `--output` it goes to stdout and to the file.
    Monitor {
        /// Serial port; wins over ESPFLASH_PORT and detection
        #[arg(long)]
        port: Option<PathBuf>,
        /// Stop after this many seconds (at least 1) and exit 0 [default: run until Ctrl-C]
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        seconds: Option<u64>,
        /// Also write the log to FILE (created or truncated; its directory must exist)
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,
        /// Hand the terminal to espflash's interactive monitor (keys such as Ctrl-R reset
        /// the board); needs a terminal, so it cannot be combined with --seconds or --output
        #[arg(long, conflicts_with_all = ["seconds", "output"])]
        interactive: bool,
    },
}

const PORTAL_OPEN_AFTER_HELP: &str = "\
Environment:
  PORTAL_PSK           the access point's passphrase for --psk (set, even empty, wins; else a
                       no-echo prompt on the terminal; never a flag or a file)
  PORTAL_WIFI_DEVICE   macOS Wi-Fi device, when --wifi-device is not given

The passphrase goes on the argv of networksetup or nmcli, so `ps` shows it while that tool runs:
an accepted exception. This machine leaves its current Wi-Fi network until the device restarts.

Exit codes:
  0  joined, and the portal answers
  1  the join failed, the portal does not answer, or another runtime error
  2  bad usage";

const PORTAL_SUBMIT_AFTER_HELP: &str = "\
Reads the portal's form, then posts only the fields it has. A value comes from its flag, else its
variable (set, even empty), else the form's prefill; wifi_ssid, and mqtt_uri when the form has
it, must end non-empty. Secrets (wifi_pass, mqtt_pass, ddi_token) come from their variable, else a
no-echo prompt, and only when the form has the field; they are never shown. The nonce stays secret.

Environment:
  PORTAL_WIFI_SSID, PORTAL_MQTT_URI, PORTAL_MQTT_USER, PORTAL_MQTT_CLIENT, PORTAL_OTA_URL,
  PORTAL_DEV_NAME      the matching flag's default
  PORTAL_WIFI_PASS, PORTAL_MQTT_PASS, PORTAL_DDI_TOKEN   the secrets

Exit codes:
  0  saved: the device restarts and joins the network
  1  nothing changed: the portal is unreachable or rejected the form (400, 403), or another error
  2  bad usage
  3  outcome unknown: the portal says its session is finished (409), or the request was sent and
     no answer came; the device may have saved. Check that it joined before running again.
     Never retried.";

#[derive(Subcommand)]
pub enum PortalCommand {
    /// Join a device's setup access point and wait for its portal: `networksetup` or `nmcli`
    ///
    /// The access point is <PREFIX>-<SUFFIX> (prefix Rustyfarian) or the whole name with --ssid.
    /// SUFFIX is never derived from a MAC address: the digits differ by firmware (esp-hal uses
    /// the last two bytes of the base MAC, IDF the base MAC plus one). Use the four hex digits
    /// the device's screen or boot log shows. The portal is then polled for a short while.
    #[command(after_help = PORTAL_OPEN_AFTER_HELP)]
    Open(PortalOpenArgs),
    /// Fill in and post the setup portal's form (joined with `portal open` first)
    ///
    /// Run `portal open` first: the form is read from the device's own network.
    #[command(after_help = PORTAL_SUBMIT_AFTER_HELP)]
    Submit(PortalSubmitArgs),
    /// Give one board its own portal password: store it with sops, write it to `portal_psk`
    ///
    /// Makes a random 24-character password, files it as `pending_password` in the sops store
    /// under the board's full MAC, writes the 4096-byte `RCPK` record to the `portal_psk`
    /// partition with `espflash write-bin`, reads the sector back, and only then makes the
    /// password the entry's `ap_password`. The sector's offset comes from --partition-table (its
    /// `portal_psk` row must be 0x1000 long); unless --no-board-table the board's own table at
    /// 0x8000 must agree. --chip is required and passed on, so another chip is refused. The port
    /// is --port, else ESPFLASH_PORT, else the single USB serial port; none or several is
    /// refused. The MAC is read again before every step that changes something. --dry-run does
    /// the local checks and the port choice, prints each step, and touches neither the board,
    /// sops nor the store.
    #[command(after_help = PORTAL_PSK_AFTER_HELP)]
    Psk(PortalPskArgs),
}

const PORTAL_PSK_AFTER_HELP: &str = "\
The password never reaches an argument, an environment variable, stdout, stderr or a log: sops
gets it on stdin, and output of sops or espflash is shown with it replaced by ***.
PORTAL_PSK is not read by this command. Needs `sops` (with a working key for the store) and
`espflash` on PATH.

Temp files: the sector and the sectors read back from the board hold the password in clear text.
They live in a private directory (rustyfarian-portal-psk-*, mode 700, files 600) of the system
temp directory, removed on exit, Ctrl-C, SIGTERM and SIGHUP (a closed terminal). A second signal
ends the run at once, and a kill or a power cut ends it too; all three leave the directory and the
store lock behind. The next run removes such directories once they are older than an hour; the
lock is removed by hand.

Exit codes:
  0  written, read back and stored
  1  refused or failed before a usable pending_password was stored or found, or the store holds
     a corrupt password for this board (correct it first): the board was not written
  2  bad usage
  3  a usable pending_password is on file (the new password, or an earlier run's that
     reconciliation found), and something failed or was interrupted: the next run reconciles it
espflash's and sops's own exit codes are never passed through.";

#[derive(clap::Args, Debug)]
pub struct PortalPskArgs {
    /// Chip of the attached board
    #[arg(long, value_enum)]
    pub chip: Chip,
    /// Partition table CSV with the `portal_psk` row [default: ./partitions.csv]
    #[arg(long, value_name = "CSV")]
    pub partition_table: Option<PathBuf>,
    /// The sops-encrypted store [default: shared-secrets/portal-psk.yaml]
    #[arg(long, value_name = "FILE")]
    pub store: Option<PathBuf>,
    /// Name before the four digits of the device id kept in the store (a label; the entry's key
    /// is the full MAC) [default: the four digits alone]
    #[arg(long, value_name = "PREFIX", value_parser = crate::portal::parse_prefix)]
    pub prefix: Option<String>,
    /// Which MAC the four digits come from: `softap` is the base MAC with byte 5 plus one, `base`
    /// keeps bytes 4 and 5 as they are
    #[arg(long, value_enum, default_value_t = IdMac::Softap)]
    pub(crate) id_mac: IdMac,
    /// esp-hal tier: the board has no partition table at 0x8000, skip that check
    #[arg(long)]
    pub no_board_table: bool,
    /// Serial port; wins over ESPFLASH_PORT and detection (none or several is refused)
    #[arg(long)]
    pub port: Option<PathBuf>,
    /// Run the local checks and the port choice, print each step, and touch nothing
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(clap::Args)]
pub struct PortalOpenArgs {
    /// Last four hex digits of the access point name, as the device shows them (not from a MAC)
    #[arg(
        value_name = "SUFFIX",
        value_parser = crate::portal::parse_suffix,
        required_unless_present = "ssid",
        conflicts_with = "ssid"
    )]
    pub suffix: Option<String>,
    /// The whole access point name instead of PREFIX-SUFFIX (1 to 32 bytes, used as given)
    #[arg(long, value_name = "NAME", value_parser = crate::portal::parse_ssid)]
    pub ssid: Option<String>,
    /// Name before -SUFFIX
    #[arg(
        long,
        value_name = "PREFIX",
        default_value = "Rustyfarian",
        value_parser = crate::portal::parse_prefix,
        conflicts_with = "ssid"
    )]
    pub prefix: String,
    /// The access point has a passphrase: asked for (no echo) unless PORTAL_PSK is set
    #[arg(long)]
    pub psk: bool,
    /// macOS Wi-Fi device [default: $PORTAL_WIFI_DEVICE, else the "Wi-Fi" hardware port]
    #[arg(long, value_name = "DEV")]
    pub wifi_device: Option<String>,
    /// The portal's address: plain http to a private, link-local or loopback IPv4 address
    #[arg(long, value_name = "URL", default_value = "http://192.168.4.1", value_parser = crate::portal::parse_url)]
    pub url: PortalUrl,
}

#[derive(clap::Args)]
pub struct PortalSubmitArgs {
    /// The portal's address: plain http to a private, link-local or loopback IPv4 address
    #[arg(long, value_name = "URL", default_value = "http://192.168.4.1", value_parser = crate::portal::parse_url)]
    pub url: PortalUrl,
    /// Wi-Fi network the device joins [default: $PORTAL_WIFI_SSID, else the form's value]
    #[arg(long, value_name = "SSID")]
    pub wifi_ssid: Option<String>,
    /// MQTT broker URI [default: $PORTAL_MQTT_URI, else the form's value]
    #[arg(long, value_name = "URI")]
    pub mqtt_uri: Option<String>,
    /// MQTT user [default: $PORTAL_MQTT_USER, else the form's value]
    #[arg(long, value_name = "USER")]
    pub mqtt_user: Option<String>,
    /// MQTT client id [default: $PORTAL_MQTT_CLIENT, else the form's value]
    #[arg(long, value_name = "ID")]
    pub mqtt_client: Option<String>,
    /// OTA update URL [default: $PORTAL_OTA_URL, else the form's value]
    #[arg(long, value_name = "URL")]
    pub ota_url: Option<String>,
    /// Device name [default: $PORTAL_DEV_NAME, else the form's value]
    #[arg(long, value_name = "NAME")]
    pub dev_name: Option<String>,
    /// When the form has mqtt_user and it ends empty, use the device name
    #[arg(long)]
    pub mqtt_user_from_dev_name: bool,
}

#[derive(Subcommand)]
pub enum FleetCommand {
    /// Build the DDI lab image of an idf_* binary and write the fleet's release bundle
    ///
    /// Run from the consumer's workspace root, with DDI_BASE_URL exported (this tool
    /// does not read the consumer's dotenv file; `just` loads it). Builds with
    /// `--features ota-ddi-lab`, wraps the ELF with `espflash save-image`, checks the
    /// image against the OTA slot of partitions.csv and its header, then writes
    /// tmp/ddi-bundle/<BINARY>-v<VERSION>.bin with .sha256, .version and .chip
    /// (never .sig). The previous bundle of the same name is removed just before the
    /// build starts (after every pre-build check has passed), so a failed build leaves
    /// none; a refused image or a failed step after the build removes the new one.
    ///
    /// Without VERSION the fleet's Management API is asked for the versions in use
    /// and `version [<proposal>]: ` is prompted on stderr; an empty line accepts it.
    /// With VERSION a version the fleet already used is refused. If the fleet cannot
    /// be asked, a hint is printed and the build goes on; `--offline` skips the fleet
    /// entirely. Fleet access is as for `fleet next-version`.
    ///
    /// FLEET_ROOT_CERT is required unless --offline: the PEM file with the one root certificate of the fleet
    /// backend. Nothing else is trusted, no public CA.
    ///
    /// This builds a bundle on this machine; to list the bundles the fleet backend already
    /// stores, see `fleet bundles`.
    Bundle {
        /// ESP-IDF binary or example, e.g. idf_c3_watchtower_spiel
        binary: String,
        /// MAJOR.MINOR.PATCH, each at most 65535; asked for if omitted
        version: Option<String>,
        /// Also consider this device's version (the higher of its installed set and its
        /// reported `version` attribute) when proposing or warning
        #[arg(long, value_name = "ID", conflicts_with = "offline")]
        device: Option<String>,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL", conflicts_with = "offline")]
        mgmt_url: Option<String>,
        /// Do not contact the fleet: no credentials, no hint, no version check
        #[arg(long)]
        offline: bool,
        /// Chip, when the name does not carry it as its second `_` token
        #[arg(long, value_enum)]
        chip: Option<Chip>,
        /// Cargo target directory
        #[arg(long, value_name = "DIR")]
        target_dir: Option<PathBuf>,
        /// Flash size passed to `espflash save-image`: 256kb, 512kb, 1mb ... 128mb
        #[arg(long, value_name = "SIZE", default_value = "4mb", value_parser = flash_size)]
        flash_size: String,
    },
    /// Print the next free version of a binary, proposed from the fleet backend
    ///
    /// Asks the Management API (standard Eclipse hawkBit endpoints, so a real hawkBit
    /// server and the lab fleet backend both work) for every version of BINARY and
    /// prints the highest plus one patch, or 0.1.0 if there is none. Only the version
    /// goes to stdout; failures go to stderr with a non-zero exit (3 backend not
    /// reachable, 4 credentials rejected or no terminal to ask on, 1 anything else, including
    /// only one of FLEET_MGMT_USER and FLEET_MGMT_PASSWORD being set).
    ///
    /// The URL is --mgmt-url, else FLEET_MGMT_URL, else https://127.0.0.1:8081. It is
    /// https only (TLS 1.3), to the IP address the server certificate names; plain http://
    /// and https://localhost are refused. Credentials: FLEET_MGMT_USER and
    /// FLEET_MGMT_PASSWORD (both or neither; the password is at least 16 bytes), else a no-echo prompt on the terminal.
    ///
    /// FLEET_ROOT_CERT is required: the PEM file with the one root certificate of the fleet
    /// backend. Nothing else is trusted, no public CA.
    NextVersion {
        /// Binary name, e.g. idf_c3_watchtower_spiel; modules named BINARY or BINARY-v* count
        binary: String,
        /// Also consider this device's version: the higher of its installed set and its
        /// reported `version` attribute (GET /rest/v1/targets/ID/attributes)
        #[arg(long, value_name = "ID")]
        device: Option<String>,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// List the fleet's devices as a table, once or refreshed with --watch
    ///
    /// Asks the Management API (standard Eclipse hawkBit endpoints) for every target and
    /// prints `devices: N`, then a table of ID, UPDATE (hawkBit's update status), LAST POLL
    /// (UTC) and AGO (by this machine's clock). With --details the output is that of
    /// the fleet backend's device listing instead: a summary line (`server now:` from the HTTP Date
    /// header, else `local now:`; `poll interval:` from pollStatus when a device has one;
    /// `devices: N`), then ID, CHIP, INSTALLED, REPORTED, MISMATCH, HEALTH, REASON,
    /// LAST POLL, LAST FEEDBACK and LAST ACTION; UPDATE and AGO are not shown. Each device
    /// is also asked for its attributes, installed set and newest action; a device deleted
    /// meanwhile shows `-`. HEALTH, REASON, LAST FEEDBACK and the last known version come
    /// from the optional target fields fleetHealth, fleetHealthReason, fleetLastFeedbackAt
    /// and fleetLastKnownInstalledVersion; a real hawkBit does not send them and shows `-`.
    /// Any fleetHealth value is shown, escaped; an unknown one is not an error. With --json it is:
    /// --json prints the fleet backend's own device view (`GET /rest/v1/fleet/devices`) as JSON
    /// on stdout, every field kept, terminal-unsafe characters escaped; a health value outside
    /// the backend's closed set (never_polled, stale, silent, rolled_back, failed,
    /// offered_not_retrieved, pending, ok) is an error (exit 1) that does not repeat the value.
    ///
    /// With --watch SECS (10 to 9999) the table is drawn again every SECS seconds until
    /// Ctrl-C or the first failure; there is no retry, so rejected credentials are tried
    /// once. The screen is cleared only on a terminal; piped, frames follow each other
    /// separated by a blank line. Exit codes, URL and credentials are as for
    /// `fleet next-version` (3 backend not reachable, 4 credentials rejected, 1 anything
    /// else). Only the table goes to stdout; failures go to stderr.
    ///
    /// The URL is --mgmt-url, else FLEET_MGMT_URL, else https://127.0.0.1:8081. It is
    /// https only (TLS 1.3), to the IP address the server certificate names; plain http://
    /// and https://localhost are refused. Credentials: FLEET_MGMT_USER and
    /// FLEET_MGMT_PASSWORD (both or neither; the password is at least 16 bytes), else a no-echo prompt on the terminal,
    /// asked once before the first fetch.
    ///
    /// FLEET_ROOT_CERT is required: the PEM file with the one root certificate of the fleet
    /// backend. Nothing else is trusted, no public CA.
    Devices {
        /// Refresh every SECS seconds (10 to 9999) until Ctrl-C
        #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u16).range(10..=9999))]
        watch: Option<u16>,
        /// Print the fleet backend's device listing layout: summary line and ten columns (3 requests per device)
        #[arg(long)]
        details: bool,
        /// Print the fleet backend's device view as JSON instead of a table (strict about health)
        #[arg(long, conflicts_with_all = ["watch", "details"])]
        json: bool,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// List the release bundles the fleet backend stores, as a table or JSON
    ///
    /// Asks the fleet backend's bundle listing (`GET /rest/v1/fleet/bundles`), newest first,
    /// and follows `nextAfter` page by page (1000 rows each, at most 20 pages; a longer
    /// listing is an error, not a cut-off). Prints a summary line (server time, bytes and
    /// count used against their limits, total), then ID, NAME, VERSION, CHIP, SIZE, SHA256
    /// (12 hex digits), CREATED, TARGET, STATE, REFS (assigned, installed, open actions,
    /// rollouts) and DELETABLE (`yes`, `no`, or what blocks the delete). Deleted bundles are
    /// listed only with --deleted.
    ///
    /// With --json the merged listing is printed as one JSON document (the first page's
    /// summary, every row, `nextAfter` null), every field kept, terminal-unsafe characters
    /// escaped. An answer that is not a bundle view, or that names a `blockedBy` reason
    /// outside the backend's closed set, is an error (exit 1) that does not repeat it.
    ///
    /// This lists what is already uploaded; `fleet bundle` builds a new bundle on this machine,
    /// and `fleet bundles push` uploads one it wrote.
    /// Exit codes, URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`
    /// (3 backend not reachable, 4 credentials rejected, 1 anything else). Only the listing
    /// goes to stdout; failures go to stderr.
    ///
    /// The options of the listing cannot be combined with `push` or `delete`.
    #[command(args_conflicts_with_subcommands = true)]
    Bundles {
        #[command(subcommand)]
        command: Option<BundlesCommand>,
        /// Print the merged listing as JSON instead of a table
        #[arg(long)]
        json: bool,
        /// Include bundles that were deleted
        #[arg(long)]
        deleted: bool,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// List a device's actions, or one action's status history, read-only
    ///
    /// Without --action: `GET /rest/v1/targets/<DEVICE>/actions`, a table with ID, STATUS,
    /// CODE (the closing code, as `fleet devices --details` reads it), CREATED and MODIFIED,
    /// sorted by action id, highest first (rows whose id is not a number follow, in server
    /// order). With --action ID: `GET /rest/v1/targets/<DEVICE>/actions/<ID>/status`, a table
    /// with ID, TYPE, CODE (blank when the entry has none), REPORTED and MESSAGES, the status
    /// entries in server order. The messages are shown as text, escaped, and joined by `; `.
    /// A message over 200 characters is cut to at most 200 in the table, never in --json.
    ///
    /// Both lists are read page by page (100 entries each; only offset and limit are sent).
    /// The list is refused, not cut, after 20 pages: that is an error (exit 1) with nothing on
    /// stdout. HTTP 204 is an empty list: the header row only, exit 0. An unknown device, or
    /// with --action an unknown action, is an error (exit 1) that names it; a device id or an
    /// action id that is not valid is a usage error (exit 2) before anything is asked or
    /// connected.
    ///
    /// With --json the server's document is re-serialised and printed as one JSON document: the
    /// first page's keys (sorted, as in `fleet devices --json`), the pages joined into one
    /// "content" in server order, "size" recounted, every field kept, terminal-unsafe
    /// characters escaped. Without any entry it is
    /// `{"content":[],"size":0,"total":0}`.
    ///
    /// Exit codes, URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`
    /// (3 backend not reachable, 4 credentials rejected, 1 anything else). Only the table or
    /// the document goes to stdout; failures go to stderr.
    Actions {
        /// The device (controller) id: ASCII letters, digits and . _ - : @
        #[arg(value_name = "DEVICE", value_parser = device_id_arg)]
        device: String,
        /// Show this action's status entries instead of the device's actions (digits only)
        #[arg(long, value_name = "ID", value_parser = action_id_arg)]
        action: Option<u64>,
        /// Print the server's document as JSON instead of a table
        #[arg(long)]
        json: bool,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Enrol a device on the fleet backend, or issue it a new token
    ///
    /// `create` and `rotate` show a device token, once, on stdout, and only when stdout is a
    /// terminal: a pipe or a redirect is refused before anything is asked or connected.
    /// Exit codes, URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`.
    Targets {
        #[command(subcommand)]
        command: TargetsCommand,
    },
    /// Assign a bundle to a device, after confirming the device, name and version
    ///
    /// --confirm must be exactly `<device>:<name>@<version>` (split at the first `:` and the
    /// last `@`), byte for byte. Everything is read before anything is written, and every
    /// refusal (exit 1) comes before the first write: the bundle must be live, generic or bound
    /// to this device, and have a chip; the device must exist, have no open action, and have
    /// reported that same chip. Without BUNDLE-ID the one live bundle with that name and
    /// version is used (none or several are refused: give the id).
    ///
    /// Then the distribution set of the bundle is looked up (and created when missing), the
    /// device is assigned that set, and the assignment is read back. Writes are sent once and
    /// never retried; when an answer is lost, check `fleet devices` before trying again.
    /// --json prints the server's assignment answer instead of one line.
    /// Exit codes, URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`.
    Assign {
        /// Bundle id, digits only (see `fleet bundles`)
        #[arg(value_name = "BUNDLE-ID", value_parser = bundle_id)]
        bundle_id: Option<u64>,
        /// The device to assign to; when given it must be the device of --confirm
        #[arg(long, value_name = "ID")]
        target: Option<String>,
        /// `<device>:<name>@<version>`, repeated exactly
        #[arg(long, value_name = "DEVICE:NAME@VERSION")]
        confirm: String,
        /// Print the server's assignment answer as JSON
        #[arg(long)]
        json: bool,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Staged rollouts of the fleet: read them, start, pause and resume them
    ///
    /// Standard hawkBit rollout routes only. Every write reads the rollout first, is sent once
    /// and never retried; when an answer is lost, check `fleet rollouts show <ID>`. Exit codes,
    /// URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`.
    Rollouts {
        #[command(subcommand)]
        command: RolloutsCommand,
    },
    /// Cancel one open action of a device, after confirming the device and the action
    ///
    /// --confirm must be exactly `<device>:<action>`. The action is read first: one already
    /// cancelling prints one line and exits 0, one already finished (or inactive) prints a
    /// distinct line and exits 1, neither sends anything. Otherwise it is cancelled with one
    /// DELETE (never forced, no query), sent once and never retried; the device acknowledges
    /// it at its next poll, see `fleet actions <DEVICE>`. A 405 is read again and mapped to the
    /// same two outcomes; when the action state does not say why, it is a refusal (exit 1).
    /// Exit codes, URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`.
    Cancel {
        /// The device (controller) id
        #[arg(value_name = "DEVICE", value_parser = device_id_arg)]
        device: String,
        /// The action id, digits only (see `fleet actions <DEVICE>`)
        #[arg(value_name = "ACTION", value_parser = action_id_arg)]
        action: u64,
        /// `<device>:<action>`, repeated exactly
        #[arg(long, value_name = "DEVICE:ACTION")]
        confirm: String,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
}

/// What a rollout does after a group went on (the wire values are the upper-case names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum SuccessAction {
    Nextgroup,
    Pause,
}

/// One `--group`: a name and its devices, in the order typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSpec {
    pub name: String,
    pub devices: Vec<String>,
}

#[derive(Subcommand)]
pub enum RolloutsCommand {
    /// List the rollouts, newest first
    ///
    /// Paged (100 per page); more than 20 pages is an error, never a cut list. A rollout state
    /// this tool does not know is an error (exit 1) that prints nothing. With --json the
    /// server's document is printed in server order, terminal-unsafe characters escaped.
    List {
        /// Print the server's document as JSON instead of a table
        #[arg(long)]
        json: bool,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Show one rollout and its groups
    ///
    /// A group is halted when its errors are more than its error limit (errors * 100 > limit *
    /// targets); each such group gets a `halted:` line under the table.
    Show {
        /// The rollout id, digits only
        #[arg(value_name = "ID", value_parser = rollout_id_arg)]
        id: u64,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Create a rollout of one bundle over ordered device groups; it is created, not started
    ///
    /// --bundle is `<name>@<version>` (the live bundle of that name and version). Each --group is
    /// `<group-name>:<device>,<device>,...`; the first --group is the canary, the groups run in
    /// the order given. --confirm must be exactly `<rollout-name>:<bundle-name>@<version>`.
    /// Halt rule per group, from the thresholds: it halts when MORE THAN --error-threshold
    /// percent of its devices fail, and goes on when AT LEAST --success-threshold percent finish
    /// (then --success-action: nextgroup or pause); --canary-success-action overrides it for the
    /// first group, the canary, only (pause after the canary, nextgroup after the waves). A pause
    /// on the last group is refused (exit 2): `resume` has no group to start after it. The exact
    /// device counts are printed to stderr before anything is written. Every refusal (unknown
    /// bundle, device or chip, a bundle bound to a device, a rollout name already taken) comes
    /// before the first write; the distribution set of the bundle is reused or created, then the
    /// rollout is sent once, never retried. A lost answer: check `fleet rollouts list`. Start it
    /// with `fleet rollouts start`.
    Create {
        /// The rollout's name: 1 to 64 of A-Z a-z 0-9 . _ -
        #[arg(long, value_name = "NAME")]
        name: String,
        /// The bundle, `<name>@<version>` (split at the last `@`)
        #[arg(long, value_name = "NAME@VERSION")]
        bundle: String,
        /// `<group-name>:<device>,<device>,...`; repeat for more groups, the first is the canary
        #[arg(
            long = "group",
            value_name = "NAME:DEV,DEV,...",
            required = true,
            action = clap::ArgAction::Append,
            value_parser = group_arg
        )]
        groups: Vec<GroupSpec>,
        /// A group goes on when at least this percent (0-100) of its devices finish
        #[arg(
            long,
            value_name = "PERCENT",
            value_parser = clap::value_parser!(u8).range(0..=100)
        )]
        success_threshold: u8,
        /// A group halts when more than this percent (0-100) of its devices fail
        #[arg(
            long,
            value_name = "PERCENT",
            value_parser = clap::value_parser!(u8).range(0..=100)
        )]
        error_threshold: u8,
        /// What follows each group after the canary (and the rollout-level fallback); pause is refused on the last group
        #[arg(long, value_enum, value_name = "ACTION")]
        success_action: SuccessAction,
        /// The first group's (the canary's) action; default --success-action
        #[arg(long, value_enum, value_name = "ACTION")]
        canary_success_action: Option<SuccessAction>,
        /// `<rollout-name>:<bundle-name>@<version>`, repeated exactly
        #[arg(long, value_name = "ROLLOUT-NAME:BUNDLE-NAME@VERSION")]
        confirm: String,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Start a ready rollout, after confirming its name
    ///
    /// --confirm must be the rollout's name, exactly. Only a `ready` rollout is started; any
    /// other state is refused (exit 1). Sent once, never retried.
    Start {
        /// The rollout id, digits only
        #[arg(value_name = "ID", value_parser = rollout_id_arg)]
        id: u64,
        /// The rollout's name, repeated exactly
        #[arg(long, value_name = "ROLLOUT-NAME")]
        confirm: String,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Pause a running rollout (no confirmation: pause is the brake)
    ///
    /// An already paused rollout prints one line and exits 0; any other state than `running`
    /// is refused (exit 1). Sent once, never retried.
    Pause {
        /// The rollout id, digits only
        #[arg(value_name = "ID", value_parser = rollout_id_arg)]
        id: u64,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Resume a paused rollout, after confirming the rollout and the group it releases
    ///
    /// --confirm must be exactly `<rollout-name>:<group-name>`. The server decides which group goes
    /// on, and so does this command, from the groups in id order: take the last group that is not
    /// `ready` or `scheduled`; if it is in error, or its success action is PAUSE and its success
    /// condition holds, the server starts the first `ready` or `scheduled` group and that group is
    /// the one to confirm. Otherwise no new group starts, resume only continues the running
    /// group(s), and the group to confirm is that last started one. Several running groups are
    /// normal. Refused (exit 1) when no group has started, when a group should start but none is
    /// left, or when the data for the rule is missing. Sent once, never retried.
    Resume {
        /// The rollout id, digits only
        #[arg(value_name = "ID", value_parser = rollout_id_arg)]
        id: u64,
        /// `<rollout-name>:<group-name>`, repeated exactly
        #[arg(long, value_name = "ROLLOUT-NAME:GROUP-NAME")]
        confirm: String,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum TargetsCommand {
    /// Enrol a new device; the backend issues its token, shown once
    ///
    /// The device is read first: one that already exists is refused (recover a lost token with
    /// `fleet targets rotate`, never with a second create). The create is sent once and never
    /// retried; when its answer is lost, rotate the token.
    ///
    /// Without --gopass the token is shown on the terminal and the command refuses a stdout that
    /// is not one. With --gopass PATH the token is stored only: `gopass insert -f PATH` gets it
    /// on stdin and the command prints one line, `ok <id>: token in gopass <PATH>`. PATH is
    /// segments of letters, digits, `.`, `_` and `-` joined by `/`, the last one the device id.
    /// Before any server call `gopass ls --flat` must work (15 s) and PATH must be free for a
    /// create (an existing entry, or a directory at PATH, is refused). The insert has 60 s,
    /// a pinentry prompt included; what gopass prints goes to stderr without the token.
    ///
    /// Exit codes: 0 stored; 1 failure; 2 usage or a refusal before any server call (bad PATH,
    /// no gopass, entry exists); 3 backend unreachable; 4 credentials; 5 the server issued the
    /// token but gopass did not store it (the message names the `rotate --gopass` that recovers).
    Create {
        /// Device id: 3 to 20 of a-z, 0-9, `-`; not starting with `svc-`
        #[arg(value_name = "ID")]
        id: String,
        /// Store the token in gopass at PATH (ending in the device id) instead of showing it
        #[arg(long, value_name = "PATH")]
        gopass: Option<String>,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Issue an existing device a new token, shown once
    ///
    /// --confirm must repeat the id exactly. The device is read first: one with an open action
    /// is refused, since the new token would end that action as error 2001, unless
    /// --open-action says to do it anyway. The token is made here (16 random bytes, 32 hex
    /// digits) and sent with a PUT, once, never retried; when the answer is lost, rotate again.
    ///
    /// --gopass PATH stores the token only, as for `create` (one `ok` line, PATH rules, the 15 s
    /// and 60 s limits, exit codes 0 to 5); an existing entry at PATH is overwritten (`insert
    /// -f`). When the insert fails after the server took the new token, the old entry no longer
    /// works: exit 5, and the message names the rotation to run again.
    Rotate {
        /// Device id: 3 to 20 of a-z, 0-9, `-`; not starting with `svc-`
        #[arg(value_name = "ID")]
        id: String,
        /// The device id, repeated exactly
        #[arg(long, value_name = "ID")]
        confirm: String,
        /// Rotate although the device has an open action (it will end as error 2001)
        #[arg(long)]
        open_action: bool,
        /// Store the token in gopass at PATH (ending in the device id) instead of showing it
        #[arg(long, value_name = "PATH")]
        gopass: Option<String>,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum BundlesCommand {
    /// Upload a bundle written by `fleet bundle` to the fleet backend
    ///
    /// IMAGE is the `<name>.bin` that `fleet bundle` wrote, with its sidecars `.sha256`,
    /// `.version` and `.chip` beside it (a `.sig` next to it is refused: signed bundles are
    /// not accepted here). The name is the file name without `.bin`: 1 to 64 characters of
    /// letters, digits, `.`, `_` and `-`, not starting with `.` or `-`. The image may be at
    /// most 8 MiB, each sidecar 128 bytes; every file is checked before any connection.
    ///
    /// Exactly one binding: --target ID offers the bundle to that device only (the device is
    /// read first and must be enrolled), --generic offers it to any device. Sent as one
    /// multipart POST with a 120 second timeout, never retried: when the answer is lost, list
    /// the bundles (`fleet bundles`) before trying again. A refusal prints the server's text as
    /// `HTTP <status>: <text>` (exit 1). On success one line names the new bundle on stdout.
    ///
    /// `fleet bundle` builds the bundle; `fleet bundles` lists what is already uploaded.
    /// Exit codes, URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`.
    Push {
        /// The image file, `<name>.bin`
        #[arg(value_name = "IMAGE")]
        image: PathBuf,
        /// Offer the bundle to this device only (3 to 20 of a-z, 0-9, `-`)
        #[arg(
            long,
            value_name = "ID",
            conflicts_with = "generic",
            required_unless_present = "generic"
        )]
        target: Option<String>,
        /// Offer the bundle to any device
        #[arg(long)]
        generic: bool,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
    /// Delete a bundle from the fleet backend, after confirming its name and version
    ///
    /// The bundle is read first (the listing with deleted bundles, newest 20 pages at most).
    /// --confirm must be exactly `<name>@<version>` as the server reports it, byte for byte:
    /// case and trailing spaces count. A mismatch, a bundle that is already deleted or one the
    /// listing does not show is refused (exit 1) before anything is written. A bundle that is
    /// still in use is refused by the server with its reason. The delete is sent once and never
    /// retried; when the answer is lost, list the bundles (`fleet bundles --deleted`).
    ///
    /// `fleet bundles` shows the ID and the name@version to confirm; `fleet bundle` builds new
    /// bundles. Exit codes, URL, credentials and FLEET_ROOT_CERT are as for `fleet devices`.
    Delete {
        /// Bundle id, digits only (see `fleet bundles`)
        #[arg(value_name = "ID", value_parser = bundle_id)]
        id: u64,
        /// The bundle's `<name>@<version>`, repeated exactly
        #[arg(long, value_name = "NAME@VERSION")]
        confirm: String,
        /// Management API base URL [default: $FLEET_MGMT_URL, else https://127.0.0.1:8081]
        #[arg(long, value_name = "URL")]
        mgmt_url: Option<String>,
    },
}

/// Decimal digits only: no sign, no fraction, no overflow.
fn bundle_id(s: &str) -> Result<u64, String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("the bundle id is digits only".to_string());
    }
    s.parse()
        .map_err(|_| "the bundle id is too large".to_string())
}

/// A device id as `fleet next-version` accepts it; a value parser, so a bad one is a usage
/// error (exit 2) before any prompt or connection.
fn device_id_arg(s: &str) -> Result<String, String> {
    crate::fleet::validate_device_id(s)?;
    Ok(s.to_string())
}

/// Decimal digits only, like `bundle_id`; leading zeros are accepted and normalised (`007` is 7).
fn action_id_arg(s: &str) -> Result<u64, String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("the action id is digits only".to_string());
    }
    s.parse()
        .map_err(|_| "the action id is too large".to_string())
}

/// `--group <NAME:DEV,DEV,...>`: split at the first `:`; the name is 1 to 64 of `[A-Za-z0-9._-]`
/// and every device a valid controller id. The texts name the option, never the value.
fn group_arg(s: &str) -> Result<GroupSpec, String> {
    const SHAPE: &str = "--group is <name>:<device>,<device>,...";
    let (name, devices) = s.split_once(':').ok_or(SHAPE)?;
    let plain = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !plain {
        return Err("--group needs a name of 1 to 64 of A-Z a-z 0-9 . _ -".to_string());
    }
    let devices: Vec<String> = devices.split(',').map(str::to_string).collect();
    if devices
        .iter()
        .any(|d| !crate::fleet::valid_controller_id(d))
    {
        return Err("--group needs at least one device, each a valid controller id".to_string());
    }
    Ok(GroupSpec {
        name: name.to_string(),
        devices,
    })
}

/// Decimal digits only, like `action_id_arg`.
fn rollout_id_arg(s: &str) -> Result<u64, String> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err("the rollout id is digits only".to_string());
    }
    s.parse()
        .map_err(|_| "the rollout id is too large".to_string())
}

/// The flash sizes `espflash` knows; a value parser, so a typo is a usage error before any work.
const FLASH_SIZES: [&str; 10] = [
    "256kb", "512kb", "1mb", "2mb", "4mb", "8mb", "16mb", "32mb", "64mb", "128mb",
];

fn flash_size(s: &str) -> Result<String, String> {
    let lower = s.to_ascii_lowercase();
    if FLASH_SIZES.contains(&lower.as_str()) {
        Ok(lower)
    } else {
        Err(format!("one of {}", FLASH_SIZES.join(", ")))
    }
}

#[derive(Subcommand)]
pub enum HostCommand {
    /// Print the host target triple of the active rustc
    Target,
    /// Shared build RAM disk at /Volumes/RustBuilds (macOS only)
    Ramdisk {
        #[command(subcommand)]
        command: RamdiskCommand,
    },
}

#[derive(Subcommand)]
pub enum RamdiskCommand {
    /// Create and mount the RAM disk and its targets/{hal,idf,avr} namespaces
    ///
    /// Size in GiB: RUSTBUILDS_RAMDISK_SIZE_GB, else the legacy RAMDISK_SIZE_GB, else 6.
    /// Checked only when a new disk is created; already attached is not an error.
    Attach,
    /// Unmount and free the RAM disk (its contents are lost)
    Detach,
    /// Remove target trees that hold no file newer than DAYS days
    ///
    /// Covers every targets/{hal,idf,avr}/<repo> tree. Trees whose .cargo-lock a running
    /// build holds open are skipped; a build that starts mid-prune is not fully protected.
    /// To wipe the whole disk, run `detach` then `attach`.
    Prune {
        /// Age threshold in days (at least 1)
        #[arg(value_name = "DAYS", default_value_t = 7, value_parser = clap::value_parser!(u32).range(1..))]
        days: u32,
    },
    /// Exit 0 if the RAM disk is mounted, 1 if not; prints nothing
    ///
    /// Checked with `diskutil info`, not a directory check. Always exit 1 on non-macOS.
    Mounted,
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::List => "list",
            Command::Detect(_) => "detect",
            Command::Run => "run",
            Command::Submit(_) => "submit",
            Command::Host { .. } => "host",
            Command::Board { .. } => "board",
            Command::Fleet { .. } => "fleet",
            Command::Wave { .. } => "wave",
            Command::Portal { .. } => "portal",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    /// The help quotes the gopass limits; they must follow the constants.
    #[test]
    fn the_gopass_help_quotes_the_real_limits() {
        use crate::targets::{GOPASS_INSERT_LIMIT, GOPASS_LS_LIMIT};
        let ls = format!("{} s", GOPASS_LS_LIMIT.as_secs());
        let insert = format!("{} s", GOPASS_INSERT_LIMIT.as_secs());
        for sub in ["create", "rotate"] {
            let help = Cli::command()
                .find_subcommand_mut("fleet")
                .and_then(|f| f.find_subcommand_mut("targets"))
                .and_then(|t| t.find_subcommand_mut(sub))
                .expect("subcommand")
                .render_long_help()
                .to_string();
            assert!(help.contains(&ls), "{sub}: no `{ls}` in {help}");
            assert!(help.contains(&insert), "{sub}: no `{insert}` in {help}");
        }
    }

    #[test]
    fn repo_goes_before_list_and_list_takes_nothing() {
        let parse = |args: &[&str]| {
            let mut full = vec!["rustyfarian-cli"];
            full.extend_from_slice(args);
            Cli::try_parse_from(full)
        };
        let cli = parse(&["--repo", "x", "list"]).unwrap();
        assert_eq!(cli.repo, Some(PathBuf::from("x")));
        assert!(parse(&["list"]).unwrap().repo.is_none());
        assert!(parse(&["list", "--repo", "x"]).is_err());
        assert!(parse(&["list", "extra"]).is_err());
    }

    #[test]
    fn fleet_devices_watch_is_a_required_value_from_10_to_9999() {
        let parse = |args: &[&str]| {
            let mut full = vec!["rustyfarian-cli", "fleet", "devices"];
            full.extend_from_slice(args);
            Cli::try_parse_from(full)
        };
        let watch = |args: &[&str]| match parse(args).map(|c| c.command) {
            Ok(Command::Fleet {
                command: FleetCommand::Devices { watch, .. },
            }) => Ok(watch),
            Ok(_) => unreachable!("fleet devices parses to Devices"),
            Err(e) => Err(e.kind()),
        };
        assert_eq!(watch(&[]), Ok(None));
        assert_eq!(watch(&["--watch", "10"]), Ok(Some(10)));
        assert_eq!(watch(&["--watch", "9999"]), Ok(Some(9999)));
        for bad in ["9", "10000", "abc", "-1", "0"] {
            assert!(watch(&["--watch", bad]).is_err(), "{bad}");
        }
        assert!(watch(&["--watch"]).is_err());
    }

    fn actions(args: &[&str]) -> Result<(String, Option<u64>, bool), clap::error::ErrorKind> {
        let mut full = vec!["rustyfarian-cli", "fleet", "actions"];
        full.extend_from_slice(args);
        match Cli::try_parse_from(full).map(|c| c.command) {
            Ok(Command::Fleet {
                command:
                    FleetCommand::Actions {
                        device,
                        action,
                        json,
                        ..
                    },
            }) => Ok((device, action, json)),
            Ok(_) => unreachable!("fleet actions parses to Actions"),
            Err(e) => Err(e.kind()),
        }
    }

    #[test]
    fn fleet_actions_takes_a_valid_device_and_an_optional_digits_only_action() {
        assert_eq!(actions(&["dev-a1"]), Ok(("dev-a1".into(), None, false)));
        assert_eq!(
            actions(&["urn:x@y", "--action", "5", "--json"]),
            Ok(("urn:x@y".into(), Some(5), true))
        );
        // Leading zeros are accepted and normalised.
        assert_eq!(
            actions(&["d", "--action", "007"]),
            Ok(("d".into(), Some(7), false))
        );
        for bad in ["", "-1", "+1", "1.5", "x", "1 ", "99999999999999999999999"] {
            assert!(actions(&["d", "--action", bad]).is_err(), "{bad:?}");
        }
        for bad in ["", "-x", "a/b", "a b", "a?b", "..", "a%2fb"] {
            assert!(actions(&[bad]).is_err(), "{bad:?}");
        }
        assert!(actions(&[]).is_err());
        assert!(actions(&["a", "b"]).is_err());
    }

    #[test]
    fn the_id_parsers_say_what_is_wrong() {
        assert_eq!(action_id_arg("0012"), Ok(12));
        assert!(
            action_id_arg("x")
                .expect_err("digits")
                .contains("digits only")
        );
        assert!(
            action_id_arg("99999999999999999999")
                .expect_err("large")
                .contains("too large")
        );
        assert_eq!(device_id_arg("dev-a1").as_deref(), Ok("dev-a1"));
        assert!(
            device_id_arg("a b")
                .expect_err("space")
                .contains("device id")
        );
    }

    fn ramdisk(args: &[&str]) -> Result<RamdiskCommand, clap::error::ErrorKind> {
        let mut full = vec!["rustyfarian-cli", "host", "ramdisk"];
        full.extend_from_slice(args);
        match Cli::try_parse_from(full).map(|c| c.command) {
            Ok(Command::Host {
                command: HostCommand::Ramdisk { command },
            }) => Ok(command),
            Ok(_) => unreachable!("host ramdisk parses to Ramdisk"),
            Err(e) => Err(e.kind()),
        }
    }

    #[test]
    fn ramdisk_prune_days_defaults_to_7_and_needs_a_positive_number() {
        let days = |args: &[&str]| match ramdisk(args) {
            Ok(RamdiskCommand::Prune { days }) => Ok(days),
            Ok(_) => unreachable!(),
            Err(kind) => Err(kind),
        };
        assert_eq!(days(&["prune"]), Ok(7));
        assert_eq!(days(&["prune", "1"]), Ok(1));
        for bad in ["0", "-1", "abc", "1.5", "+x"] {
            assert!(days(&["prune", bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn ramdisk_mounted_and_attach_take_no_arguments() {
        assert!(ramdisk(&["mounted"]).is_ok());
        assert!(ramdisk(&["mounted", "/Volumes/x"]).is_err());
        assert!(ramdisk(&["attach"]).is_ok());
        assert!(ramdisk(&["attach", "--size", "4"]).is_err());
    }

    #[test]
    fn group_arg_splits_at_the_first_colon_and_checks_the_name_and_every_device() {
        let g = group_arg("canary:dev-a1,dev-a2").expect("valid");
        assert_eq!(g.name, "canary");
        assert_eq!(g.devices, ["dev-a1", "dev-a2"]);
        assert_eq!(
            group_arg("a.b_c-1:dev-a1").expect("one").devices,
            ["dev-a1"]
        );
        let long = format!("{}:dev-a1", "a".repeat(65));
        let at_64 = format!("{}:dev-a1", "a".repeat(64));
        assert!(group_arg(&at_64).is_ok());
        for bad in [
            "",
            "canary",
            "canary:",
            ":dev-a1",
            "canary:dev-a1,",
            "canary:,dev-a1",
            "canary:dev-a1,,dev-a2",
            "canary:Dev-A1",
            "canary:ab",
            "canary:svc-a1",
            "can ary:dev-a1",
            "ca;ry:dev-a1",
            "canary:dev-a1;dev-a2",
            "canary:dev-a1:dev-a2",
            long.as_str(),
        ] {
            let e = group_arg(bad).expect_err(bad);
            assert!(e.starts_with("--group"), "{bad:?}: {e}");
            assert!(
                bad.is_empty() || !e.contains(bad),
                "the value is not echoed: {e}"
            );
        }
    }

    #[test]
    fn rollouts_create_needs_its_halt_rule_spelled_out() {
        let parse = |extra: &[&str]| {
            let mut full = vec![
                "rustyfarian-cli",
                "fleet",
                "rollouts",
                "create",
                "--name",
                "w",
                "--bundle",
                "b@1",
                "--group",
                "g:dev-a1",
                "--confirm",
                "w:b@1",
            ];
            full.extend_from_slice(extra);
            Cli::try_parse_from(full)
        };
        let all = [
            "--success-threshold",
            "100",
            "--error-threshold",
            "0",
            "--success-action",
            "nextgroup",
        ];
        assert!(parse(&all).is_ok());
        // Each of the three is required, with no default.
        for skip in [0, 2, 4] {
            let rest: Vec<&str> = all
                .chunks(2)
                .enumerate()
                .filter(|(i, _)| i * 2 != skip)
                .flat_map(|(_, c)| c.iter().copied())
                .collect();
            assert!(parse(&rest).is_err(), "{rest:?}");
        }
        let with = |flag: &str, value: &str| {
            let mut a = all.to_vec();
            let i = a.iter().position(|x| *x == flag).expect("flag");
            a[i + 1] = value;
            parse(&a)
        };
        assert!(with("--success-threshold", "101").is_err());
        assert!(with("--error-threshold", "-1").is_err());
        assert!(with("--error-threshold", "x").is_err());
        assert!(with("--success-action", "force").is_err());
        assert!(with("--success-action", "pause").is_ok());
        // The canary's action is optional, and takes the same two values.
        let canary = |value: &str| {
            let mut a = all.to_vec();
            a.extend(["--canary-success-action", value]);
            parse(&a)
        };
        assert!(canary("pause").is_ok());
        assert!(canary("nextgroup").is_ok());
        assert!(canary("force").is_err());
        assert!(parse(&all).is_ok(), "absent is fine");
    }

    #[test]
    fn flash_size_accepts_the_known_set_in_any_case() {
        assert_eq!(flash_size("4MB").as_deref(), Ok("4mb"));
        assert_eq!(flash_size("256KB").as_deref(), Ok("256kb"));
        for bad in ["", "4", "4mbx", "3mb", "4mb;ls", "-4mb", "4 mb"] {
            assert!(flash_size(bad).is_err(), "{bad:?}");
        }
    }
}

//! `portal open`: the access point's name and passphrase, and joining it with the OS's own tool
//! (`networksetup` on macOS, `nmcli` on Linux).
//!
//! The passphrase necessarily goes on that tool's argv, visible in `ps` while it runs: an accepted
//! exception, documented in the help. Everything the tool prints is scrubbed before it is shown.

use std::io::ErrorKind;
use std::process::{Command, Stdio};

use anyhow::{Context as _, bail};

use super::env_text;
use crate::bench_http::safe;
use crate::board::Os;

const ENV_WIFI_DEVICE: &str = "PORTAL_WIFI_DEVICE";
/// Longest piece of the OS tool's output that is shown.
const MAX_TOOL_OUTPUT: usize = 500;
/// An SSID is at most 32 bytes (802.11).
const MAX_SSID_BYTES: usize = 32;
/// The hex digits of the access point's suffix (`-XXXX`).
const SUFFIX_DIGITS: usize = 4;
/// The `-XXXX` tail with its dash.
const SUFFIX_TAIL: usize = 1 + SUFFIX_DIGITS;

// ---- names ----------------------------------------------------------------------------------

/// Exactly four hex digits, uppercased: the tail of the access point's name. Read from the
/// device's screen or boot log, never derived from a MAC (esp-hal and IDF differ by one).
pub fn parse_suffix(text: &str) -> Result<String, String> {
    if text.len() == SUFFIX_DIGITS && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(text.to_ascii_uppercase())
    } else {
        Err("must be exactly four hex digits, as the device's screen or boot log shows them".into())
    }
}

/// A whole access point name: 1 to 32 bytes, no control characters, no leading `-`, used as given.
pub fn parse_ssid(text: &str) -> Result<String, String> {
    if text.is_empty() || text.len() > MAX_SSID_BYTES {
        return Err(format!("must be 1 to {MAX_SSID_BYTES} bytes long"));
    }
    if text.chars().any(char::is_control) {
        return Err("must not contain control characters".into());
    }
    no_leading_dash(text)?;
    Ok(text.to_string())
}

/// The OS tool takes the name as a positional argument, so a leading `-` would be an option.
fn no_leading_dash(text: &str) -> Result<(), String> {
    if text.starts_with('-') {
        return Err("must not start with `-` (the Wi-Fi tool would read it as an option)".into());
    }
    Ok(())
}

/// The part before `-XXXX`: not empty, no control characters, and the whole name fits 32 bytes.
pub fn parse_prefix(text: &str) -> Result<String, String> {
    if text.is_empty() {
        return Err("must not be empty".into());
    }
    if text.chars().any(char::is_control) {
        return Err("must not contain control characters".into());
    }
    no_leading_dash(text)?;
    if text.len() + SUFFIX_TAIL > MAX_SSID_BYTES {
        return Err(format!(
            "too long: PREFIX-XXXX must fit {MAX_SSID_BYTES} bytes, so at most {} for the prefix",
            MAX_SSID_BYTES - SUFFIX_TAIL
        ));
    }
    Ok(text.to_string())
}

/// A WPA2 passphrase (8 to 63 printable ASCII characters) or a raw key (64 hex digits).
/// The error never repeats the value.
pub fn parse_psk(text: &str) -> Result<(), String> {
    let printable = text.bytes().all(|b| (0x20..=0x7e).contains(&b));
    let passphrase = (8..=63).contains(&text.len()) && printable;
    let raw_key = text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
    if passphrase || raw_key {
        Ok(())
    } else {
        Err("is not valid: use 8 to 63 printable ASCII characters or 64 hex digits".into())
    }
}

// ---- joining --------------------------------------------------------------------------------

pub fn join(os: Os, ssid: &str, psk: Option<&str>, device: Option<&str>) -> anyhow::Result<()> {
    match os {
        Os::Mac => join_macos(ssid, psk, device),
        Os::Linux => {
            if device.is_some() {
                eprintln!("note: --wifi-device is only used on macOS; nmcli picks the device");
            }
            join_linux(ssid, psk)
        }
        Os::Other => bail!(
            "joining a Wi-Fi network is not supported on this system; join \"{}\" by hand",
            safe(ssid)
        ),
    }
}

/// The OS tool's own words, with the passphrase gone and control characters shown as `?`.
fn scrub(text: &str, psk: Option<&str>) -> String {
    let text = match psk {
        Some(p) if !p.is_empty() => text.replace(p, "***"),
        _ => text.to_string(),
    };
    safe(text.trim()).chars().take(MAX_TOOL_OUTPUT).collect()
}

/// Runs a tool, returns whether it succeeded and what it printed (stdout and stderr together).
/// `missing_hint` is appended to the "not found" message (for example what to do by hand).
fn run(
    tool: &str,
    mut cmd: Command,
    missing_hint: &str,
) -> anyhow::Result<(bool, Option<i32>, String)> {
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => anyhow::anyhow!("{tool} was not found on PATH{missing_hint}"),
            _ => anyhow::anyhow!("could not run {tool}: {}", e.kind()),
        })?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), out.status.code(), text))
}

/// `networksetup` exits 0 on a failed join and says so in words: a failure is a non-zero exit
/// or any output at all. The text is scrubbed of the passphrase.
fn networksetup_failure(
    success: bool,
    code: Option<i32>,
    output: &str,
    psk: Option<&str>,
) -> Option<String> {
    let said = scrub(output, psk);
    if !success {
        let status = code.map_or("a signal".to_string(), |c| format!("status {c}"));
        return Some(match said.is_empty() {
            true => format!("networksetup exited with {status}"),
            false => said,
        });
    }
    (!said.is_empty()).then_some(said)
}

/// The `Device:` line after `Hardware Port: Wi-Fi` in `networksetup -listallhardwareports`.
fn wifi_device(listing: &str) -> Option<String> {
    let mut lines = listing.lines().map(str::trim);
    lines.find(|l| *l == "Hardware Port: Wi-Fi")?;
    lines
        .take_while(|l| !l.is_empty() && !l.starts_with("Hardware Port:"))
        .find_map(|l| l.strip_prefix("Device:"))
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
}

fn join_macos(ssid: &str, psk: Option<&str>, flag: Option<&str>) -> anyhow::Result<()> {
    let device = match flag.filter(|d| !d.is_empty()) {
        Some(d) => d.to_string(),
        None => match env_text(ENV_WIFI_DEVICE)?.filter(|d| !d.is_empty()) {
            Some(d) => d,
            None => {
                let mut cmd = crate::proc::command("networksetup");
                cmd.arg("-listallhardwareports");
                let (ok, _, listing) = run("networksetup", cmd, "")?;
                wifi_device(&listing).filter(|_| ok).with_context(|| {
                    format!("no Wi-Fi device found; pass --wifi-device or set {ENV_WIFI_DEVICE}")
                })?
            }
        },
    };
    let mut cmd = crate::proc::command("networksetup");
    cmd.args(["-setairportnetwork", &device, ssid]);
    cmd.args(psk);
    let (ok, code, output) = run("networksetup", cmd, "")?;
    match networksetup_failure(ok, code, &output, psk) {
        Some(why) => bail!("could not join \"{}\": {why}", safe(ssid)),
        None => Ok(()),
    }
}

fn join_linux(ssid: &str, psk: Option<&str>) -> anyhow::Result<()> {
    let mut cmd = crate::proc::command("nmcli");
    cmd.args(["--wait", "20", "device", "wifi", "connect", ssid]);
    if let Some(p) = psk {
        cmd.args(["password", p]);
    }
    let hand = format!("; join \"{}\" by hand", safe(ssid));
    let (ok, code, output) = run("nmcli", cmd, &hand)?;
    if ok {
        return Ok(());
    }
    let said = scrub(&output, psk);
    let why = match said.is_empty() {
        true => format!("nmcli exited with status {}", code.unwrap_or(-1)),
        false => said,
    };
    bail!("could not join \"{}\": {why}", safe(ssid))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suffix_is_four_hex_digits_uppercased() {
        assert_eq!(parse_suffix("c4f4").as_deref(), Ok("C4F4"));
        for bad in ["", "c4f", "c4f45", "c4g4", "Rustyfarian-C4F4", " c4f4"] {
            assert!(parse_suffix(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn ssid_and_prefix_limits_are_bytes() {
        assert!(parse_ssid("a").is_ok());
        assert!(parse_ssid(&"a".repeat(32)).is_ok());
        assert!(parse_ssid(&"a".repeat(33)).is_err());
        assert!(parse_ssid(&"é".repeat(17)).is_err(), "17 x 2 bytes");
        assert!(parse_ssid("").is_err());
        assert!(parse_ssid("a\tb").is_err());
        assert!(parse_prefix(&"a".repeat(27)).is_ok());
        assert!(parse_prefix(&"a".repeat(28)).is_err());
        assert!(parse_prefix("").is_err());
        assert!(parse_prefix("a\u{7f}").is_err());
    }

    #[test]
    fn a_leading_dash_is_refused_so_the_tool_cannot_read_an_option() {
        assert!(parse_ssid("-h").is_err());
        assert!(parse_prefix("-h").is_err());
        assert!(parse_ssid("a-h").is_ok());
        assert!(parse_prefix("a-h").is_ok());
    }

    #[test]
    fn a_psk_is_a_passphrase_or_a_raw_key() {
        assert!(parse_psk("12345678").is_ok());
        assert!(
            parse_psk(&"p ".repeat(31)).is_ok(),
            "62 characters with spaces"
        );
        assert!(parse_psk(&"a".repeat(63)).is_ok());
        assert!(parse_psk(&"a".repeat(64)).is_ok(), "64 hex digits");
        for bad in ["", "1234567", "caf\u{e9}caf\u{e9}", "tab\there!!"] {
            assert!(parse_psk(bad).is_err(), "{bad:?}");
        }
        assert!(parse_psk(&"g".repeat(64)).is_err(), "64 but not hex");
        assert!(parse_psk(&"a".repeat(65)).is_err());
        let err = parse_psk("short").expect_err("err");
        assert!(!err.contains("short"));
    }

    #[test]
    fn the_wifi_device_is_the_line_after_the_wifi_hardware_port() {
        let listing = "\nHardware Port: Thunderbolt Bridge\nDevice: bridge0\nEthernet Address: N/A\n\n\
                       Hardware Port: Wi-Fi\nDevice: en1\nEthernet Address: aa:bb\n\n\
                       Hardware Port: Wi-Fi 2\nDevice: en9\n";
        assert_eq!(wifi_device(listing).as_deref(), Some("en1"));
        assert_eq!(wifi_device("Hardware Port: Wi-Fi\n\nDevice: en1\n"), None);
        assert_eq!(wifi_device("Hardware Port: Ethernet\nDevice: en0\n"), None);
        assert_eq!(wifi_device(""), None);
    }

    #[test]
    fn networksetup_fails_on_a_bad_exit_or_any_output() {
        assert_eq!(networksetup_failure(true, Some(0), "", None), None);
        assert_eq!(networksetup_failure(true, Some(0), " \n", None), None);
        assert_eq!(
            networksetup_failure(true, Some(0), "Failed to join network X.\n", None).as_deref(),
            Some("Failed to join network X.")
        );
        assert_eq!(
            networksetup_failure(false, Some(2), "", None).as_deref(),
            Some("networksetup exited with status 2")
        );
        assert_eq!(
            networksetup_failure(false, None, "", None).as_deref(),
            Some("networksetup exited with a signal")
        );
    }

    #[test]
    fn the_tools_output_is_scrubbed_of_the_passphrase_and_control_characters() {
        let said = networksetup_failure(
            true,
            Some(0),
            "bad pass s3cretpass \x1b[0m\n",
            Some("s3cretpass"),
        )
        .expect("failure");
        assert_eq!(said, "bad pass *** ?[0m");
        assert_eq!(scrub(&"x".repeat(900), None).len(), MAX_TOOL_OUTPUT);
    }
}

//! The `espflash` calls of `portal psk`, each on the one port the run chose. `espflash` stays a
//! subprocess; its output is captured and shown only with every known password replaced by `***`.

use std::ffi::OsString;
use std::path::Path;

use anyhow::{anyhow, bail};

use super::{Redactor, run_tool, tool_said};
use crate::board;
use crate::flash::Chip;

pub(super) fn board_info_args(port: &Path) -> Vec<OsString> {
    vec![
        "board-info".into(),
        "--port".into(),
        port.as_os_str().to_owned(),
    ]
}

pub(super) fn read_flash_args(
    chip: Chip,
    port: &Path,
    addr: u64,
    len: u64,
    file: &Path,
) -> Vec<OsString> {
    vec![
        "read-flash".into(),
        "--chip".into(),
        chip.mcu().into(),
        "--port".into(),
        port.as_os_str().to_owned(),
        format!("{addr:#x}").into(),
        format!("{len:#x}").into(),
        file.as_os_str().to_owned(),
    ]
}

pub(super) fn write_bin_args(chip: Chip, port: &Path, addr: u64, file: &Path) -> Vec<OsString> {
    vec![
        "write-bin".into(),
        "--chip".into(),
        chip.mcu().into(),
        "--port".into(),
        port.as_os_str().to_owned(),
        format!("{addr:#x}").into(),
        file.as_os_str().to_owned(),
    ]
}

pub(super) fn to_csv_args(table: &Path, csv: &Path) -> Vec<OsString> {
    vec![
        "partition-table".into(),
        "--to-csv".into(),
        "-o".into(),
        csv.as_os_str().to_owned(),
        table.as_os_str().to_owned(),
    ]
}

/// One board on one port. Every call names the port and the chip, so a different attached board
/// fails in espflash instead of being written.
pub(super) struct Espflash<'a> {
    pub(super) port: &'a Path,
    pub(super) chip: Chip,
    pub(super) redact: &'a Redactor,
}

impl Espflash<'_> {
    fn run(&self, what: &str, args: Vec<OsString>) -> anyhow::Result<Vec<u8>> {
        let mut cmd = crate::proc::command("espflash");
        // espflash accepts only the literal "true"/"false" here.
        cmd.args(&args).env("ESPFLASH_SKIP_UPDATE_CHECK", "true");
        let out = run_tool(cmd, None).map_err(board::spawn_error)?;
        if out.success {
            return Ok(out.stdout);
        }
        let mut said = tool_said(&out.stderr, self.redact);
        let from_stdout = tool_said(&out.stdout, self.redact);
        if !said.is_empty() && !from_stdout.is_empty() {
            said.push(' ');
        }
        said.push_str(&from_stdout);
        if said.is_empty() {
            bail!("espflash {what} failed");
        }
        bail!("espflash {what} failed: {said}")
    }

    /// The board's MAC, lowercased: the key of its store entry.
    pub(super) fn mac(&self) -> anyhow::Result<String> {
        let out = self.run("board-info", board_info_args(self.port))?;
        let text = String::from_utf8_lossy(&out);
        let found = board::mac_from_board_info(&text)
            .ok_or_else(|| anyhow!("no MAC address in the espflash board-info output"))?;
        board::normalise_mac(found)
    }

    pub(super) fn read(&self, addr: u64, len: u64, file: &Path) -> anyhow::Result<()> {
        self.run(
            "read-flash",
            read_flash_args(self.chip, self.port, addr, len, file),
        )
        .map(drop)
    }

    pub(super) fn write(&self, addr: u64, file: &Path) -> anyhow::Result<()> {
        self.run(
            "write-bin",
            write_bin_args(self.chip, self.port, addr, file),
        )
        .map(drop)
    }

    /// The board's binary partition table as CSV; needs no board.
    pub(super) fn table_to_csv(&self, table: &Path, csv: &Path) -> anyhow::Result<()> {
        self.run("partition-table", to_csv_args(table, csv))
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_argument_shapes_of_espflash_4_6() {
        let port = Path::new("/dev/p");
        assert_eq!(
            shown(&board_info_args(port)),
            ["board-info", "--port", "/dev/p"]
        );
        assert_eq!(
            shown(&read_flash_args(
                Chip::C3,
                port,
                0x3a0000,
                0x1000,
                Path::new("f")
            )),
            [
                "read-flash",
                "--chip",
                "esp32c3",
                "--port",
                "/dev/p",
                "0x3a0000",
                "0x1000",
                "f"
            ]
        );
        assert_eq!(
            shown(&write_bin_args(Chip::S3, port, 0x3a0000, Path::new("f"))),
            [
                "write-bin",
                "--chip",
                "esp32s3",
                "--port",
                "/dev/p",
                "0x3a0000",
                "f"
            ]
        );
        assert_eq!(
            shown(&to_csv_args(Path::new("in"), Path::new("out"))),
            ["partition-table", "--to-csv", "-o", "out", "in"]
        );
    }
}

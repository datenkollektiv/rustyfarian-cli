//! Wave files: `<dir>/<name>.toml`, one immutable set of versions (`wave.md`, "What a Wave Is").

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use super::req::{Req, parse_req};

/// A wave file that is missing or unusable; the text names the file and the value.
/// The caller turns it into exit 2, as `list` does for a bad bench definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveError(String);

impl fmt::Display for WaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WaveError {}

/// One wave file, reduced to what the checks read.
#[derive(Debug, Clone, Default)]
pub struct Wave {
    pub status: Option<String>,
    /// `[stack]` and `[family]` requirements; a crate in both takes the `[family]` one.
    pub reqs: BTreeMap<String, Req>,
    /// The `[family]` crates: they use check W03 and must resolve once.
    pub family: BTreeSet<String>,
    /// `[resolve] one-copy` plus every family crate.
    pub one_copy: BTreeSet<String>,
    pub esp_idf: Option<String>,
    pub esp: Option<String>,
    pub tool_ci: Option<String>,
    pub tool_bench: Option<String>,
    pub tool_cli: Option<String>,
    /// The first unsupported `[stack]` / `[family]` requirement, with the file named.
    pub(super) bad_req: Option<String>,
}

impl Wave {
    /// Fails when the wave holds a requirement that is not a caret or exact one. Only the wave in
    /// use is validated, so a draft sibling does not break a check against another wave.
    pub fn validate(&self) -> Result<(), WaveError> {
        self.bad_req.clone().map_or(Ok(()), |m| Err(WaveError(m)))
    }

    pub fn is_draft(&self) -> bool {
        self.status.as_deref() == Some("draft")
    }
}

/// Every wave of a directory, by name.
#[derive(Debug, Default)]
pub struct Waves {
    by_name: BTreeMap<String, Wave>,
}

impl Waves {
    pub fn get(&self, name: &str) -> Option<&Wave> {
        self.by_name.get(name)
    }

    /// Names sort by date; the newest wave that is not a draft is current. When every wave is a
    /// draft, the newest of them is.
    pub fn current(&self) -> Option<&str> {
        let newest = |released_only: bool| {
            self.by_name
                .iter()
                .rev()
                .find(|(_, w)| !released_only || !w.is_draft())
                .map(|(n, _)| n.as_str())
        };
        newest(true).or_else(|| newest(false))
    }
}

/// Load every `*.toml` of `dir`. The `[wave] name` must equal the file stem, and every
/// `[stack]` / `[family]` value must be a caret or exact requirement.
pub fn load_waves(dir: &Path) -> Result<Waves, WaveError> {
    let no_files = || {
        WaveError(format!(
            "no wave files in {}; set RUSTYFARIAN_CI or pass --waves",
            dir.display()
        ))
    };
    let entries = std::fs::read_dir(dir).map_err(|_| no_files())?;
    let mut paths: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml") && p.is_file())
        .collect();
    paths.sort();
    let mut waves = Waves::default();
    for path in &paths {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = std::fs::read_to_string(path)
            .map_err(|e| WaveError(format!("{}: cannot read: {e}", path.display())))?;
        let mut wave = parse_wave(&stem, &text)
            .map_err(|msg| WaveError(format!("{}: {msg}", path.display())))?;
        wave.bad_req = wave.bad_req.map(|msg| format!("{}: {msg}", path.display()));
        waves.by_name.insert(stem, wave);
    }
    if waves.by_name.is_empty() {
        return Err(no_files());
    }
    Ok(waves)
}

/// Fill `reqs` and `family` from `[stack]` and `[family]`; the first bad value is the error.
fn read_reqs(doc: &toml::Table, wave: &mut Wave) -> Result<(), String> {
    for table in ["stack", "family"] {
        let Some(entries) = doc.get(table).and_then(toml::Value::as_table) else {
            continue;
        };
        for (krate, value) in entries {
            let text = value.as_str().ok_or_else(|| {
                format!(
                    "unsupported requirement {krate}: a {}, not a string",
                    value.type_str()
                )
            })?;
            let req = parse_req(text)
                .ok_or_else(|| format!("unsupported requirement {krate} = \"{text}\""))?;
            wave.reqs.insert(krate.clone(), req);
            if table == "family" {
                wave.family.insert(krate.clone());
            }
        }
    }
    Ok(())
}

fn parse_wave(stem: &str, text: &str) -> Result<Wave, String> {
    let doc: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let str_at = |table: &str, key: &str| {
        doc.get(table)
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get(key))
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    };
    if str_at("wave", "name").as_deref() != Some(stem) {
        return Err(format!("[wave] name must be '{stem}'"));
    }
    let mut wave = Wave {
        status: str_at("wave", "status"),
        esp_idf: str_at("toolchain", "esp-idf"),
        esp: str_at("toolchain", "esp"),
        tool_ci: str_at("tools", "ci"),
        tool_bench: str_at("tools", "bench"),
        tool_cli: str_at("tools", "cli"),
        ..Wave::default()
    };
    wave.bad_req = read_reqs(&doc, &mut wave).err();
    wave.one_copy = wave.family.clone();
    if let Some(list) = doc
        .get("resolve")
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get("one-copy"))
        .and_then(toml::Value::as_array)
    {
        wave.one_copy.extend(
            list.iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_string),
        );
    }
    Ok(wave)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, text) in files {
            std::fs::write(dir.path().join(name), text).expect("write");
        }
        dir
    }

    const OPEN: &str = "[wave]\nname = \"2026-11\"\nstatus = \"open\"\n[stack]\nrgb = \"0.8\"\n";
    const DRAFT: &str = "[wave]\nname = \"2026-12\"\nstatus = \"draft\"\n\
        [toolchain]\nesp-idf = \"v6.1\"\nesp = \"1.97.0.0\"\n\
        [stack]\nesp-hal = \"=1.2.2\"\nrgb = \"0.8\"\n\
        [family]\npennant = \"0.9\"\nrgb = \"0.9\"\n\
        [resolve]\none-copy = [\"esp-hal\"]\n\
        [tools]\nci = \"v1\"\nbench = \"v0.6.0\"\ncli = \"v0.1.0\"\n";

    #[test]
    fn current_is_the_newest_non_draft_else_the_newest() {
        let dir = dir_with(&[("2026-11.toml", OPEN), ("2026-12.toml", DRAFT)]);
        let waves = load_waves(dir.path()).expect("loads");
        assert_eq!(waves.current(), Some("2026-11"));
        let dir = dir_with(&[("2026-12.toml", DRAFT)]);
        assert_eq!(
            load_waves(dir.path()).expect("loads").current(),
            Some("2026-12")
        );
    }

    #[test]
    fn family_overrides_stack_and_one_copy_adds_the_family() {
        let dir = dir_with(&[("2026-12.toml", DRAFT)]);
        let waves = load_waves(dir.path()).expect("loads");
        let wave = waves.get("2026-12").expect("wave");
        assert_eq!(wave.reqs["rgb"].show(), "0.9");
        assert_eq!(wave.reqs["esp-hal"].show(), "=1.2.2");
        let one: Vec<_> = wave.one_copy.iter().map(String::as_str).collect();
        assert_eq!(one, ["esp-hal", "pennant", "rgb"]);
        assert_eq!(wave.esp_idf.as_deref(), Some("v6.1"));
        assert_eq!(wave.tool_cli.as_deref(), Some("v0.1.0"));
    }

    #[test]
    fn unusable_wave_files_name_the_file_and_the_value() {
        let cases = [
            (
                "2026-12.toml",
                "[wave]\nname = \"other\"\n",
                "[wave] name must be '2026-12'",
            ),
            ("2026-12.toml", "[wave\n", "2026-12.toml: "),
        ];
        for (file, text, want) in cases {
            let dir = dir_with(&[(file, text)]);
            let err = load_waves(dir.path()).expect_err("must fail");
            assert!(err.to_string().contains(want), "{err}");
            assert!(err.to_string().contains(file), "{err}");
        }
    }

    #[test]
    fn only_the_wave_in_use_is_validated() {
        let bad = "[wave]\nname = \"2026-12\"\nstatus = \"draft\"\n[stack]\nx = \"~1\"\n";
        let dir = dir_with(&[("2026-11.toml", OPEN), ("2026-12.toml", bad)]);
        let waves = load_waves(dir.path()).expect("loads: only the name and syntax are eager");
        assert!(waves.get("2026-11").expect("wave").validate().is_ok());
        let err = waves
            .get("2026-12")
            .expect("wave")
            .validate()
            .expect_err("bad");
        assert!(err.to_string().contains("2026-12.toml"), "{err}");
        assert!(
            err.to_string()
                .contains("unsupported requirement x = \"~1\""),
            "{err}"
        );
    }

    #[test]
    fn no_wave_files_names_both_ways_to_set_the_directory() {
        let dir = dir_with(&[("notes.txt", "")]);
        let err = load_waves(dir.path()).expect_err("must fail");
        assert!(err.to_string().contains("RUSTYFARIAN_CI"));
        assert!(err.to_string().contains("--waves"));
        assert!(load_waves(&dir.path().join("missing")).is_err());
    }
}

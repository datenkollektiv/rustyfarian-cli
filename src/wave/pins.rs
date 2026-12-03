//! Pins outside `Cargo.toml`: W06 (ESP-IDF), W07 (`esp` toolchain), W08 (tool tags).
//!
//! The patterns are the prototype's, false positives included (`wave-check-v1.md`, Constraints).

use std::path::{Component, Path};
use std::sync::OnceLock;

use fancy_regex::Regex;

use super::file::Wave;
use super::report::Finding;

/// Which scans a file takes part in, from its path alone.
#[derive(Debug, PartialEq, Eq)]
struct Kind {
    cargo_config: bool,
    workflow: bool,
    justfile: bool,
}

fn kind(rel: &Path) -> Kind {
    let parts: Vec<&std::ffi::OsStr> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n),
            _ => None,
        })
        .collect();
    let n = parts.len();
    Kind {
        cargo_config: n >= 2 && parts[n - 2] == ".cargo" && parts[n - 1] == "config.toml",
        workflow: n >= 2 && parts[0] == ".github" && parts[1] == "workflows",
        justfile: n >= 1 && parts[n - 1] == "justfile",
    }
}

/// True when `rel` is a file `check_pins` reads, so the caller reads only those.
pub fn is_pin_file(rel: &Path) -> bool {
    let k = kind(rel);
    k.cargo_config || k.workflow || k.justfile
}

fn regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("constant pattern compiles"))
}

const IDF: &str = r#"\b(?:ESP_)?IDF_VERSION:\s*"?([^"\s#]+)"#;
const XTENSA: &str = r#"\bXTENSA_VERSION:\s*"?([^"\s#]+)"#;
const CI: &str = r#"rustyfarian-ci[^\s"'@]*@(v[0-9][0-9.]*)"#;
const BENCH: &str = r#"rustyfarian-bench(?:\.git)?@(v[0-9][0-9.]*)"#;
const CLI_CALL: &str = r#"rustyfarian-cli\s+"?(v[0-9][0-9.]*)"#;
const CLI_VAR: &str = r#"^cli_version\s*:=\s*"(v[0-9][0-9.]*)""#;

/// Findings for one file at `rel` (a path from the repo root, shown with `/`).
pub fn check_pins(rel: &Path, text: &str, wave: &Wave) -> Vec<Finding> {
    let shown: Vec<_> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect();
    let shown = shown.join("/");
    let k = kind(rel);
    let mut found = Vec::new();

    if k.cargo_config {
        found.extend(cargo_config(&shown, text, wave));
    }
    let mut scan = |cell: &'static OnceLock<Regex>,
                    pattern: &str,
                    want: &Option<String>,
                    check: &'static str,
                    what: &str| {
        if let Some(want) = want {
            scan_lines(
                &shown,
                text,
                regex(cell, pattern),
                want,
                check,
                what,
                &mut found,
            );
        }
    };
    static R_IDF: OnceLock<Regex> = OnceLock::new();
    static R_XTENSA: OnceLock<Regex> = OnceLock::new();
    static R_CI: OnceLock<Regex> = OnceLock::new();
    static R_BENCH: OnceLock<Regex> = OnceLock::new();
    static R_CLI_CALL: OnceLock<Regex> = OnceLock::new();
    static R_CLI_VAR: OnceLock<Regex> = OnceLock::new();
    if k.workflow {
        scan(&R_IDF, IDF, &wave.esp_idf, "W06", "the ESP-IDF version");
        scan(&R_XTENSA, XTENSA, &wave.esp, "W07", "the esp toolchain");
    }
    if k.workflow || k.justfile {
        scan(&R_CI, CI, &wave.tool_ci, "W08", "the rustyfarian-ci pin");
    }
    if k.justfile {
        scan(
            &R_BENCH,
            BENCH,
            &wave.tool_bench,
            "W08",
            "the rustyfarian-bench pin",
        );
        scan(
            &R_CLI_CALL,
            CLI_CALL,
            &wave.tool_cli,
            "W08",
            "the rustyfarian-cli pin",
        );
        scan(
            &R_CLI_VAR,
            CLI_VAR,
            &wave.tool_cli,
            "W08",
            "the rustyfarian-cli pin",
        );
    }
    found
}

fn scan_lines(
    rel: &str,
    text: &str,
    re: &Regex,
    want: &str,
    check: &'static str,
    what: &str,
    found: &mut Vec<Finding>,
) {
    for (i, line) in text.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        for caps in re.captures_iter(line).filter_map(Result::ok) {
            let got = caps.get(1).map_or("", |m| m.as_str());
            if got != want {
                found.push(Finding::fail(
                    check,
                    format!("{rel}:{}", i + 1),
                    format!("{what} is {got}, wave has {want}"),
                ));
            }
        }
    }
}

/// `[env] ESP_IDF_VERSION` (a string or `{ value = … }`); a config that does not parse is skipped.
fn cargo_config(rel: &str, text: &str, wave: &Wave) -> Option<Finding> {
    let want = wave.esp_idf.as_deref().filter(|w| !w.is_empty())?;
    let doc: toml::Table = text.parse().ok()?;
    let value = doc.get("env")?.as_table()?.get("ESP_IDF_VERSION")?;
    let value = match value {
        toml::Value::Table(t) => t.get("value")?,
        other => other,
    };
    let value = value.as_str()?;
    (value != want).then(|| {
        Finding::fail(
            "W06",
            rel,
            format!("ESP_IDF_VERSION is {value}, wave has {want}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave() -> Wave {
        Wave {
            esp_idf: Some("v6.1".into()),
            esp: Some("1.97.0.0".into()),
            tool_ci: Some("v1".into()),
            tool_bench: Some("v0.6.0".into()),
            tool_cli: Some("v0.1.0".into()),
            ..Wave::default()
        }
    }

    fn run(rel: &str, text: &str, wave: &Wave) -> Vec<String> {
        check_pins(Path::new(rel), text, wave)
            .iter()
            .map(|f| format!("{} {}: {}", f.check, f.location, f.text))
            .collect()
    }

    #[test]
    fn workflows_are_scanned_for_idf_xtensa_and_the_ci_pin() {
        let text = "env:\n  IDF_VERSION: \"v5.2\"\n  ESP_IDF_VERSION: v6.1\n  XTENSA_VERSION: 1.90.0.0 # old\n  # IDF_VERSION: v1\nuses: x/rustyfarian-ci/.github/workflows/a.yml@v2\nuses: rustyfarian-ci/b@v1\n";
        assert_eq!(
            run(".github/workflows/rust.yml", text, &wave()),
            [
                "W06 .github/workflows/rust.yml:2: the ESP-IDF version is v5.2, wave has v6.1",
                "W07 .github/workflows/rust.yml:4: the esp toolchain is 1.90.0.0, wave has 1.97.0.0",
                "W08 .github/workflows/rust.yml:6: the rustyfarian-ci pin is v2, wave has v1",
            ]
        );
        assert!(run("crates/a/.github/workflows/x.yml", text, &wave()).is_empty());
    }

    #[test]
    fn the_justfile_takes_the_ci_bench_and_cli_pins_and_every_match_counts() {
        let text = "cli_version := \"v0.0.9\"\nx:\n    cargo install --git https://h/rustyfarian-bench.git@v0.5.0 a rustyfarian-ci@v0.9 b rustyfarian-ci@v1.1\n    rustyfarian-cli v0.2.0 list\n# rustyfarian-cli v9\n";
        assert_eq!(
            run("justfile", text, &wave()),
            [
                "W08 justfile:3: the rustyfarian-ci pin is v0.9, wave has v1",
                "W08 justfile:3: the rustyfarian-ci pin is v1.1, wave has v1",
                "W08 justfile:3: the rustyfarian-bench pin is v0.5.0, wave has v0.6.0",
                "W08 justfile:4: the rustyfarian-cli pin is v0.2.0, wave has v0.1.0",
                "W08 justfile:1: the rustyfarian-cli pin is v0.0.9, wave has v0.1.0",
            ]
        );
        assert!(run("sub/Justfile", text, &wave()).is_empty());
    }

    #[test]
    fn cargo_config_env_is_a_string_or_a_table_and_unparsable_is_skipped() {
        let w = wave();
        assert_eq!(
            run(
                ".cargo/config.toml",
                "[env]\nESP_IDF_VERSION = \"v5.2\"\n",
                &w
            ),
            ["W06 .cargo/config.toml: ESP_IDF_VERSION is v5.2, wave has v6.1"]
        );
        assert_eq!(
            run(
                "a/.cargo/config.toml",
                "[env]\nESP_IDF_VERSION = { value = \"v5\", force = true }\n",
                &w
            ),
            ["W06 a/.cargo/config.toml: ESP_IDF_VERSION is v5, wave has v6.1"]
        );
        assert!(
            run(
                ".cargo/config.toml",
                "[env]\nESP_IDF_VERSION = \"v6.1\"\n",
                &w
            )
            .is_empty()
        );
        assert!(run(".cargo/config.toml", "[env\n", &w).is_empty());
        assert!(run(".cargo/config.toml", "[build]\n", &w).is_empty());
    }

    #[test]
    fn a_scan_is_skipped_when_the_wave_has_no_such_key() {
        let none = Wave::default();
        let text = "IDF_VERSION: v1\nXTENSA_VERSION: 1\nrustyfarian-ci@v9\n";
        assert!(run(".github/workflows/a.yml", text, &none).is_empty());
        assert!(run("justfile", text, &none).is_empty());
        assert!(
            run(
                ".cargo/config.toml",
                "[env]\nESP_IDF_VERSION = \"x\"\n",
                &none
            )
            .is_empty()
        );
    }

    #[test]
    fn only_these_paths_are_read() {
        for yes in [
            ".cargo/config.toml",
            "x/.cargo/config.toml",
            "justfile",
            "a/justfile",
            ".github/workflows/x",
        ] {
            assert!(is_pin_file(Path::new(yes)), "{yes}");
        }
        for no in [
            "config.toml",
            "Justfile",
            "a/.github/workflows/x",
            ".github/x",
            "Cargo.toml",
        ] {
            assert!(!is_pin_file(Path::new(no)), "{no}");
        }
    }
}

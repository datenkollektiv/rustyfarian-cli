//! `wave canary` (W13), pure half: the scratch manifest, the features to turn on, and the verdict
//! on the resolved lockfile. `wave_cmd.rs` runs cargo; nothing here starts a process.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use semver::Version;

use super::file::Wave;
use super::report::Finding;
use super::req::{Req, compare};

/// The scratch crate's name; it also marks a directory as an earlier scratch crate.
pub const SCRATCH_NAME: &str = "wave-canary";

/// True when `manifest` is the `Cargo.toml` of a scratch crate: `[package] name` is [`SCRATCH_NAME`].
pub fn is_scratch_manifest(manifest: &str) -> bool {
    manifest
        .parse::<toml::Table>()
        .ok()
        .and_then(|doc| {
            doc.get("package")?
                .as_table()?
                .get("name")?
                .as_str()
                .map(|n| n == SCRATCH_NAME)
        })
        .unwrap_or(false)
}

/// A TOML basic string, escaped, so a path with `"` or `\` cannot break the manifest.
fn toml_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The scratch crate: `"*"` of every family crate (the latest published, as a new consumer gets
/// it) with the given features on, and `[patch.crates-io]` entries for crates taken from a checkout.
pub fn scratch_manifest(
    family: &BTreeSet<String>,
    features: &BTreeMap<String, Vec<String>>,
    patches: &BTreeMap<String, PathBuf>,
) -> String {
    let mut lines = vec![
        "[package]".to_string(),
        format!("name = \"{SCRATCH_NAME}\""),
        "version = \"0.0.0\"".to_string(),
        "edition = \"2021\"".to_string(),
        "publish = false".to_string(),
        String::new(),
        "[dependencies]".to_string(),
    ];
    for krate in family {
        let wanted: Vec<String> = features
            .get(krate)
            .into_iter()
            .flatten()
            .map(|f| toml_string(f))
            .collect();
        lines.push(format!(
            "{krate} = {{ version = \"*\", features = [{}] }}",
            wanted.join(", ")
        ));
    }
    if !patches.is_empty() {
        lines.push(String::new());
        lines.push("[patch.crates-io]".to_string());
        for (krate, path) in patches {
            lines.push(format!(
                "{krate} = {{ path = {} }}",
                toml_string(&path.to_string_lossy())
            ));
        }
    }
    lines.join("\n") + "\n"
}

/// The first three runs of digits of a version, as numbers (the prototype's `re.findall(r"\d+")`).
fn numbers(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|run| !run.is_empty())
        .take(3)
        .map(|run| run.parse().unwrap_or(u64::MAX))
        .collect()
}

/// Per family crate, the feature names (sorted) of its newest package in `cargo metadata` JSON:
/// a path package beats a registry one, then the greater version; on a tie the first seen wins.
pub fn family_features(
    metadata_json: &str,
    family: &BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    let doc: serde_json::Value = serde_json::from_str(metadata_json)
        .map_err(|e| format!("cannot parse `cargo metadata` output: {e}"))?;
    let packages = doc
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .ok_or("`cargo metadata` output has no packages list")?;
    let mut newest: BTreeMap<&str, (bool, Vec<u64>)> = BTreeMap::new();
    let mut features = BTreeMap::new();
    for pkg in packages {
        let Some(name) = pkg.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if !family.contains(name) {
            continue;
        }
        let version = pkg
            .get("version")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let local = pkg.get("source").is_none_or(serde_json::Value::is_null);
        let rank = (local, numbers(version));
        if rank > newest.get(name).cloned().unwrap_or((false, Vec::new())) {
            newest.insert(name, rank);
            let mut names: Vec<String> = pkg
                .get("features")
                .and_then(serde_json::Value::as_object)
                .map(|f| f.keys().cloned().collect())
                .unwrap_or_default();
            names.sort();
            features.insert(name.to_string(), names);
        }
    }
    Ok(features)
}

/// Whether a locked `version` falls outside the wave's `want`: the wave's exactness decides how
/// it is compared, and a version that does not parse is off.
fn off_wave(want: &Req, version: &str) -> bool {
    match Version::parse(version) {
        Ok(v) => compare(want, &Req::from_version(&v, want.exact)).is_some(),
        Err(_) => true,
    }
}

struct Locked<'a> {
    name: &'a str,
    version: &'a str,
    dependencies: Vec<&'a str>,
}

/// ` (required by a 1.0.0, b 2.0.0)`: lock packages that name `<crate> <version>` as a dependency
/// (a lockfile spells it that way only for a duplicated crate); empty when there are none.
fn users(packages: &[Locked<'_>], krate: &str, version: &str) -> String {
    let needle = format!("{krate} {version}");
    let mut names: Vec<String> = packages
        .iter()
        .filter(|p| p.name != SCRATCH_NAME && p.dependencies.contains(&needle.as_str()))
        .map(|p| format!("{} {}", p.name, p.version))
        .collect();
    names.sort();
    if names.is_empty() {
        String::new()
    } else {
        format!(" (required by {})", names.join(", "))
    }
}

/// W13 findings for the resolved lockfile `lock_text`; `Err` when it does not parse.
pub fn judge_lock(lock_text: &str, wave: &Wave) -> Result<Vec<Finding>, String> {
    let doc: toml::Table = lock_text
        .parse()
        .map_err(|e: toml::de::Error| e.to_string())?;
    let packages: Vec<Locked<'_>> = doc
        .get("package")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            Some(Locked {
                name: p.get("name")?.as_str()?,
                version: p.get("version")?.as_str()?,
                dependencies: p
                    .get("dependencies")
                    .and_then(toml::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(toml::Value::as_str)
                    .collect(),
            })
        })
        .collect();
    let mut locked: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for p in &packages {
        if wave.one_copy.contains(p.name) {
            locked.entry(p.name).or_default().insert(p.version);
        }
    }

    let mut found = Vec::new();
    for (krate, versions) in &locked {
        let want = wave.reqs.get(*krate);
        let off: Vec<String> = versions
            .iter()
            .filter(|v| want.is_some_and(|w| off_wave(w, v)))
            .map(|v| format!("{v}{}", users(&packages, krate, v)))
            .collect();
        if versions.len() > 1 {
            let all: Vec<&str> = versions.iter().copied().collect();
            let off_text = if off.is_empty() {
                "none".to_string()
            } else {
                off.join("; ")
            };
            found.push(Finding::fail(
                "W13",
                *krate,
                format!(
                    "{} copies: {}; off the wave: {off_text}",
                    all.len(),
                    all.join(", ")
                ),
            ));
        } else if let (Some(first), Some(want)) = (off.first(), want) {
            found.push(Finding::fail(
                "W13",
                *krate,
                format!("resolved {first}, wave has \"{}\"", want.show()),
            ));
        }
    }
    for krate in wave
        .family
        .iter()
        .filter(|k| !locked.contains_key(k.as_str()))
    {
        found.push(Finding::fail(
            "W13",
            krate.as_str(),
            "not in the resolved graph",
        ));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wave::file::load_waves;

    fn wave() -> Wave {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("2026-12.toml"),
            "[wave]\nname = \"2026-12\"\n[stack]\nesp-hal = \"=1.2.2\"\nrgb = \"0.8\"\nsyn = \"2\"\n\
             [resolve]\none-copy = [\"esp-hal\", \"rgb\"]\n[family]\npennant = \"0.9\"\nstoker = \"0.4\"\n",
        )
        .expect("write");
        load_waves(dir.path())
            .expect("loads")
            .get("2026-12")
            .expect("wave")
            .clone()
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_manifest_lists_sorted_family_crates_with_features_and_patches() {
        let features =
            BTreeMap::from([("stoker".to_string(), vec!["a".to_string(), "b".to_string()])]);
        let patches = BTreeMap::from([
            ("stoker".to_string(), PathBuf::from("/w/stoker")),
            ("pennant".to_string(), PathBuf::from("/w/pen\"nant\\x")),
        ]);
        assert_eq!(
            scratch_manifest(&set(&["stoker", "pennant"]), &features, &patches),
            "[package]\nname = \"wave-canary\"\nversion = \"0.0.0\"\nedition = \"2021\"\npublish = false\n\n\
             [dependencies]\npennant = { version = \"*\", features = [] }\n\
             stoker = { version = \"*\", features = [\"a\", \"b\"] }\n\n\
             [patch.crates-io]\npennant = { path = \"/w/pen\\\"nant\\\\x\" }\nstoker = { path = \"/w/stoker\" }\n"
        );
        let plain = scratch_manifest(&set(&["pennant"]), &BTreeMap::new(), &BTreeMap::new());
        assert!(!plain.contains("patch"), "{plain}");
        // The escaped path must read back as the same path.
        let doc: toml::Table = scratch_manifest(&set(&[]), &BTreeMap::new(), &patches)
            .parse()
            .expect("valid TOML");
        let back = doc["patch"]["crates-io"]["pennant"]["path"]
            .as_str()
            .expect("path");
        assert_eq!(back, "/w/pen\"nant\\x");
    }

    #[test]
    fn only_a_scratch_manifest_is_recognised() {
        let own = scratch_manifest(&set(&["a"]), &BTreeMap::new(), &BTreeMap::new());
        assert!(is_scratch_manifest(&own));
        assert!(!is_scratch_manifest(
            "[package]\nname = \"rustyfarian-cli\"\n"
        ));
        assert!(!is_scratch_manifest("[workspace]\n"));
        assert!(!is_scratch_manifest("[package"));
    }

    #[test]
    fn features_come_from_the_newest_family_package() {
        let json = r#"{"packages": [
            {"name": "pennant", "version": "0.8.1", "source": "registry+x", "features": {"old": []}},
            {"name": "pennant", "version": "0.9.3", "source": "registry+x", "features": {"std": [], "alloc": [], "default": []}},
            {"name": "pennant", "version": "0.9.3", "source": "registry+x", "features": {"second": []}},
            {"name": "stoker", "version": "0.4.1", "source": "registry+x", "features": {"serde": []}},
            {"name": "stoker", "version": "0.1.0", "source": null, "features": {"local": []}},
            {"name": "serde", "version": "1.0.0", "source": "registry+x", "features": {"std": []}}
        ]}"#;
        let got = family_features(json, &set(&["pennant", "stoker", "tamer"])).expect("parses");
        assert_eq!(got["pennant"], ["alloc", "default", "std"]);
        assert_eq!(
            got["stoker"],
            ["local"],
            "a path package beats a registry one"
        );
        assert!(!got.contains_key("tamer") && !got.contains_key("serde"));
        assert!(family_features("{", &set(&[])).is_err());
        assert!(family_features("{}", &set(&[])).is_err());
    }

    fn lines(lock: &str) -> Vec<String> {
        judge_lock(lock, &wave())
            .expect("parses")
            .iter()
            .map(|f| format!("{}: {}", f.location, f.text))
            .collect()
    }

    const ALL_OK: &str = "[[package]]\nname = \"pennant\"\nversion = \"0.9.3\"\n\
        [[package]]\nname = \"stoker\"\nversion = \"0.4.1+meta\"\n\
        [[package]]\nname = \"rgb\"\nversion = \"0.8.50\"\n\
        [[package]]\nname = \"esp-hal\"\nversion = \"1.2.2\"\n\
        [[package]]\nname = \"syn\"\nversion = \"1.0.0\"\n\
        [[package]]\nname = \"syn\"\nversion = \"2.0.0\"\n";

    #[test]
    fn a_lock_on_the_wave_has_no_findings_and_other_crates_are_ignored() {
        assert!(lines(ALL_OK).is_empty());
    }

    #[test]
    fn a_duplicate_names_its_requirers_and_which_copies_are_off() {
        let lock = "[[package]]\nname = \"wave-canary\"\nversion = \"0.0.0\"\ndependencies = [\"pennant 0.9.3\"]\n\
            [[package]]\nname = \"old\"\nversion = \"1.0.0\"\ndependencies = [\"pennant 0.8.1\"]\n\
            [[package]]\nname = \"older\"\nversion = \"0.2.0\"\ndependencies = [\"pennant 0.8.1\", \"pennant\"]\n\
            [[package]]\nname = \"pennant\"\nversion = \"0.9.3\"\n\
            [[package]]\nname = \"pennant\"\nversion = \"0.8.1\"\n\
            [[package]]\nname = \"stoker\"\nversion = \"0.4.1\"\n\
            [[package]]\nname = \"rgb\"\nversion = \"0.8.1\"\n[[package]]\nname = \"rgb\"\nversion = \"0.8.9\"\n\
            [[package]]\nname = \"esp-hal\"\nversion = \"1.2.2\"\n";
        assert_eq!(
            lines(lock),
            [
                "pennant: 2 copies: 0.8.1, 0.9.3; off the wave: 0.8.1 (required by old 1.0.0, older 0.2.0)",
                "rgb: 2 copies: 0.8.1, 0.8.9; off the wave: none",
            ]
        );
    }

    #[test]
    fn one_off_copy_names_the_version_and_the_wave_requirement() {
        let lock = ALL_OK.replace("0.8.50", "0.7.5").replace("1.2.2", "1.2.3");
        assert_eq!(
            lines(&lock),
            [
                "esp-hal: resolved 1.2.3, wave has \"=1.2.2\"",
                "rgb: resolved 0.7.5, wave has \"0.8\"",
            ]
        );
        // Below the minimum, and a pre-release outside the wave, are off too.
        let pre = ALL_OK.replace("0.9.3", "0.9.4-rc.1");
        assert_eq!(
            lines(&pre),
            ["pennant: resolved 0.9.4-rc.1, wave has \"0.9\""]
        );
    }

    #[test]
    fn family_crates_missing_from_the_lock_are_listed_in_order() {
        assert_eq!(
            lines("[[package]]\nname = \"rgb\"\nversion = \"0.8.1\"\n"),
            [
                "pennant: not in the resolved graph",
                "stoker: not in the resolved graph"
            ]
        );
        assert!(judge_lock("[[package", &wave()).is_err());
    }
}

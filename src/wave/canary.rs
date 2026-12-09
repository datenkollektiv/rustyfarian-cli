//! `wave canary` (W13), pure half: the scratch manifest, the features to turn on, and the verdict
//! on the resolved lockfile and on `cargo metadata`. `wave_cmd.rs` runs cargo; nothing here starts a
//! process or touches the filesystem (paths are canonicalised through a function handed in).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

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
/// It ends with an empty `[workspace]` table, so the scratch crate is its own workspace root and a
/// `--keep DIR` inside a Cargo workspace does not join it.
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
    lines.push(String::new());
    lines.push("[workspace]".to_string());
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
    /// No `source` key: a path package (a patched checkout, or the scratch crate itself).
    local: bool,
    /// The lock's `source`, when it has one (`registry+…`, `sparse+…`, `git+…`).
    source: Option<&'a str>,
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

/// A package of `cargo metadata` that has no `source`: a path package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPackage {
    pub name: String,
    pub version: String,
    pub manifest_path: PathBuf,
}

/// The path packages of `cargo metadata` JSON, the scratch crate left out.
pub fn local_packages(metadata_json: &str) -> Result<Vec<LocalPackage>, String> {
    let doc: serde_json::Value = serde_json::from_str(metadata_json)
        .map_err(|e| format!("cannot parse `cargo metadata` output: {e}"))?;
    let packages = doc
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .ok_or("`cargo metadata` output has no packages list")?;
    let mut local = Vec::new();
    for pkg in packages {
        if pkg.get("source").is_some_and(|s| !s.is_null()) {
            continue;
        }
        let text = |key: &str| pkg.get(key).and_then(serde_json::Value::as_str);
        let name = text("name").ok_or("a `cargo metadata` package has no name")?;
        if name == SCRATCH_NAME {
            continue;
        }
        local.push(LocalPackage {
            name: name.to_string(),
            version: text("version").unwrap_or("").to_string(),
            manifest_path: PathBuf::from(text("manifest_path").ok_or_else(|| {
                format!("`cargo metadata` lists the path package {name} without a manifest_path")
            })?),
        });
    }
    Ok(local)
}

/// What the final `cargo metadata` knows, and how to canonicalise a path (the caller's, so this
/// module stays free of the filesystem).
pub struct PatchProof<'a> {
    pub local: &'a [LocalPackage],
    pub canonicalize: &'a dyn Fn(&Path) -> Result<PathBuf, String>,
}

/// The finding text when the path package(s) named `krate` are not the checkout at `path`.
fn judge_source(krate: &str, path: &Path, proof: &PatchProof<'_>) -> Option<String> {
    let manifest = path.join("Cargo.toml");
    let want = match (proof.canonicalize)(&manifest) {
        Ok(want) => want,
        Err(e) => {
            return Some(format!(
                "--patch {} could not be checked: cannot resolve {}: {e}",
                path.display(),
                manifest.display()
            ));
        }
    };
    let ours: Vec<&LocalPackage> = proof.local.iter().filter(|p| p.name == krate).collect();
    if ours.is_empty() {
        return Some(format!(
            "--patch {} was not used: cargo metadata lists no path package {krate}",
            path.display()
        ));
    }
    let mut elsewhere = Vec::new();
    for pkg in ours {
        match (proof.canonicalize)(&pkg.manifest_path) {
            Ok(got) if got == want => {}
            Ok(_) => elsewhere.push(format!(
                "{} from {}",
                pkg.version,
                pkg.manifest_path
                    .parent()
                    .unwrap_or(Path::new(""))
                    .display()
            )),
            Err(e) => {
                return Some(format!(
                    "--patch {} could not be checked: cannot resolve {}: {e}",
                    path.display(),
                    pkg.manifest_path.display()
                ));
            }
        }
    }
    if elsewhere.is_empty() {
        return None;
    }
    elsewhere.sort();
    Some(format!(
        "--patch {} was not used: cargo resolved {krate} {}, not the checkout",
        path.display(),
        elsewhere.join(", ")
    ))
}

/// One W13 finding per `--patch` that cargo did not use. Used means a path package of that name in
/// the lock (the scratch crate does not count) and no `[[patch.unused]]` entry for it.
fn judge_patches(
    packages: &[Locked<'_>],
    unused: &BTreeMap<&str, Vec<&str>>,
    patches: &BTreeMap<String, PathBuf>,
    proof: Option<&PatchProof<'_>>,
) -> Vec<Finding> {
    let mut found = Vec::new();
    for (krate, path) in patches {
        let skipped = unused.get(krate.as_str());
        let used = packages
            .iter()
            .any(|p| p.name == krate && p.local && p.name != SCRATCH_NAME);
        if used && skipped.is_none() {
            // The lock only says some path package has the name; metadata says which one.
            if let Some(text) = proof.and_then(|proof| judge_source(krate, path, proof)) {
                found.push(Finding::fail("W13", krate.as_str(), text));
            }
            continue;
        }
        let registry: BTreeSet<&str> = packages
            .iter()
            .filter(|p| p.name == krate && !p.local)
            .map(|p| p.version)
            .collect();
        let checkout = skipped.map(|v| v.join(", "));
        let mut text = format!("--patch {} was not used: ", path.display());
        if registry.is_empty() {
            text.push_str(&format!("{krate} is not in the resolved graph"));
            if let Some(v) = &checkout {
                text.push_str(&format!(" (checkout {v})"));
            }
        } else {
            let all: Vec<&str> = registry.into_iter().collect();
            text.push_str(&format!(
                "cargo resolved {} from the registry, not the checkout",
                all.join(", ")
            ));
            if let Some(v) = &checkout {
                text.push_str(&format!(" ({v})"));
            }
            let pre = skipped.is_some_and(|vs| {
                vs.iter()
                    .any(|v| Version::parse(v).is_ok_and(|v| !v.pre.is_empty()))
            });
            if pre {
                text.push_str(
                    "; the scratch requirement \"*\" does not select a pre-release, so a pre-release checkout cannot be canaried",
                );
            }
        }
        found.push(Finding::fail("W13", krate.as_str(), text));
    }
    found
}

/// W13 findings for the resolved lockfile `lock_text`, with every `--patch` in `patches` checked
/// against it and, given `proof`, against the final `cargo metadata`; `Err` when it does not parse.
pub fn judge_lock(
    lock_text: &str,
    wave: &Wave,
    patches: &BTreeMap<String, PathBuf>,
    proof: Option<&PatchProof<'_>>,
) -> Result<Vec<Finding>, String> {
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
                local: p.get("source").is_none(),
                source: p.get("source").and_then(toml::Value::as_str),
            })
        })
        .collect();
    let mut unused: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for entry in doc
        .get("patch")
        .and_then(|p| p.get("unused"))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(name) = entry.get("name").and_then(toml::Value::as_str) {
            let version = entry.get("version").and_then(toml::Value::as_str);
            unused.entry(name).or_default().extend(version);
        }
    }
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
    // A family or one-copy crate from a path or a git URL, with no `--patch` asking for it, is not
    // the registry copy a new consumer gets (a `[patch]` in a cargo config can do this).
    let off_registry: BTreeSet<(&str, String)> = packages
        .iter()
        .filter(|p| p.name != SCRATCH_NAME)
        .filter(|p| wave.family.contains(p.name) || wave.one_copy.contains(p.name))
        .filter(|p| !patches.contains_key(p.name))
        .filter_map(|p| match p.source {
            None => Some((
                p.name,
                format!(
                    "resolved from a local path, not the registry; pass --patch {}=PATH if that is intended",
                    p.name
                ),
            )),
            Some(s) if s.starts_with("registry+") || s.starts_with("sparse+") => None,
            Some(s) => Some((p.name, format!("resolved from {s}, not the registry"))),
        })
        .collect();
    for (krate, text) in off_registry {
        found.push(Finding::fail("W13", krate, text));
    }
    found.extend(judge_patches(&packages, &unused, patches, proof));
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
             [patch.crates-io]\npennant = { path = \"/w/pen\\\"nant\\\\x\" }\nstoker = { path = \"/w/stoker\" }\n\n[workspace]\n"
        );
        let plain = scratch_manifest(&set(&["pennant"]), &BTreeMap::new(), &BTreeMap::new());
        assert!(!plain.contains("patch"), "{plain}");
        assert!(plain.ends_with("\n\n[workspace]\n"), "{plain}");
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
        patched(lock, &[])
    }

    fn patched(lock: &str, patches: &[(&str, &str)]) -> Vec<String> {
        let patches = patches
            .iter()
            .map(|(k, p)| (k.to_string(), PathBuf::from(p)))
            .collect();
        judge_lock(lock, &wave(), &patches, None)
            .expect("parses")
            .iter()
            .map(|f| format!("{}: {}", f.location, f.text))
            .collect()
    }

    const REGISTRY: &str = "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

    /// `lock` with a registry `source` after every package's version, except the scratch crate and
    /// the packages named in `local` (path packages).
    fn registry(lock: &str, local: &[&str]) -> String {
        let mut out = String::new();
        let mut name = "";
        for line in lock.split_inclusive('\n') {
            out.push_str(line);
            if let Some(n) = line.strip_prefix("name = \"") {
                name = n.trim_end().trim_end_matches('"');
            }
            if line.starts_with("version = \"") && name != SCRATCH_NAME && !local.contains(&name) {
                out.push_str(REGISTRY);
            }
        }
        out
    }

    const ALL_OK_RAW: &str = "[[package]]\nname = \"pennant\"\nversion = \"0.9.3\"\n\
        [[package]]\nname = \"stoker\"\nversion = \"0.4.1+meta\"\n\
        [[package]]\nname = \"rgb\"\nversion = \"0.8.50\"\n\
        [[package]]\nname = \"esp-hal\"\nversion = \"1.2.2\"\n\
        [[package]]\nname = \"syn\"\nversion = \"1.0.0\"\n\
        [[package]]\nname = \"syn\"\nversion = \"2.0.0\"\n";

    /// A lock on the wave, every package from the registry.
    fn all_ok() -> String {
        registry(ALL_OK_RAW, &[])
    }

    #[test]
    fn a_lock_on_the_wave_has_no_findings_and_other_crates_are_ignored() {
        assert!(lines(&all_ok()).is_empty());
    }

    #[test]
    fn a_duplicate_names_its_requirers_and_which_copies_are_off() {
        let raw = "[[package]]\nname = \"wave-canary\"\nversion = \"0.0.0\"\ndependencies = [\"pennant 0.9.3\"]\n\
            [[package]]\nname = \"old\"\nversion = \"1.0.0\"\ndependencies = [\"pennant 0.8.1\"]\n\
            [[package]]\nname = \"older\"\nversion = \"0.2.0\"\ndependencies = [\"pennant 0.8.1\", \"pennant\"]\n\
            [[package]]\nname = \"pennant\"\nversion = \"0.9.3\"\n\
            [[package]]\nname = \"pennant\"\nversion = \"0.8.1\"\n\
            [[package]]\nname = \"stoker\"\nversion = \"0.4.1\"\n\
            [[package]]\nname = \"rgb\"\nversion = \"0.8.1\"\n[[package]]\nname = \"rgb\"\nversion = \"0.8.9\"\n\
            [[package]]\nname = \"esp-hal\"\nversion = \"1.2.2\"\n";
        let lock = registry(raw, &[]);
        assert_eq!(
            lines(&lock),
            [
                "pennant: 2 copies: 0.8.1, 0.9.3; off the wave: 0.8.1 (required by old 1.0.0, older 0.2.0)",
                "rgb: 2 copies: 0.8.1, 0.8.9; off the wave: none",
            ]
        );
    }

    #[test]
    fn one_off_copy_names_the_version_and_the_wave_requirement() {
        let lock = all_ok()
            .replace("0.8.50", "0.7.5")
            .replace("1.2.2", "1.2.3");
        assert_eq!(
            lines(&lock),
            [
                "esp-hal: resolved 1.2.3, wave has \"=1.2.2\"",
                "rgb: resolved 0.7.5, wave has \"0.8\"",
            ]
        );
        // Below the minimum, and a pre-release outside the wave, are off too.
        let pre = all_ok().replace("0.9.3", "0.9.4-rc.1");
        assert_eq!(
            lines(&pre),
            ["pennant: resolved 0.9.4-rc.1, wave has \"0.9\""]
        );
    }

    #[test]
    fn family_crates_missing_from_the_lock_are_listed_in_order() {
        assert_eq!(
            lines(&registry(
                "[[package]]\nname = \"rgb\"\nversion = \"0.8.1\"\n",
                &[]
            )),
            [
                "pennant: not in the resolved graph",
                "stoker: not in the resolved graph"
            ]
        );
        assert!(judge_lock("[[package", &wave(), &BTreeMap::new(), None).is_err());
    }

    /// A lock on the wave, plus extra lock text (pennant is from the registry already).
    fn registry_pennant(extra: &str) -> String {
        all_ok() + extra
    }

    #[test]
    fn a_skipped_pre_release_patch_names_the_crate_the_path_and_the_reason() {
        let lock =
            registry_pennant("[[patch.unused]]\nname = \"pennant\"\nversion = \"0.9.4-rc.1\"\n");
        assert_eq!(
            patched(&lock, &[("pennant", "/w/pennant")]),
            [
                "pennant: --patch /w/pennant was not used: cargo resolved 0.9.3 from the registry, \
                 not the checkout (0.9.4-rc.1); the scratch requirement \"*\" does not select a \
                 pre-release, so a pre-release checkout cannot be canaried"
            ]
        );
    }

    #[test]
    fn a_skipped_release_patch_has_no_pre_release_hint() {
        let lock = registry_pennant("[[patch.unused]]\nname = \"pennant\"\nversion = \"0.9.4\"\n");
        assert_eq!(
            patched(&lock, &[("pennant", "/w/p")]),
            [
                "pennant: --patch /w/p was not used: cargo resolved 0.9.3 from the registry, not the checkout (0.9.4)"
            ]
        );
        // No `[[patch.unused]]` entry, only a registry copy: the version part is dropped.
        assert_eq!(
            patched(&registry_pennant(""), &[("pennant", "/w/p")]),
            [
                "pennant: --patch /w/p was not used: cargo resolved 0.9.3 from the registry, not the checkout"
            ]
        );
    }

    #[test]
    fn a_patch_for_a_crate_outside_the_graph_says_so() {
        let lock = all_ok() + "[[patch.unused]]\nname = \"tamer\"\nversion = \"0.1.0\"\n";
        assert_eq!(
            patched(&lock, &[("tamer", "/w/t"), ("other", "/w/o")]),
            [
                "other: --patch /w/o was not used: other is not in the resolved graph",
                "tamer: --patch /w/t was not used: tamer is not in the resolved graph (checkout 0.1.0)",
            ]
        );
    }

    /// ALL_OK with pennant a path package, as cargo locks a used patch.
    fn local_pennant() -> String {
        registry(ALL_OK_RAW, &["pennant"])
    }

    #[test]
    fn a_used_patch_passes_and_the_scratch_crate_is_no_proof() {
        assert!(patched(&local_pennant(), &[("pennant", "/w/p")]).is_empty());
        let own = all_ok() + "[[package]]\nname = \"wave-canary\"\nversion = \"0.0.0\"\n";
        assert_eq!(
            patched(&own, &[(SCRATCH_NAME, "/w/s")]),
            ["wave-canary: --patch /w/s was not used: wave-canary is not in the resolved graph"]
        );
    }

    #[test]
    fn a_used_patch_next_to_a_registry_copy_keeps_only_the_duplicate_finding() {
        let lock = local_pennant()
            + &format!("[[package]]\nname = \"pennant\"\nversion = \"0.8.1\"\n{REGISTRY}");
        assert_eq!(
            patched(&lock, &[("pennant", "/w/p")]),
            ["pennant: 2 copies: 0.8.1, 0.9.3; off the wave: 0.8.1"]
        );
    }

    #[test]
    fn a_family_crate_from_a_local_path_needs_its_own_patch() {
        let both = registry(ALL_OK_RAW, &["pennant", "stoker"]);
        // A is patched, B is not: only B fails.
        assert_eq!(
            patched(&both, &[("pennant", "/w/a")]),
            [
                "stoker: resolved from a local path, not the registry; pass --patch stoker=PATH if that is intended"
            ]
        );
        // Without any patch both fail, in order; with both patched none does.
        assert_eq!(lines(&both).len(), 2);
        assert!(patched(&both, &[("pennant", "/w/a"), ("stoker", "/w/b")]).is_empty());
        // A one-copy crate counts too; a crate outside the wave and the scratch crate do not.
        let esp = registry(ALL_OK_RAW, &["esp-hal", "syn"])
            + "[[package]]\nname = \"wave-canary\"\nversion = \"0.0.0\"\n";
        assert_eq!(
            lines(&esp),
            [
                "esp-hal: resolved from a local path, not the registry; pass --patch esp-hal=PATH if that is intended"
            ]
        );
    }

    #[test]
    fn a_family_crate_from_git_fails_and_registry_sources_pass() {
        let git = "git+https://example.org/pennant?rev=abc#abc123";
        let with = |name: &str, source: &str| {
            registry(ALL_OK_RAW, &[name]).replace(
                &format!("name = \"{name}\"\nversion"),
                &format!("name = \"{name}\"\nsource = \"{source}\"\nversion"),
            )
        };
        assert_eq!(
            lines(&with("pennant", git)),
            [format!("pennant: resolved from {git}, not the registry")]
        );
        // A one-copy crate too; a patched crate is exempt; sparse and registry sources pass.
        assert_eq!(
            lines(&with("rgb", "git+https://example.org/rgb")),
            ["rgb: resolved from git+https://example.org/rgb, not the registry"]
        );
        // A patched crate is exempt from this rule (the patch step judges it).
        let got = patched(&with("pennant", git), &[("pennant", "/w/p")]);
        assert!(
            got.iter().all(|l| !l.contains("resolved from git")),
            "{got:?}"
        );
        assert!(lines(&with("pennant", "sparse+https://index.crates.io/")).is_empty());
        assert!(lines(&with("pennant", "registry+https://x/")).is_empty());
        // A crate outside the wave is ignored.
        assert!(lines(&with("syn", "git+https://example.org/syn")).is_empty());
    }

    fn meta(entries: &[(&str, &str, Option<&str>)]) -> Vec<LocalPackage> {
        let json: Vec<String> = entries
            .iter()
            .map(|(name, version, manifest)| {
                let source = if manifest.is_some() {
                    "null"
                } else {
                    "\"registry+x\""
                };
                format!(
                    "{{\"name\": \"{name}\", \"version\": \"{version}\", \"source\": {source}, \"manifest_path\": \"{}\"}}",
                    manifest.unwrap_or("/registry/Cargo.toml")
                )
            })
            .collect();
        local_packages(&format!("{{\"packages\": [{}]}}", json.join(","))).expect("parses")
    }

    /// Judge the lock with `local_pennant` and metadata; `canon` maps a manifest to its real path.
    fn proved(
        local: &[LocalPackage],
        canon: &dyn Fn(&Path) -> Result<PathBuf, String>,
        lock: &str,
    ) -> Vec<String> {
        let patches = BTreeMap::from([("pennant".to_string(), PathBuf::from("/w/p"))]);
        let proof = PatchProof {
            local,
            canonicalize: canon,
        };
        judge_lock(lock, &wave(), &patches, Some(&proof))
            .expect("parses")
            .iter()
            .map(|f| format!("{}: {}", f.location, f.text))
            .collect()
    }

    fn same(p: &Path) -> Result<PathBuf, String> {
        Ok(p.to_path_buf())
    }

    #[test]
    fn the_metadata_path_must_be_the_checkout() {
        let lock = local_pennant();
        let ok = meta(&[("pennant", "0.9.4", Some("/w/p/Cargo.toml"))]);
        assert!(proved(&ok, &same, &lock).is_empty());
        // Cargo-side paths are canonicalised too: a link and its target are one checkout.
        let real = |p: &Path| Ok(PathBuf::from(p.to_string_lossy().replace("/link", "/w/p")));
        let linked = meta(&[("pennant", "0.9.4", Some("/link/Cargo.toml"))]);
        assert!(proved(&linked, &real, &lock).is_empty());

        let other = meta(&[("pennant", "0.9.5", Some("/o/p/Cargo.toml"))]);
        assert_eq!(
            proved(&other, &same, &lock),
            [
                "pennant: --patch /w/p was not used: cargo resolved pennant 0.9.5 from /o/p, not the checkout"
            ]
        );
        let two = meta(&[
            ("pennant", "0.9.5", Some("/o/p/Cargo.toml")),
            ("pennant", "0.9.4", Some("/w/p/Cargo.toml")),
            ("pennant", "0.9.6", Some("/q/p/Cargo.toml")),
        ]);
        assert_eq!(
            proved(&two, &same, &lock),
            [
                "pennant: --patch /w/p was not used: cargo resolved pennant 0.9.5 from /o/p, 0.9.6 from /q/p, not the checkout"
            ]
        );
    }

    #[test]
    fn registry_and_scratch_packages_are_no_path_copies() {
        let lock = local_pennant();
        let json = r#"{"packages": [
            {"name": "wave-canary", "version": "0.0.0", "source": null, "manifest_path": "/s/Cargo.toml"},
            {"name": "pennant", "version": "0.8.1", "source": "registry+x", "manifest_path": "/r/Cargo.toml"},
            {"name": "pennant", "version": "0.9.4", "source": null, "manifest_path": "/w/p/Cargo.toml"}
        ]}"#;
        let local = local_packages(json).expect("parses");
        assert_eq!(local.len(), 1);
        assert!(proved(&local, &same, &lock).is_empty());
        // No path package of that name at all.
        assert_eq!(
            proved(&[], &same, &lock),
            ["pennant: --patch /w/p was not used: cargo metadata lists no path package pennant"]
        );
        assert!(local_packages("{").is_err());
        assert!(local_packages("{}").is_err());
        assert!(local_packages(r#"{"packages": [{"name": "a", "source": null}]}"#).is_err());
    }

    #[test]
    fn a_path_that_cannot_be_canonicalised_is_a_failing_finding() {
        let lock = local_pennant();
        let local = meta(&[("pennant", "0.9.4", Some("/gone/Cargo.toml"))]);
        let fails = |p: &Path| {
            if p.starts_with("/gone") {
                Err("No such file".to_string())
            } else {
                Ok(p.to_path_buf())
            }
        };
        assert_eq!(
            proved(&local, &fails, &lock),
            [
                "pennant: --patch /w/p could not be checked: cannot resolve /gone/Cargo.toml: No such file"
            ]
        );
        let requested = |_: &Path| Err("denied".to_string());
        assert_eq!(
            proved(&local, &requested, &lock),
            ["pennant: --patch /w/p could not be checked: cannot resolve /w/p/Cargo.toml: denied"]
        );
    }

    #[test]
    fn a_patch_the_lock_rejects_gets_only_the_lock_finding() {
        let lock = registry_pennant("[[patch.unused]]\nname = \"pennant\"\nversion = \"0.9.4\"\n");
        let other = meta(&[("pennant", "0.9.5", Some("/o/p/Cargo.toml"))]);
        let got = proved(&other, &same, &lock);
        assert_eq!(got.len(), 1);
        assert!(got[0].contains("from the registry"), "{got:?}");
        // No metadata: the lock decides alone.
        assert!(patched(&local_pennant(), &[("pennant", "/w/p")]).is_empty());
    }
}

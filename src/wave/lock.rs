//! W09: a committed `Cargo.lock` holds one version of every `one-copy` crate.

use std::collections::{BTreeMap, BTreeSet};

use super::report::Finding;

/// Findings for `text`, the lockfile at `rel`; `Err` when it does not parse.
pub fn check_lock(
    rel: &str,
    text: &str,
    one_copy: &BTreeSet<String>,
) -> Result<Vec<Finding>, String> {
    let doc: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut versions: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    let packages = doc.get("package").and_then(toml::Value::as_array);
    for pkg in packages.into_iter().flatten() {
        let name = pkg.get("name").and_then(toml::Value::as_str);
        let version = pkg.get("version").and_then(toml::Value::as_str);
        if let (Some(name), Some(version)) = (name, version)
            && one_copy.contains(name)
        {
            versions.entry(name).or_default().insert(version);
        }
    }
    Ok(versions
        .into_iter()
        .filter(|(_, seen)| seen.len() > 1)
        .map(|(krate, seen)| {
            let list: Vec<&str> = seen.iter().copied().collect();
            Finding::fail(
                "W09",
                rel,
                format!(
                    "{krate} is locked {} times: {}",
                    list.len(),
                    list.join(", ")
                ),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "version = 4\n\
        [[package]]\nname = \"rgb\"\nversion = \"0.8.50\"\n\
        [[package]]\nname = \"rgb\"\nversion = \"0.8.9\"\n\
        [[package]]\nname = \"rgb\"\nversion = \"0.8.9\"\n\
        [[package]]\nname = \"esp-hal\"\nversion = \"1.2.2\"\n\
        [[package]]\nname = \"esp-hal\"\nversion = \"1.2.2\"\n\
        [[package]]\nname = \"aaa\"\nversion = \"1.0.0\"\n\
        [[package]]\nname = \"aaa\"\nversion = \"2.0.0\"\n\
        [[package]]\nname = \"zzz\"\nversion = \"1.0.0\"\n\
        [[package]]\nname = \"zzz\"\nversion = \"1.1.0\"\n";

    #[test]
    fn duplicated_one_copy_crates_are_listed_in_name_order_with_sorted_strings() {
        let one: BTreeSet<String> = ["rgb", "esp-hal", "zzz", "aaa"].map(String::from).into();
        let got = check_lock("sub/Cargo.lock", LOCK, &one).expect("parses");
        let lines: Vec<_> = got
            .iter()
            .map(|f| format!("{} {}: {}", f.check, f.location, f.text))
            .collect();
        assert_eq!(
            lines,
            [
                "W09 sub/Cargo.lock: aaa is locked 2 times: 1.0.0, 2.0.0",
                "W09 sub/Cargo.lock: rgb is locked 2 times: 0.8.50, 0.8.9",
                "W09 sub/Cargo.lock: zzz is locked 2 times: 1.0.0, 1.1.0",
            ]
        );
    }

    #[test]
    fn crates_outside_one_copy_and_bad_lockfiles() {
        let one: BTreeSet<String> = ["esp-hal"].map(String::from).into();
        assert!(
            check_lock("Cargo.lock", LOCK, &one)
                .expect("parses")
                .is_empty()
        );
        assert!(check_lock("Cargo.lock", "[[package", &one).is_err());
    }
}

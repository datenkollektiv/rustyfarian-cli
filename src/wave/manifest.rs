//! `Cargo.toml` checks W02, W03, W04 and W10 (ADR-012 decision 3: lines from TOML spans).

use semver::Version;
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use super::file::Wave;
use super::report::Finding;
use super::req::{compare, is_partial_exact, parse_req, version_in_line};

const DEP_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// What the root `Cargo.toml` says about the wave.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RootInfo {
    /// `workspace.metadata.rustyfarian.wave`, else `package.metadata.rustyfarian.wave`; an empty
    /// string counts as absent.
    pub declared: Option<String>,
    /// `workspace.package.version`, for members that inherit their version.
    pub ws_version: Option<String>,
}

fn table<'a, 'i>(v: &'a Spanned<DeValue<'i>>) -> Option<&'a DeTable<'i>> {
    v.get_ref().as_table()
}

fn sub<'a, 'i>(t: &'a DeTable<'i>, key: &str) -> Option<&'a DeTable<'i>> {
    t.get(key).and_then(table)
}

fn str_at<'a>(t: &'a DeTable<'_>, key: &str) -> Option<&'a str> {
    t.get(key).and_then(|v| v.get_ref().as_str())
}

/// Read the wave declaration and workspace version of the root manifest.
pub fn root_info(text: &str) -> Result<RootInfo, String> {
    let doc = DeTable::parse(text).map_err(|e| parse_message(text, &e))?;
    let root = doc.get_ref();
    let wave_in = |t: Option<&DeTable<'_>>| {
        t.and_then(|t| sub(t, "metadata"))
            .and_then(|t| sub(t, "rustyfarian"))
            .and_then(|t| str_at(t, "wave"))
            .filter(|w| !w.is_empty())
            .map(str::to_string)
    };
    let workspace = sub(root, "workspace");
    Ok(RootInfo {
        declared: wave_in(workspace).or_else(|| wave_in(sub(root, "package"))),
        ws_version: workspace
            .and_then(|t| sub(t, "package"))
            .and_then(|t| str_at(t, "version"))
            .map(str::to_string),
    })
}

fn line_of(text: &str, offset: usize) -> usize {
    text.as_bytes()[..offset.min(text.len())]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

fn parse_message(text: &str, err: &toml::de::Error) -> String {
    match err.span() {
        Some(span) => format!("{} (line {})", err.message(), line_of(text, span.start)),
        None => err.message().to_string(),
    }
}

/// `# wave-pin: <reason>` with a reason, anywhere on the line.
fn has_pin(line: &str) -> bool {
    line.match_indices('#').any(|(i, _)| {
        line[i + 1..]
            .trim_start()
            .strip_prefix("wave-pin:")
            .is_some_and(|reason| !reason.trim_start().is_empty())
    })
}

/// A `# wave-pin:` comment on the entry's line (1-based) or in the comment lines directly above.
fn justified(text: &str, line: usize) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let Some(mut i) = line.checked_sub(1).filter(|i| *i < lines.len()) else {
        return false;
    };
    if has_pin(lines[i]) {
        return true;
    }
    while i > 0 {
        i -= 1;
        if !lines[i].trim_start().starts_with('#') {
            break;
        }
        if has_pin(lines[i]) {
            return true;
        }
    }
    false
}

/// Every dependency entry of a manifest: `dependencies`, `dev-dependencies`,
/// `build-dependencies`, `workspace.dependencies`, then the same three per `target.*`.
fn dep_entries<'a, 'i>(
    root: &'a DeTable<'i>,
) -> Vec<(
    &'a Spanned<std::borrow::Cow<'i, str>>,
    &'a Spanned<DeValue<'i>>,
)> {
    let mut tables: Vec<&DeTable<'i>> = DEP_TABLES.iter().filter_map(|t| sub(root, t)).collect();
    tables.extend(sub(root, "workspace").and_then(|w| sub(w, "dependencies")));
    if let Some(targets) = sub(root, "target") {
        for (_, spec) in targets {
            if let Some(per_target) = table(spec) {
                tables.extend(DEP_TABLES.iter().filter_map(|t| sub(per_target, t)));
            }
        }
    }
    tables.into_iter().flatten().collect()
}

/// Check one manifest against `wave`. `rel` is its path from the repo root; `ws_version` the root
/// manifest's `workspace.package.version`.
pub fn check_manifest(
    rel: &str,
    text: &str,
    wave: &Wave,
    ws_version: Option<&str>,
) -> Vec<Finding> {
    let doc = match DeTable::parse(text) {
        Ok(doc) => doc,
        Err(e) => {
            let msg = format!("unreadable manifest: {}", parse_message(text, &e));
            return vec![Finding::fail("W02", rel, msg)];
        }
    };
    let root = doc.get_ref();
    let mut found = Vec::new();
    let at = |key: &Spanned<std::borrow::Cow<'_, str>>| {
        format!("{rel}:{}", line_of(text, key.span().start))
    };

    for (key, spec) in dep_entries(root) {
        let name: &str = key.get_ref();
        let spec_table = table(spec);
        let krate = spec_table
            .and_then(|t| str_at(t, "package"))
            .unwrap_or(name);
        let Some(wave_req) = wave.reqs.get(krate) else {
            continue;
        };
        let check = if wave.family.contains(krate) {
            "W03"
        } else {
            "W02"
        };
        let version = match spec_table {
            Some(t) => {
                if matches!(
                    t.get("workspace").map(|v| v.get_ref()),
                    Some(DeValue::Boolean(true))
                ) {
                    continue; // judged where the workspace declares it
                }
                if t.contains_key("git") {
                    found.push(Finding::fail(
                        "W10",
                        at(key),
                        format!("{krate} comes from git, not from the wave"),
                    ));
                    continue;
                }
                // No version: a path dependency on the repo's own crate; checked below.
                match str_at(t, "version") {
                    Some(v) => v,
                    None => continue,
                }
            }
            None => match spec.get_ref().as_str() {
                Some(v) => v,
                None => continue,
            },
        };
        let shown = wave_req.show();
        let Some(req) = parse_req(version) else {
            let problem = if is_partial_exact(version) {
                "an exact requirement needs a full version, such as \"=1.2.2\"".to_string()
            } else {
                "use a caret or an exact requirement".to_string()
            };
            found.push(Finding::fail(
                check,
                at(key),
                format!("{krate} = \"{version}\": {problem} (wave: \"{shown}\")"),
            ));
            continue;
        };
        if let Some(reason) = compare(wave_req, &req) {
            found.push(Finding::fail(
                check,
                at(key),
                format!("{krate} = \"{version}\", wave has \"{shown}\": {reason}"),
            ));
        } else if req.exact && !wave_req.exact && !justified(text, line_of(text, key.span().start))
        {
            found.push(Finding::fail(
                "W04",
                at(key),
                format!(
                    "{krate} = \"{version}\" is an exact pin the wave does not make; add `# wave-pin: <reason>`"
                ),
            ));
        }
    }

    for section in ["patch", "replace"] {
        let Some(tables) = sub(root, section) else {
            continue;
        };
        // [patch.<registry>] holds the entries; [replace] holds them directly.
        let sources: Vec<&DeTable<'_>> = if section == "patch" {
            tables.values().filter_map(table).collect()
        } else {
            vec![tables]
        };
        for source in sources {
            for (key, _) in source {
                if wave.reqs.contains_key::<str>(key.get_ref()) {
                    found.push(Finding::fail(
                        "W10",
                        at(key),
                        format!("[{section}] overrides {}", key.get_ref()),
                    ));
                }
            }
        }
    }

    if let Some(package) = sub(root, "package")
        && let Some(name) = str_at(package, "name").filter(|n| wave.family.contains(*n))
    {
        {
            let version = match package.get("version").map(|v| v.get_ref()) {
                Some(DeValue::String(s)) => Some(s.as_ref()),
                Some(DeValue::Table(_)) => ws_version,
                _ => None,
            };
            let in_line = version
                .and_then(|v| Version::parse(v).ok())
                .is_some_and(|v| wave.reqs.get(name).is_some_and(|w| version_in_line(&v, w)));
            if !in_line {
                let shown = wave.reqs.get(name).map(|r| r.show()).unwrap_or_default();
                found.push(Finding::fail(
                    "W03",
                    rel,
                    format!(
                        "{name} is version {}, wave has \"{shown}\"",
                        version.unwrap_or("None")
                    ),
                ));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wave::file::load_waves;

    fn wave() -> Wave {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("2026-12.toml"),
            "[wave]\nname = \"2026-12\"\n\
             [stack]\nesp-hal = \"=1.2.2\"\nrgb = \"0.8\"\nembassy-futures = \"0.1\"\nserde = \"1\"\n\
             [family]\npennant = \"0.9\"\nstoker = \"0.4\"\n",
        )
        .expect("write");
        load_waves(dir.path())
            .expect("loads")
            .get("2026-12")
            .expect("wave")
            .clone()
    }

    fn lines(text: &str) -> Vec<String> {
        check_manifest("m/Cargo.toml", text, &wave(), None)
            .iter()
            .map(|f| format!("{} {}: {}", f.check, f.location, f.text))
            .collect()
    }

    #[test]
    fn spans_give_the_line_of_every_dependency_shape() {
        let text = r#"[package]
name = "x"

[features]
rgb = ["dep:rgb"]

[dependencies]
rgb = "0.7"
embassy-futures = { version = "0.2", features = ["x"] }
pennant.version = "0.8"
pennant.features = ["y"]
renamed = { package = "stoker", version = "0.3" }
"serde" = "2"

[dependencies.esp-hal]
version = "=1.2.3"

[target.'cfg(unix)'.dependencies]
rgb = "0.7"

[workspace.dependencies]
stoker = { version = "0.3" }

[dev-dependencies]
rgb = "0.7"
"#;
        let got = lines(text);
        let at = |n: usize| {
            got.iter()
                .filter(|l| l.contains(&format!("m/Cargo.toml:{n}:")))
                .count()
        };
        for n in [8, 9, 10, 12, 13, 15, 19, 22, 25] {
            assert_eq!(at(n), 1, "line {n}: {got:#?}");
        }
        assert_eq!(got.len(), 9, "{got:#?}");
        assert!(got[0].starts_with(
            "W02 m/Cargo.toml:8: rgb = \"0.7\", wave has \"0.8\": another semver line"
        ));
        assert!(
            got.iter()
                .any(|l| l.starts_with("W03 m/Cargo.toml:12: stoker = \"0.3\""))
        );
        assert!(got.iter().any(
            |l| l.starts_with("W02 m/Cargo.toml:15: esp-hal = \"=1.2.3\"")
                && l.ends_with("the wave pins it exactly")
        ));
    }

    #[test]
    fn walk_order_is_dependencies_then_workspace_then_targets() {
        let text = "[target.'cfg(unix)'.dependencies]\nrgb = \"0.7\"\n[workspace.dependencies]\nrgb = \"0.7\"\n[dev-dependencies]\nrgb = \"0.7\"\n[dependencies]\nrgb = \"0.7\"\n";
        let order: Vec<_> = lines(text)
            .iter()
            .map(|l| l.split(':').nth(1).expect("line").to_string())
            .collect();
        assert_eq!(order, ["8", "6", "4", "2"]);
    }

    #[test]
    fn skips_workspace_members_and_path_dependencies_and_flags_git_and_unparsable() {
        let text = "[dependencies]\nrgb.workspace = true\nstoker = { path = \"../s\" }\npennant = { git = \"https://x\", version = \"0.9\" }\nesp-hal = \"~1.2\"\nserde = \"=1\"\nunrelated = \"9\"\n";
        assert_eq!(
            lines(text),
            [
                "W10 m/Cargo.toml:4: pennant comes from git, not from the wave",
                "W02 m/Cargo.toml:5: esp-hal = \"~1.2\": use a caret or an exact requirement (wave: \"=1.2.2\")",
                "W02 m/Cargo.toml:6: serde = \"=1\": an exact requirement needs a full version, such as \"=1.2.2\" (wave: \"1\")",
            ]
        );
    }

    #[test]
    fn an_exact_pin_the_wave_does_not_make_needs_a_reason() {
        let text = "[dependencies]\nrgb = \"=0.8.1\"\n# wave-pin: upstream bug 12, drop in 0.8.3\nembassy-futures = \"=0.1.2\"\nserde = \"=1.0.1\" # wave-pin: reason\n\n# wave-pin: too far away\n\nstoker = \"=0.4.1\"\n";
        assert_eq!(
            lines(text),
            [
                "W04 m/Cargo.toml:2: rgb = \"=0.8.1\" is an exact pin the wave does not make; add `# wave-pin: <reason>`",
                "W04 m/Cargo.toml:9: stoker = \"=0.4.1\" is an exact pin the wave does not make; add `# wave-pin: <reason>`",
            ]
        );
    }

    #[test]
    fn justified_looks_on_the_line_and_in_the_comment_block_above_only() {
        let text = "a = 1\n# wave-pin: why\n# more\nx = \"=1\"\n\ny = \"=1\"\nz = \"=1\" # wave-pin:\nw = \"=1\" # wave-pin:   because\n#wave-pin:x\nv = 1\n";
        assert!(justified(text, 4));
        assert!(!justified(text, 6));
        assert!(!justified(text, 7), "a pin without a reason is none");
        assert!(justified(text, 8));
        assert!(justified(text, 10));
        assert!(!justified(text, 0));
        assert!(!justified(text, 99));
    }

    #[test]
    fn patch_and_replace_keys_that_are_wave_crates_fail() {
        let text = "[patch.crates-io]\nrgb = { path = \"../rgb\" }\nother = { path = \"x\" }\n[patch.'https://x']\npennant = { path = \"p\" }\n[replace]\nstoker = { path = \"s\" }\n";
        assert_eq!(
            lines(text),
            [
                "W10 m/Cargo.toml:2: [patch] overrides rgb",
                "W10 m/Cargo.toml:5: [patch] overrides pennant",
                "W10 m/Cargo.toml:7: [replace] overrides stoker",
            ]
        );
    }

    #[test]
    fn an_own_family_crate_version_must_be_in_its_line() {
        let check = |text: &str, ws: Option<&str>| -> Vec<String> {
            check_manifest("Cargo.toml", text, &wave(), ws)
                .iter()
                .map(|f| f.text.clone())
                .collect()
        };
        assert!(check("[package]\nname = \"pennant\"\nversion = \"0.9.3\"\n", None).is_empty());
        assert!(
            check(
                "[package]\nname = \"pennant\"\nversion = \"0.9.3-rc.1\"\n",
                None
            )
            .is_empty()
        );
        assert!(check("[package]\nname = \"other\"\nversion = \"7.0.0\"\n", None).is_empty());
        assert_eq!(
            check("[package]\nname = \"pennant\"\nversion = \"0.7.0\"\n", None),
            ["pennant is version 0.7.0, wave has \"0.9\""]
        );
        assert_eq!(
            check(
                "[package]\nname = \"pennant\"\nversion.workspace = true\n",
                Some("0.9.1")
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            check(
                "[package]\nname = \"pennant\"\nversion.workspace = true\n",
                None
            ),
            ["pennant is version None, wave has \"0.9\""]
        );
        assert_eq!(
            check("[package]\nname = \"pennant\"\nversion = \"0.9\"\n", None),
            ["pennant is version 0.9, wave has \"0.9\""]
        );
    }

    #[test]
    fn an_unparsable_manifest_is_a_w02_at_the_bare_path() {
        let got = check_manifest("sub/Cargo.toml", "[dependencies\n", &wave(), None);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].check, "W02");
        assert_eq!(got[0].location, "sub/Cargo.toml");
        assert!(
            got[0].text.starts_with("unreadable manifest: "),
            "{}",
            got[0].text
        );
    }

    #[test]
    fn root_info_reads_the_declaration_and_the_workspace_version() {
        let info = |t: &str| root_info(t).expect("parses");
        assert_eq!(
            info(
                "[workspace.package]\nversion = \"0.2.1\"\n[workspace.metadata.rustyfarian]\nwave = \"2026-12\"\n"
            ),
            RootInfo {
                declared: Some("2026-12".into()),
                ws_version: Some("0.2.1".into())
            }
        );
        assert_eq!(
            info("[package.metadata.rustyfarian]\nwave = \"2026-11\"\n")
                .declared
                .as_deref(),
            Some("2026-11")
        );
        assert_eq!(
            info("[workspace.metadata.rustyfarian]\nwave = \"\"\n").declared,
            None
        );
        assert_eq!(info("[package]\nname = \"x\"\n"), RootInfo::default());
        assert!(root_info("[oops\n").is_err());
    }
}

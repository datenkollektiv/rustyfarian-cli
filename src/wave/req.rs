//! Requirements: `semver` decides what parses, the prototype's rules compare (ADR-012 decision 2).
//!
//! Only a single caret (`"0.9"`, `"^0.9.1"`) or exact (`"=1.2.2"`) comparator is a wave
//! requirement; `~`, `>=`, `*`, wildcards and comma lists are rejected.

use semver::{Comparator, Op, Version, VersionReq};

/// A caret or exact requirement, as the fields of its one comparator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Req {
    pub exact: bool,
    parts: [Option<u64>; 3],
    /// Pre-release identifiers without the leading `-`; empty when there are none.
    pre: String,
}

/// `None` when `text` is not a single caret or exact requirement that Cargo accepts.
pub fn parse_req(text: &str) -> Option<Req> {
    let req = VersionReq::parse(text).ok()?;
    let [
        Comparator {
            op,
            major,
            minor,
            patch,
            pre,
        },
    ] = req.comparators.as_slice()
    else {
        return None;
    };
    // `Op` is non_exhaustive: anything but these two is refused.
    let exact = match op {
        // `=1.2` is any 1.2.x to Cargo, so it is no pin: an exact requirement is a full version.
        Op::Exact if minor.is_none() || patch.is_none() => return None,
        Op::Exact => true,
        Op::Caret => false,
        _ => return None,
    };
    Some(Req {
        exact,
        parts: [Some(*major), *minor, *patch],
        pre: pre.as_str().to_string(),
    })
}

/// True for `=1` and `=1.2`: it parses, but is not a pin (see `parse_req`).
pub fn is_partial_exact(text: &str) -> bool {
    VersionReq::parse(text).is_ok_and(|r| {
        matches!(
            r.comparators.as_slice(),
            [c] if c.op == Op::Exact && (c.minor.is_none() || c.patch.is_none())
        )
    })
}

impl Req {
    /// A locked version as a requirement with the given exactness; build metadata is dropped.
    pub fn from_version(v: &Version, exact: bool) -> Req {
        Req {
            exact,
            parts: [Some(v.major), Some(v.minor), Some(v.patch)],
            pre: v.pre.as_str().to_string(),
        }
    }

    /// The lowest version the requirement names: missing parts count as 0.
    fn floor(&self) -> [u64; 3] {
        [
            self.parts[0].unwrap_or(0),
            self.parts[1].unwrap_or(0),
            self.parts[2].unwrap_or(0),
        ]
    }

    /// The semver-compatible line: `1.x` is `[1]`, `0.9.x` is `[0, 9]`, `0.0.3` is `[0, 0, 3]`.
    fn line(&self) -> Vec<u64> {
        let (major, minor, patch) = (self.parts[0].unwrap_or(0), self.parts[1], self.parts[2]);
        if major != 0 {
            return vec![major];
        }
        match (minor, patch) {
            (None, _) => vec![0],
            (Some(m), _) if m != 0 => vec![0, m],
            (Some(_), None) => vec![0, 0],
            (Some(_), Some(p)) => vec![0, 0, p],
        }
    }

    /// The wave's own spelling of the requirement: no `^`, `=` only for exact, pre-release kept.
    pub fn show(&self) -> String {
        let nums: Vec<String> = self.parts.iter().flatten().map(u64::to_string).collect();
        let mut text = nums.join(".");
        if !self.pre.is_empty() {
            text.push('-');
            text.push_str(&self.pre);
        }
        if self.exact {
            text.insert(0, '=');
        }
        text
    }
}

/// True when `own` sits in the semver line of `wave` and is at least its minimum.
/// Pre-release is ignored, as in the prototype.
pub fn version_in_line(own: &Version, wave: &Req) -> bool {
    in_line(&[own.major, own.minor, own.patch], wave)
}

fn in_line(floor: &[u64; 3], wave: &Req) -> bool {
    let line = wave.line();
    floor[..line.len()] == line[..] && *floor >= wave.floor()
}

/// `None` when the repo requirement agrees with the wave, else the reason.
pub fn compare(wave: &Req, repo: &Req) -> Option<&'static str> {
    if wave.exact {
        if !repo.exact || repo.floor() != wave.floor() || repo.pre != wave.pre {
            return Some("the wave pins it exactly");
        }
        return None;
    }
    if !repo.pre.is_empty() && wave.pre.is_empty() {
        return Some("pre-release outside the wave");
    }
    let (rf, line) = (repo.floor(), wave.line());
    if rf[..line.len()] != line[..] {
        return Some("another semver line");
    }
    if rf < wave.floor() {
        return Some("minimum below the wave's");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(text: &str) -> Req {
        parse_req(text).unwrap_or_else(|| panic!("{text} parses"))
    }

    /// Expected values come from the prototype's own `compare` (run on this table in Python).
    #[test]
    fn compare_matches_the_prototype() {
        let cases: &[(&str, &str, Option<&str>)] = &[
            ("0.33.5", "0.33", Some("minimum below the wave's")),
            ("0.33.5", "0.33.7", None),
            ("0.33.5", "0.33.5", None),
            ("0.33.5", "0.9", Some("another semver line")),
            ("0.33.5", "0.9.0", Some("another semver line")),
            ("0.33.5", "^0.9.1", Some("another semver line")),
            ("0.33.5", "0.10", Some("another semver line")),
            ("0.33.5", "0.8", Some("another semver line")),
            ("0.33.5", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("0.33.5", "=0.9.5", Some("another semver line")),
            ("0.33.5", "0.0.3", Some("another semver line")),
            ("0.33.5", "0.0.4", Some("another semver line")),
            ("0.33.5", "0.0", Some("another semver line")),
            ("0.33.5", "0", Some("another semver line")),
            ("0.33.5", "0.1", Some("another semver line")),
            ("0.33.5", "1", Some("another semver line")),
            ("0.33.5", "1.2.2", Some("another semver line")),
            ("0.33.5", "^1.2.2", Some("another semver line")),
            ("0.33.5", "=1.2.2", Some("another semver line")),
            ("0.33.5", "=1.2.3", Some("another semver line")),
            ("0.33.5", "1.3", Some("another semver line")),
            ("0.33.5", "2", Some("another semver line")),
            (
                "0.33.5",
                "=1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "0.33.5",
                "1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("0.33.5", "1.0.0", Some("another semver line")),
            (
                "0.33.5",
                "1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "0.33.5",
                "=1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("0.33.5", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("0.9", "0.33", Some("another semver line")),
            ("0.9", "0.33.7", Some("another semver line")),
            ("0.9", "0.33.5", Some("another semver line")),
            ("0.9", "0.9", None),
            ("0.9", "0.9.0", None),
            ("0.9", "^0.9.1", None),
            ("0.9", "0.10", Some("another semver line")),
            ("0.9", "0.8", Some("another semver line")),
            ("0.9", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("0.9", "=0.9.5", None),
            ("0.9", "0.0.3", Some("another semver line")),
            ("0.9", "0.0.4", Some("another semver line")),
            ("0.9", "0.0", Some("another semver line")),
            ("0.9", "0", Some("another semver line")),
            ("0.9", "0.1", Some("another semver line")),
            ("0.9", "1", Some("another semver line")),
            ("0.9", "1.2.2", Some("another semver line")),
            ("0.9", "^1.2.2", Some("another semver line")),
            ("0.9", "=1.2.2", Some("another semver line")),
            ("0.9", "=1.2.3", Some("another semver line")),
            ("0.9", "1.3", Some("another semver line")),
            ("0.9", "2", Some("another semver line")),
            ("0.9", "=1.0.0-beta.1", Some("pre-release outside the wave")),
            ("0.9", "1.0.0-beta.2", Some("pre-release outside the wave")),
            ("0.9", "1.0.0", Some("another semver line")),
            ("0.9", "1.0.0-beta.1", Some("pre-release outside the wave")),
            ("0.9", "=1.0.0-beta.2", Some("pre-release outside the wave")),
            ("0.9", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("0.9.1", "0.33", Some("another semver line")),
            ("0.9.1", "0.33.7", Some("another semver line")),
            ("0.9.1", "0.33.5", Some("another semver line")),
            ("0.9.1", "0.9", Some("minimum below the wave's")),
            ("0.9.1", "0.9.0", Some("minimum below the wave's")),
            ("0.9.1", "^0.9.1", None),
            ("0.9.1", "0.10", Some("another semver line")),
            ("0.9.1", "0.8", Some("another semver line")),
            ("0.9.1", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("0.9.1", "=0.9.5", None),
            ("0.9.1", "0.0.3", Some("another semver line")),
            ("0.9.1", "0.0.4", Some("another semver line")),
            ("0.9.1", "0.0", Some("another semver line")),
            ("0.9.1", "0", Some("another semver line")),
            ("0.9.1", "0.1", Some("another semver line")),
            ("0.9.1", "1", Some("another semver line")),
            ("0.9.1", "1.2.2", Some("another semver line")),
            ("0.9.1", "^1.2.2", Some("another semver line")),
            ("0.9.1", "=1.2.2", Some("another semver line")),
            ("0.9.1", "=1.2.3", Some("another semver line")),
            ("0.9.1", "1.3", Some("another semver line")),
            ("0.9.1", "2", Some("another semver line")),
            (
                "0.9.1",
                "=1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "0.9.1",
                "1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("0.9.1", "1.0.0", Some("another semver line")),
            (
                "0.9.1",
                "1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "0.9.1",
                "=1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("0.9.1", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("0.0.3", "0.33", Some("another semver line")),
            ("0.0.3", "0.33.7", Some("another semver line")),
            ("0.0.3", "0.33.5", Some("another semver line")),
            ("0.0.3", "0.9", Some("another semver line")),
            ("0.0.3", "0.9.0", Some("another semver line")),
            ("0.0.3", "^0.9.1", Some("another semver line")),
            ("0.0.3", "0.10", Some("another semver line")),
            ("0.0.3", "0.8", Some("another semver line")),
            ("0.0.3", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("0.0.3", "=0.9.5", Some("another semver line")),
            ("0.0.3", "0.0.3", None),
            ("0.0.3", "0.0.4", Some("another semver line")),
            ("0.0.3", "0.0", Some("another semver line")),
            ("0.0.3", "0", Some("another semver line")),
            ("0.0.3", "0.1", Some("another semver line")),
            ("0.0.3", "1", Some("another semver line")),
            ("0.0.3", "1.2.2", Some("another semver line")),
            ("0.0.3", "^1.2.2", Some("another semver line")),
            ("0.0.3", "=1.2.2", Some("another semver line")),
            ("0.0.3", "=1.2.3", Some("another semver line")),
            ("0.0.3", "1.3", Some("another semver line")),
            ("0.0.3", "2", Some("another semver line")),
            (
                "0.0.3",
                "=1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "0.0.3",
                "1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("0.0.3", "1.0.0", Some("another semver line")),
            (
                "0.0.3",
                "1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "0.0.3",
                "=1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("0.0.3", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("0", "0.33", None),
            ("0", "0.33.7", None),
            ("0", "0.33.5", None),
            ("0", "0.9", None),
            ("0", "0.9.0", None),
            ("0", "^0.9.1", None),
            ("0", "0.10", None),
            ("0", "0.8", None),
            ("0", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("0", "=0.9.5", None),
            ("0", "0.0.3", None),
            ("0", "0.0.4", None),
            ("0", "0.0", None),
            ("0", "0", None),
            ("0", "0.1", None),
            ("0", "1", Some("another semver line")),
            ("0", "1.2.2", Some("another semver line")),
            ("0", "^1.2.2", Some("another semver line")),
            ("0", "=1.2.2", Some("another semver line")),
            ("0", "=1.2.3", Some("another semver line")),
            ("0", "1.3", Some("another semver line")),
            ("0", "2", Some("another semver line")),
            ("0", "=1.0.0-beta.1", Some("pre-release outside the wave")),
            ("0", "1.0.0-beta.2", Some("pre-release outside the wave")),
            ("0", "1.0.0", Some("another semver line")),
            ("0", "1.0.0-beta.1", Some("pre-release outside the wave")),
            ("0", "=1.0.0-beta.2", Some("pre-release outside the wave")),
            ("0", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("0.0", "0.33", Some("another semver line")),
            ("0.0", "0.33.7", Some("another semver line")),
            ("0.0", "0.33.5", Some("another semver line")),
            ("0.0", "0.9", Some("another semver line")),
            ("0.0", "0.9.0", Some("another semver line")),
            ("0.0", "^0.9.1", Some("another semver line")),
            ("0.0", "0.10", Some("another semver line")),
            ("0.0", "0.8", Some("another semver line")),
            ("0.0", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("0.0", "=0.9.5", Some("another semver line")),
            ("0.0", "0.0.3", None),
            ("0.0", "0.0.4", None),
            ("0.0", "0.0", None),
            ("0.0", "0", None),
            ("0.0", "0.1", Some("another semver line")),
            ("0.0", "1", Some("another semver line")),
            ("0.0", "1.2.2", Some("another semver line")),
            ("0.0", "^1.2.2", Some("another semver line")),
            ("0.0", "=1.2.2", Some("another semver line")),
            ("0.0", "=1.2.3", Some("another semver line")),
            ("0.0", "1.3", Some("another semver line")),
            ("0.0", "2", Some("another semver line")),
            ("0.0", "=1.0.0-beta.1", Some("pre-release outside the wave")),
            ("0.0", "1.0.0-beta.2", Some("pre-release outside the wave")),
            ("0.0", "1.0.0", Some("another semver line")),
            ("0.0", "1.0.0-beta.1", Some("pre-release outside the wave")),
            ("0.0", "=1.0.0-beta.2", Some("pre-release outside the wave")),
            ("0.0", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("1.2", "0.33", Some("another semver line")),
            ("1.2", "0.33.7", Some("another semver line")),
            ("1.2", "0.33.5", Some("another semver line")),
            ("1.2", "0.9", Some("another semver line")),
            ("1.2", "0.9.0", Some("another semver line")),
            ("1.2", "^0.9.1", Some("another semver line")),
            ("1.2", "0.10", Some("another semver line")),
            ("1.2", "0.8", Some("another semver line")),
            ("1.2", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("1.2", "=0.9.5", Some("another semver line")),
            ("1.2", "0.0.3", Some("another semver line")),
            ("1.2", "0.0.4", Some("another semver line")),
            ("1.2", "0.0", Some("another semver line")),
            ("1.2", "0", Some("another semver line")),
            ("1.2", "0.1", Some("another semver line")),
            ("1.2", "1", Some("minimum below the wave's")),
            ("1.2", "1.2.2", None),
            ("1.2", "^1.2.2", None),
            ("1.2", "=1.2.2", None),
            ("1.2", "=1.2.3", None),
            ("1.2", "1.3", None),
            ("1.2", "2", Some("another semver line")),
            ("1.2", "=1.0.0-beta.1", Some("pre-release outside the wave")),
            ("1.2", "1.0.0-beta.2", Some("pre-release outside the wave")),
            ("1.2", "1.0.0", Some("minimum below the wave's")),
            ("1.2", "1.0.0-beta.1", Some("pre-release outside the wave")),
            ("1.2", "=1.0.0-beta.2", Some("pre-release outside the wave")),
            ("1.2", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("1.2.3", "0.33", Some("another semver line")),
            ("1.2.3", "0.33.7", Some("another semver line")),
            ("1.2.3", "0.33.5", Some("another semver line")),
            ("1.2.3", "0.9", Some("another semver line")),
            ("1.2.3", "0.9.0", Some("another semver line")),
            ("1.2.3", "^0.9.1", Some("another semver line")),
            ("1.2.3", "0.10", Some("another semver line")),
            ("1.2.3", "0.8", Some("another semver line")),
            ("1.2.3", "0.9.0-rc.1", Some("pre-release outside the wave")),
            ("1.2.3", "=0.9.5", Some("another semver line")),
            ("1.2.3", "0.0.3", Some("another semver line")),
            ("1.2.3", "0.0.4", Some("another semver line")),
            ("1.2.3", "0.0", Some("another semver line")),
            ("1.2.3", "0", Some("another semver line")),
            ("1.2.3", "0.1", Some("another semver line")),
            ("1.2.3", "1", Some("minimum below the wave's")),
            ("1.2.3", "1.2.2", Some("minimum below the wave's")),
            ("1.2.3", "^1.2.2", Some("minimum below the wave's")),
            ("1.2.3", "=1.2.2", Some("minimum below the wave's")),
            ("1.2.3", "=1.2.3", None),
            ("1.2.3", "1.3", None),
            ("1.2.3", "2", Some("another semver line")),
            (
                "1.2.3",
                "=1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "1.2.3",
                "1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("1.2.3", "1.0.0", Some("minimum below the wave's")),
            (
                "1.2.3",
                "1.0.0-beta.1",
                Some("pre-release outside the wave"),
            ),
            (
                "1.2.3",
                "=1.0.0-beta.2",
                Some("pre-release outside the wave"),
            ),
            ("1.2.3", "1.2.3-rc.1", Some("pre-release outside the wave")),
            ("=1.2.2", "0.33", Some("the wave pins it exactly")),
            ("=1.2.2", "0.33.7", Some("the wave pins it exactly")),
            ("=1.2.2", "0.33.5", Some("the wave pins it exactly")),
            ("=1.2.2", "0.9", Some("the wave pins it exactly")),
            ("=1.2.2", "0.9.0", Some("the wave pins it exactly")),
            ("=1.2.2", "^0.9.1", Some("the wave pins it exactly")),
            ("=1.2.2", "0.10", Some("the wave pins it exactly")),
            ("=1.2.2", "0.8", Some("the wave pins it exactly")),
            ("=1.2.2", "0.9.0-rc.1", Some("the wave pins it exactly")),
            ("=1.2.2", "=0.9.5", Some("the wave pins it exactly")),
            ("=1.2.2", "0.0.3", Some("the wave pins it exactly")),
            ("=1.2.2", "0.0.4", Some("the wave pins it exactly")),
            ("=1.2.2", "0.0", Some("the wave pins it exactly")),
            ("=1.2.2", "0", Some("the wave pins it exactly")),
            ("=1.2.2", "0.1", Some("the wave pins it exactly")),
            ("=1.2.2", "1", Some("the wave pins it exactly")),
            ("=1.2.2", "1.2.2", Some("the wave pins it exactly")),
            ("=1.2.2", "^1.2.2", Some("the wave pins it exactly")),
            ("=1.2.2", "=1.2.2", None),
            ("=1.2.2", "=1.2.3", Some("the wave pins it exactly")),
            ("=1.2.2", "1.3", Some("the wave pins it exactly")),
            ("=1.2.2", "2", Some("the wave pins it exactly")),
            ("=1.2.2", "=1.0.0-beta.1", Some("the wave pins it exactly")),
            ("=1.2.2", "1.0.0-beta.2", Some("the wave pins it exactly")),
            ("=1.2.2", "1.0.0", Some("the wave pins it exactly")),
            ("=1.2.2", "1.0.0-beta.1", Some("the wave pins it exactly")),
            ("=1.2.2", "=1.0.0-beta.2", Some("the wave pins it exactly")),
            ("=1.2.2", "1.2.3-rc.1", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.33", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.33.7", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.33.5", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.9", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.9.0", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "^0.9.1", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.10", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.8", Some("the wave pins it exactly")),
            (
                "=1.0.0-beta.1",
                "0.9.0-rc.1",
                Some("the wave pins it exactly"),
            ),
            ("=1.0.0-beta.1", "=0.9.5", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.0.3", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.0.4", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.0", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "0.1", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "1", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "1.2.2", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "^1.2.2", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "=1.2.2", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "=1.2.3", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "1.3", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "2", Some("the wave pins it exactly")),
            ("=1.0.0-beta.1", "=1.0.0-beta.1", None),
            (
                "=1.0.0-beta.1",
                "1.0.0-beta.2",
                Some("the wave pins it exactly"),
            ),
            ("=1.0.0-beta.1", "1.0.0", Some("the wave pins it exactly")),
            (
                "=1.0.0-beta.1",
                "1.0.0-beta.1",
                Some("the wave pins it exactly"),
            ),
            (
                "=1.0.0-beta.1",
                "=1.0.0-beta.2",
                Some("the wave pins it exactly"),
            ),
            (
                "=1.0.0-beta.1",
                "1.2.3-rc.1",
                Some("the wave pins it exactly"),
            ),
            ("1.0.0-beta.1", "0.33", Some("another semver line")),
            ("1.0.0-beta.1", "0.33.7", Some("another semver line")),
            ("1.0.0-beta.1", "0.33.5", Some("another semver line")),
            ("1.0.0-beta.1", "0.9", Some("another semver line")),
            ("1.0.0-beta.1", "0.9.0", Some("another semver line")),
            ("1.0.0-beta.1", "^0.9.1", Some("another semver line")),
            ("1.0.0-beta.1", "0.10", Some("another semver line")),
            ("1.0.0-beta.1", "0.8", Some("another semver line")),
            ("1.0.0-beta.1", "0.9.0-rc.1", Some("another semver line")),
            ("1.0.0-beta.1", "=0.9.5", Some("another semver line")),
            ("1.0.0-beta.1", "0.0.3", Some("another semver line")),
            ("1.0.0-beta.1", "0.0.4", Some("another semver line")),
            ("1.0.0-beta.1", "0.0", Some("another semver line")),
            ("1.0.0-beta.1", "0", Some("another semver line")),
            ("1.0.0-beta.1", "0.1", Some("another semver line")),
            ("1.0.0-beta.1", "1", None),
            ("1.0.0-beta.1", "1.2.2", None),
            ("1.0.0-beta.1", "^1.2.2", None),
            ("1.0.0-beta.1", "=1.2.2", None),
            ("1.0.0-beta.1", "=1.2.3", None),
            ("1.0.0-beta.1", "1.3", None),
            ("1.0.0-beta.1", "2", Some("another semver line")),
            ("1.0.0-beta.1", "=1.0.0-beta.1", None),
            ("1.0.0-beta.1", "1.0.0-beta.2", None),
            ("1.0.0-beta.1", "1.0.0", None),
            ("1.0.0-beta.1", "1.0.0-beta.1", None),
            ("1.0.0-beta.1", "=1.0.0-beta.2", None),
            ("1.0.0-beta.1", "1.2.3-rc.1", None),
        ];
        for (wave, repo, want) in cases {
            assert_eq!(compare(&req(wave), &req(repo)), *want, "{wave} vs {repo}");
        }
    }

    #[test]
    fn rejected_forms() {
        for bad in [
            "~1.2",
            ">=1",
            "*",
            "x",
            "1.x",
            "1.*",
            "1,2",
            "",
            ">=1.2, <2",
            "=",
            "^",
            "v1.2",
            "1.2.3.4",
            "01.2",
            "1.0-rc.1",
        ] {
            assert!(parse_req(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_partial_exact_requirement_is_recognised() {
        for partial in ["=1", "=1.2", "= 1.2", " =1 ", "=1.x"] {
            assert!(is_partial_exact(partial), "{partial}");
        }
        // `=1.x` is a wildcard to semver, `=1.2-rc.1` and `==1.2` do not parse, `1.x` is no `=`.
        for other in [
            "=1.2.2",
            "=1.0.0-beta.1",
            "1.2",
            "~1.2",
            ">=1",
            "",
            "=1.2-rc.1",
            "==1.2",
            "1.x",
        ] {
            assert!(!is_partial_exact(other), "{other:?}");
        }
    }

    #[test]
    fn accepted_forms_keep_their_fields() {
        for ok in [
            "0.9",
            "^0.9.1",
            "=1.2.2",
            "= 1.2.2",
            "^ 0.9",
            " 0.9 ",
            "0",
            "0.0",
            "0.0.3",
            "=1.0.0-beta.1",
            "0.9.1+x",
        ] {
            assert!(parse_req(ok).is_some(), "{ok:?}");
        }
        assert!(req("=1.2.2").exact);
        assert!(!req("^1.2.2").exact);
    }

    #[test]
    fn show_is_the_waves_spelling() {
        // From the prototype's `show`.
        for (text, shown) in [
            ("^0.9.1", "0.9.1"),
            ("0.9", "0.9"),
            ("=1.2.2", "=1.2.2"),
            ("= 1.2.2", "=1.2.2"),
            ("=1.0.0-beta.1", "=1.0.0-beta.1"),
            ("1.0.0-beta.1", "1.0.0-beta.1"),
            ("0", "0"),
        ] {
            assert_eq!(req(text).show(), shown, "{text}");
        }
    }

    #[test]
    fn lines_follow_cargo_caret() {
        for (text, line) in [
            ("1.2.3", vec![1]),
            ("0.9", vec![0, 9]),
            ("0.9.4", vec![0, 9]),
            ("0.0.3", vec![0, 0, 3]),
            ("0.0", vec![0, 0]),
            ("0", vec![0]),
        ] {
            assert_eq!(req(text).line(), line, "{text}");
        }
    }

    #[test]
    fn own_version_in_line_ignores_pre_release() {
        let v = |s: &str| Version::parse(s).expect("version");
        let wave = req("0.9");
        assert!(version_in_line(&v("0.9.0"), &wave));
        assert!(version_in_line(&v("0.9.7"), &wave));
        assert!(version_in_line(&v("0.9.1-rc.1"), &wave));
        assert!(!version_in_line(&v("0.10.0"), &wave));
        assert!(!version_in_line(&v("0.8.9"), &wave));
        assert!(!version_in_line(&v("1.0.0"), &wave));
        assert!(!version_in_line(&v("0.9.0"), &req("0.9.1")));
    }
}

//! Step patterns: find `(?P=name)` references and `(?P<name>` groups that are regex syntax,
//! substitute earlier captures, and compile the result.

use std::collections::{BTreeMap, BTreeSet};

use fancy_regex::Regex;

use super::ConfigError;
use super::value::py_repr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `(?P=name)`
    Ref,
    /// `(?P<name>`
    Group,
}

/// A reference or group found by `scan`; `start..end` are char positions in the pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Event {
    pub kind: Kind,
    pub name: String,
    pub start: usize,
    pub end: usize,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn starts_with(p: &[char], i: usize, lit: &str) -> bool {
    lit.chars()
        .enumerate()
        .all(|(k, c)| p.get(i + k) == Some(&c))
}

/// The end of the run of chars in `flags` starting at `i`.
fn run(p: &[char], mut i: usize, flags: &str) -> usize {
    while p.get(i).is_some_and(|c| flags.contains(*c)) {
        i += 1;
    }
    i
}

/// `(?:\(\?[aiLmsux]+\))+` at the start: the end of the leading flag run, `0` if none.
fn leading_flags(p: &[char]) -> usize {
    let mut i = 0;
    loop {
        if !starts_with(p, i, "(?") {
            return i;
        }
        let j = run(p, i + 2, "aiLmsux");
        if j == i + 2 || p.get(j) != Some(&')') {
            return i;
        }
        i = j + 1;
    }
}

/// `\(\?P=(\w+)\)` at `i`: the name and the end.
fn match_ref(p: &[char], i: usize) -> Option<(String, usize)> {
    named(p, i, "(?P=", ')')
}

/// `\(\?P<(\w+)>` at `i`: the name and the end.
fn match_group(p: &[char], i: usize) -> Option<(String, usize)> {
    named(p, i, "(?P<", '>')
}

fn named(p: &[char], i: usize, open: &str, close: char) -> Option<(String, usize)> {
    if !starts_with(p, i, open) {
        return None;
    }
    let from = i + open.chars().count();
    let mut j = from;
    while p.get(j).is_some_and(|c| is_word(*c)) {
        j += 1;
    }
    (j > from && p.get(j) == Some(&close)).then(|| (p[from..j].iter().collect(), j + 1))
}

/// `\(\?([aiLmsux]*)(?:-([imsx]+))?:` at `i`: the flags turned on, those turned off, the end.
fn match_scoped(p: &[char], i: usize) -> Option<(String, String, usize)> {
    if !starts_with(p, i, "(?") {
        return None;
    }
    let on_end = run(p, i + 2, "aiLmsux");
    let on: String = p[i + 2..on_end].iter().collect();
    let mut j = on_end;
    let mut off = String::new();
    if p.get(j) == Some(&'-') {
        let off_end = run(p, j + 1, "imsx");
        if off_end > j + 1 {
            off = p[j + 1..off_end].iter().collect();
            j = off_end;
        }
    }
    (p.get(j) == Some(&':')).then_some((on, off, j + 1))
}

fn find(p: &[char], from: usize, needle: char) -> Option<usize> {
    (from..p.len()).find(|&k| p[k] == needle)
}

/// Each `(?P=name)` ("ref") and `(?P<name>` ("group") that is regex syntax.
///
/// Skips escapes, character classes, `(?#...)` comments and, where verbose mode is on
/// (`x` in the leading global flag groups, or inside `(?x:...)` until `(?-x:...)`),
/// `#` comments: what looks like a reference there is literal text.
pub(crate) fn scan(pattern: &str) -> Vec<Event> {
    let p: Vec<char> = pattern.chars().collect();
    let n = p.len();
    let lead = leading_flags(&p);
    let mut verbose = p[..lead].contains(&'x');
    let mut outer: Vec<bool> = Vec::new(); // the verbose state to restore at each open group's `)`
    let mut events = Vec::new();
    let mut i = 0;
    while i < n {
        let c = p[i];
        if c == '\\' {
            i += 2;
        } else if c == '[' {
            i += 1;
            if p.get(i) == Some(&'^') {
                i += 1;
            }
            if p.get(i) == Some(&']') {
                i += 1; // a leading ] is a member, not the end
            }
            while i < n && p[i] != ']' {
                i += if p[i] == '\\' { 2 } else { 1 };
            }
            i += 1;
        } else if (c == '#' && verbose) || starts_with(&p, i, "(?#") {
            let end = find(&p, i, if c == '#' { '\n' } else { ')' });
            i = end.map_or(n, |e| e + 1);
        } else if let Some((name, end)) = match_ref(&p, i) {
            events.push(Event {
                kind: Kind::Ref,
                name,
                start: i,
                end,
            });
            i = end;
        } else if let Some((name, end)) = match_group(&p, i) {
            events.push(Event {
                kind: Kind::Group,
                name,
                start: i,
                end,
            });
            outer.push(verbose);
            i = end;
        } else if let Some((on, off, end)) = match_scoped(&p, i) {
            outer.push(verbose);
            verbose = (verbose || on.contains('x')) && !off.contains('x');
            i = end;
        } else if c == '(' {
            outer.push(verbose);
            i += 1;
        } else if c == ')' {
            if let Some(v) = outer.pop() {
                verbose = v;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    events
}

fn own_groups(events: &[Event]) -> BTreeSet<&str> {
    events
        .iter()
        .filter(|e| e.kind == Kind::Group)
        .map(|e| e.name.as_str())
        .collect()
}

/// Names `pattern` takes from earlier steps: `(?P=name)` with no `(?P<name>...)` of its own.
pub(crate) fn references(pattern: &str) -> BTreeSet<String> {
    let events = scan(pattern);
    let own = own_groups(&events);
    events
        .iter()
        .filter(|e| e.kind == Kind::Ref && !own.contains(e.name.as_str()))
        .map(|e| e.name.clone())
        .collect()
}

/// Python's `re.escape`.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `pattern` with each earlier-step reference replaced by its captured text, literally.
/// Own-group back-references stay in place.
pub(crate) fn resolve(pattern: &str, values: &BTreeMap<String, String>) -> String {
    let events = scan(pattern);
    let own = own_groups(&events);
    let p: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    for e in &events {
        if e.kind != Kind::Ref || own.contains(e.name.as_str()) {
            continue;
        }
        if let Some(value) = values.get(&e.name) {
            out.extend(&p[at..e.start]);
            out.push_str(&format!("(?:{})", escape(value)));
            at = e.end;
        }
    }
    out.extend(&p[at..]);
    out
}

/// Compile a resolved pattern.
pub(crate) fn compile(pattern: &str) -> Result<Regex, fancy_regex::Error> {
    Regex::new(pattern)
}

/// Group names of a compiled pattern.
pub(crate) fn group_names(re: &Regex, pattern: &str) -> BTreeSet<String> {
    let names: BTreeSet<String> = re.capture_names().flatten().map(str::to_owned).collect();
    if names.is_empty() {
        // Fallback to the scanner when the engine reports no names.
        return scan(pattern)
            .into_iter()
            .filter(|e| e.kind == Kind::Group)
            .map(|e| e.name)
            .collect();
    }
    names
}

/// `_pattern`: every reference must be one `known` captures, and the result must compile.
pub(crate) fn check_pattern(
    pattern: &str,
    key: &str,
    where_: &str,
    known: &BTreeSet<String>,
) -> Result<(), ConfigError> {
    if let Some(name) = references(pattern).difference(known).next() {
        return Err(ConfigError::new(format!(
            "{where_}: '{key}' refers to (?P={name}), which no earlier step's expect captures"
        )));
    }
    let resolved = resolve(pattern, &placeholders(known));
    compile(&resolved).map(drop).map_err(|e| {
        ConfigError::new(format!(
            "{where_}: invalid regex in '{key}' ({}): {e}",
            py_repr(&resolved)
        ))
    })
}

/// The dummy values the load-time check substitutes for earlier captures.
pub(crate) fn placeholders(known: &BTreeSet<String>) -> BTreeMap<String, String> {
    known.iter().map(|k| (k.clone(), "x".to_owned())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs(p: &str) -> Vec<String> {
        references(p).into_iter().collect()
    }

    #[test]
    fn own_back_reference_is_not_a_reference_and_stays_in_place() {
        assert!(refs(r"(?P<d>\d)-(?P=d)").is_empty());
        let values = BTreeMap::from([("pole".to_owned(), "a.b".to_owned())]);
        assert_eq!(
            resolve(r"(?P<d>\d)-(?P=d) (?P=pole)", &values),
            r"(?P<d>\d)-(?P=d) (?:a\.b)"
        );
    }

    #[test]
    fn syntax_inside_classes_escapes_and_comments_is_literal() {
        for p in [
            r"[(?P=pole)]+",
            r"\(?P=pole\)",
            "(?x) NORTH  # unlike (?P=pole)\n SOUTH",
            r"[\](?P=pole)x]",
            "(?#(?P=pole))",
        ] {
            assert!(refs(p).is_empty(), "{p}");
            assert_eq!(resolve(p, &BTreeMap::new()), p);
        }
        assert_eq!(refs(r"[(?P<pole>)] (?P=pole)"), ["pole"]);
    }

    #[test]
    fn scoped_verbose_flags_decide_what_is_a_comment() {
        assert!(refs("(?x:NORTH # unlike (?P=pole)\n)").is_empty());
        assert_eq!(refs("(?x)(?-x:# (?P=pole))"), ["pole"]);
        assert_eq!(refs("(?x:a)# (?P=pole)"), ["pole"]);
        assert!(refs("(?x:(?P<p>a)# (?P=pole)\n)").is_empty());
        assert!(refs("(?i)(?x) NORTH # unlike (?P=pole)\n").is_empty());
    }

    #[test]
    fn multibyte_after_a_backslash_and_a_trailing_backslash_do_not_panic() {
        assert!(refs("\\\u{e9}(?P=pole)").contains(&"pole".to_owned()));
        assert!(refs("abc\\").is_empty());
        assert!(refs("[\u{e9}\\").is_empty());
        assert!(refs("[").is_empty());
        assert!(refs("(?#never closed").is_empty());
        assert!(refs("(?x)# never closed (?P=pole)").is_empty());
    }

    #[test]
    fn unterminated_class_runs_off_the_end() {
        assert!(refs("[abc (?P=pole)").is_empty());
    }

    #[test]
    fn events_carry_char_positions() {
        let events = scan("\u{e9}(?P<a>x)(?P=a)");
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].start, events[0].end), (1, 7));
        assert_eq!(events[1].kind, Kind::Ref);
    }

    #[test]
    fn engine_accepts_the_python_constructs_consumers_use() {
        for p in [
            r"(?P<pin>\S+) -> (?P=pin)",
            r"dev=\d+\s+(?!(?P<p>SOUTH|NORTH))(?:SOUTH|NORTH)",
            r"(?<!double )click",
            r"(?i)ready",
        ] {
            assert!(compile(p).is_ok(), "{p}");
        }
    }

    #[test]
    fn group_names_come_from_the_compiled_pattern() {
        let re = compile(r"(?P<a>x)(?P<b>y)").expect("compiles");
        assert_eq!(
            group_names(&re, "").into_iter().collect::<Vec<_>>(),
            ["a", "b"]
        );
    }
}

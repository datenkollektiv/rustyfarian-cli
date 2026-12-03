//! Findings and their layout: the prototype's, byte for byte.

use std::io::{self, Write};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Fail,
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// Check ID, `W01` to `W13`.
    pub check: &'static str,
    pub level: Level,
    /// `path` or `path:line`.
    pub(super) location: String,
    pub(super) text: String,
}

/// Every control character (a line break included) as `?`, so a value read from a file cannot
/// end the finding's line and start one of its own, or forge a workflow command.
fn flat(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

impl Finding {
    /// The one place a finding is built, so file content is made safe here: location and text
    /// are one line each.
    pub fn fail(check: &'static str, location: impl AsRef<str>, text: impl AsRef<str>) -> Self {
        Self {
            check,
            level: Level::Fail,
            location: flat(location.as_ref()),
            text: flat(text.as_ref()),
        }
    }

    pub fn warn(check: &'static str, location: impl AsRef<str>, text: impl AsRef<str>) -> Self {
        Self {
            level: Level::Warn,
            ..Self::fail(check, location, text)
        }
    }

    /// A failure whose text is several lines on purpose (cargo's stderr, W13): the line breaks
    /// stay, every other control character is still `?`.
    pub fn fail_block(
        check: &'static str,
        location: impl AsRef<str>,
        text: impl AsRef<str>,
    ) -> Self {
        let text: Vec<String> = text.as_ref().split('\n').map(flat).collect();
        Self {
            text: text.join("\n"),
            ..Self::fail(check, location, "")
        }
    }
}

#[derive(Debug, Default)]
pub struct Report {
    findings: Vec<Finding>,
}

impl Report {
    pub fn extend(&mut self, findings: impl IntoIterator<Item = Finding>) {
        self.findings.extend(findings);
    }

    pub fn push(&mut self, finding: Finding) {
        self.findings.push(finding);
    }

    /// Number of findings that fail the check.
    pub fn failures(&self) -> usize {
        self.count(Level::Fail)
    }

    fn count(&self, level: Level) -> usize {
        self.findings.iter().filter(|f| f.level == level).count()
    }

    /// Title, one line per finding sorted by (ID, location) as plain strings with a stable sort,
    /// then the totals. With `annotate`, each finding is followed by a GitHub annotation.
    pub fn render(&self, title: &str, annotate: bool, out: &mut dyn Write) -> io::Result<()> {
        let mut sorted: Vec<&Finding> = self.findings.iter().collect();
        sorted.sort_by(|a, b| (a.check, &a.location).cmp(&(b.check, &b.location)));
        writeln!(out, "{}", flat(title))?;
        for f in sorted {
            let level = match f.level {
                Level::Fail => "fail",
                Level::Warn => "warn",
            };
            // Continuation lines (cargo's stderr in W13) sit under the finding, indented, so none
            // can start like a finding line or a workflow command.
            let text = f.text.replace('\n', "\n    ");
            writeln!(out, "  {} {level} {}: {text}", f.check, f.location)?;
            if annotate {
                writeln!(out, "{}", annotation(f))?;
            }
        }
        writeln!(
            out,
            "  {} failed, {} warnings",
            self.count(Level::Fail),
            self.count(Level::Warn)
        )?;
        out.flush()
    }
}

/// `::error file=P,line=N,title=wave W02::text`; no escaping, as in the prototype. A multi-line
/// text gives its first line.
fn annotation(f: &Finding) -> String {
    let kind = match f.level {
        Level::Fail => "error",
        Level::Warn => "warning",
    };
    let (path, line) = f.location.split_once(':').unwrap_or((&f.location, ""));
    let loc = if !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()) {
        format!("file={path},line={line}")
    } else {
        format!("file={path}")
    };
    // Only the first line: the plain lines above carry the rest.
    let first = f.text.lines().next().unwrap_or("");
    format!("::{kind} {loc},title=wave {}::{first}", f.check)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(report: &Report, annotate: bool) -> String {
        let mut out = Vec::new();
        report.render("title", annotate, &mut out).expect("render");
        String::from_utf8(out).expect("utf8")
    }

    #[test]
    fn sorted_by_id_then_location_as_strings_and_stable() {
        let mut r = Report::default();
        r.push(Finding::fail("W03", "b/Cargo.toml:9", "nine"));
        r.push(Finding::fail("W03", "b/Cargo.toml:10", "ten"));
        r.push(Finding::warn("W01", "Cargo.toml", "first"));
        r.push(Finding::fail("W03", "a/Cargo.toml:5", "same-1"));
        r.push(Finding::fail("W03", "a/Cargo.toml:5", "same-2"));
        assert_eq!(
            render(&r, false),
            "title\n  W01 warn Cargo.toml: first\n  W03 fail a/Cargo.toml:5: same-1\n\
             \x20 W03 fail a/Cargo.toml:5: same-2\n  W03 fail b/Cargo.toml:10: ten\n\
             \x20 W03 fail b/Cargo.toml:9: nine\n  4 failed, 1 warnings\n"
        );
        assert_eq!(r.failures(), 4);
    }

    #[test]
    fn control_characters_in_file_content_cannot_start_a_line() {
        let mut r = Report::default();
        r.push(Finding::fail(
            "W02",
            "a\nb/Cargo.toml:3",
            "x = \"1\n::stop-commands::y\r\t\u{1b}[2J\"",
        ));
        r.push(Finding::fail_block(
            "W13",
            "wave-canary",
            "boom:\nline two\r\nline\u{7}three",
        ));
        let out = render(&r, true);
        assert_eq!(
            out,
            "title\n\
             \x20 W02 fail a?b/Cargo.toml:3: x = \"1?::stop-commands::y???[2J\"\n\
             ::error file=a?b/Cargo.toml,line=3,title=wave W02::x = \"1?::stop-commands::y???[2J\"\n\
             \x20 W13 fail wave-canary: boom:\n    line two?\n    line?three\n\
             ::error file=wave-canary,title=wave W13::boom:\n\
             \x20 2 failed, 0 warnings\n"
        );
    }

    #[test]
    fn an_empty_report_is_the_title_and_the_totals() {
        assert_eq!(
            render(&Report::default(), false),
            "title\n  0 failed, 0 warnings\n"
        );
    }

    #[test]
    fn annotations_follow_each_finding_and_split_at_the_first_colon() {
        let mut r = Report::default();
        r.push(Finding::fail("W02", "crates/x/Cargo.toml:7", "bad"));
        r.push(Finding::warn("W01", "Cargo.toml", "careful"));
        r.push(Finding::fail("W09", "a:b", "odd"));
        assert_eq!(
            render(&r, true),
            "title\n\
             \x20 W01 warn Cargo.toml: careful\n::warning file=Cargo.toml,title=wave W01::careful\n\
             \x20 W02 fail crates/x/Cargo.toml:7: bad\n\
             ::error file=crates/x/Cargo.toml,line=7,title=wave W02::bad\n\
             \x20 W09 fail a:b: odd\n::error file=a,title=wave W09::odd\n\
             \x20 2 failed, 1 warnings\n"
        );
    }
}

//! `_parse_step`: one `[[step]]` table.

use std::collections::BTreeSet;

use toml::Value;

use super::format::{check_fields, command};
use super::pattern::check_pattern;
use super::value::{boolean, is_blank, number, py_list_repr, str_tuple, text};
use super::{ConfigError, PROBE_FIELDS, Step, set};

const KNOWN: [&str; 15] = [
    "say",
    "expect",
    "reject",
    "timeout",
    "duration",
    "settle",
    "confirm",
    "optional",
    "arm",
    "attended",
    "reset",
    "probe",
    "run",
    "run_timeout",
    "serial_reject",
];

fn fail<T>(msg: String) -> Result<T, ConfigError> {
    Err(ConfigError::new(msg))
}

/// One `[[step]]`; `captures` are the group names earlier steps' `expect` patterns capture.
///
/// The checks run in Python's order, so the first error is the same one the Python client names.
pub(crate) fn parse_step(
    raw: &Value,
    where_: &str,
    captures: &BTreeSet<String>,
) -> Result<Step, ConfigError> {
    let Value::Table(raw) = raw else {
        return fail(format!("{where_}: must be a table"));
    };
    let mut unknown: Vec<&String> = raw
        .keys()
        .filter(|k| !KNOWN.contains(&k.as_str()))
        .collect();
    unknown.sort();
    if !unknown.is_empty() {
        return fail(format!("{where_}: unknown keys {}", py_list_repr(&unknown)));
    }
    let Some(say) = text(raw, "say", where_)? else {
        return fail(format!("{where_}: missing 'say'"));
    };
    let mut expect = Vec::new();
    if let Some(v) = raw.get("expect") {
        expect = str_tuple(v, &format!("{where_}: expect"))?;
        if expect.is_empty() || expect.iter().any(|p| is_blank(p)) {
            return fail(format!("{where_}: 'expect' must hold non-empty patterns"));
        }
        for p in &expect {
            check_pattern(p, "expect", where_, captures)?;
        }
    }
    let reject = text(raw, "reject", where_)?;
    if let Some(r) = &reject {
        check_pattern(r, "reject", where_, captures)?;
    }
    let timeout = number(raw, "timeout", Some(30.0), where_)?.unwrap_or(30.0);
    let duration = number(raw, "duration", None, where_)?;
    let settle = number(raw, "settle", Some(0.0), where_)?.unwrap_or(0.0);
    if timeout <= 0.0 {
        return fail(format!("{where_}: 'timeout' must be > 0"));
    }
    if duration.is_some_and(|d| d <= 0.0) {
        return fail(format!("{where_}: 'duration' must be > 0"));
    }
    if settle < 0.0 {
        return fail(format!("{where_}: 'settle' must be >= 0"));
    }
    let confirm = text(raw, "confirm", where_)?;
    let mut allowed = set(&PROBE_FIELDS);
    allowed.extend(captures.iter().cloned());
    check_fields(&say, &format!("{where_}: say"), &allowed)?;
    if let Some(c) = &confirm {
        check_fields(c, &format!("{where_}: confirm"), &allowed)?;
    }
    let kinds = ["expect", "duration", "confirm"]
        .iter()
        .filter(|k| raw.contains_key(**k))
        .count();
    if kinds != 1 {
        return fail(format!(
            "{where_}: needs exactly one of 'expect', 'duration' or 'confirm'"
        ));
    }
    let attended = boolean(raw, "attended", false, where_)?;
    let reset = boolean(raw, "reset", false, where_)?;
    let mut probe = Vec::new();
    if let Some(v) = raw.get("probe") {
        probe = command(v, &format!("{where_}: probe"), &allowed)?;
        for (name, used) in [("confirm", confirm.is_some()), ("reset", reset)] {
            if used {
                return fail(format!(
                    "{where_}: 'probe' cannot be combined with '{name}'"
                ));
            }
        }
    }
    let serial_reject = text(raw, "serial_reject", where_)?;
    if let Some(s) = &serial_reject {
        if probe.is_empty() {
            return fail(format!("{where_}: 'serial_reject' needs 'probe'"));
        }
        check_pattern(s, "serial_reject", where_, captures)?;
    }
    let mut run = Vec::new();
    if let Some(v) = raw.get("run") {
        if confirm.is_some() {
            return fail(format!("{where_}: 'run' cannot be combined with 'confirm'"));
        }
        run = command(v, &format!("{where_}: run"), &allowed)?;
    }
    let run_timeout = number(raw, "run_timeout", Some(30.0), where_)?.unwrap_or(30.0);
    if raw.contains_key("run_timeout") {
        if run.is_empty() {
            return fail(format!("{where_}: 'run_timeout' needs 'run'"));
        }
        if run_timeout <= 0.0 {
            return fail(format!("{where_}: 'run_timeout' must be > 0"));
        }
    }
    let optional = boolean(raw, "optional", false, where_)?;
    let arm = boolean(raw, "arm", true, where_)?;
    Ok(Step {
        say,
        expect,
        reject,
        timeout,
        duration,
        settle,
        confirm,
        optional,
        arm,
        attended,
        reset,
        probe,
        run,
        run_timeout,
        serial_reject,
    })
}

//! `_parse_step`: one `[[step]]` table.

use std::collections::BTreeSet;

use toml::{Table, Value};

use super::format::{check_fields, command};
use super::pattern::check_pattern;
use super::value::{boolean, is_blank, number, py_list_repr, str_tuple, text};
use super::{ConfigError, CurrentBounds, DataSwitch, PROBE_FIELDS, Power, Step, set};

const KNOWN: [&str; 19] = [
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
    "power",
    "power_off_s",
    "data",
    "current",
];

/// Below this the SmartUSBHub reads 0 mA.
const HUB_FLOOR_MA: f64 = 30.0;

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
    let (power, power_off_s, data) = hub_keys(raw, where_)?;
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
    let current = current_keys(raw, where_)?;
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
        power,
        power_off_s,
        data,
        current,
    })
}

/// Python truthiness of a TOML value, for the one place `_hub_keys` tests `raw[other]` bare.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Boolean(b) => *b,
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Table(t) => !t.is_empty(),
        Value::Datetime(_) => true,
    }
}

/// `_hub_keys`: `power`, `power_off_s` and `data`, checked against each other.
fn hub_keys(
    raw: &Table,
    where_: &str,
) -> Result<(Option<Power>, f64, Option<DataSwitch>), ConfigError> {
    let power = match raw.get("power") {
        None => None,
        Some(Value::String(s)) if s == "cycle" => Some(Power::Cycle),
        Some(Value::String(s)) if s == "off" => Some(Power::Off),
        Some(Value::String(s)) if s == "on" => Some(Power::On),
        Some(_) => {
            return fail(format!(
                "{where_}: 'power' must be one of \"cycle\", \"off\", \"on\""
            ));
        }
    };
    let data = match raw.get("data") {
        None => None,
        Some(Value::String(s)) if s == "off" => Some(DataSwitch::Off),
        Some(Value::String(s)) if s == "on" => Some(DataSwitch::On),
        Some(_) => {
            return fail(format!("{where_}: 'data' must be one of \"off\", \"on\""));
        }
    };
    if power.is_some() && matches!(raw.get("reset"), Some(Value::Boolean(true))) {
        return fail(format!("{where_}: 'power' cannot be combined with 'reset'"));
    }
    if power.is_some() && data.is_some() {
        return fail(format!("{where_}: 'power' cannot be combined with 'data'"));
    }
    if raw.contains_key("power_off_s") && power != Some(Power::Cycle) {
        return fail(format!("{where_}: 'power_off_s' needs power = \"cycle\""));
    }
    let off_s = number(raw, "power_off_s", Some(2.0), where_)?.unwrap_or(2.0);
    if off_s <= 0.0 {
        return fail(format!("{where_}: 'power_off_s' must be > 0"));
    }
    if power == Some(Power::Off) || data == Some(DataSwitch::Off) {
        let key = if power == Some(Power::Off) {
            "power"
        } else {
            "data"
        };
        if !raw.contains_key("duration") {
            return fail(format!("{where_}: '{key} = \"off\"' needs 'duration'"));
        }
        for other in [
            "expect",
            "confirm",
            "reset",
            "probe",
            "run",
            "reject",
            "settle",
            "serial_reject",
        ] {
            // `reset = false` is no reset: only a truthy value conflicts
            let conflicts = raw
                .get(other)
                .is_some_and(|v| other != "reset" || truthy(v));
            if conflicts {
                return fail(format!(
                    "{where_}: '{key} = \"off\"' cannot be combined with '{other}'"
                ));
            }
        }
    }
    Ok((power, off_s, data))
}

/// `_current_keys`: the `current` table of a step; `None` when the step has none.
fn current_keys(raw: &Table, where_: &str) -> Result<Option<CurrentBounds>, ConfigError> {
    let Some(value) = raw.get("current") else {
        return Ok(None);
    };
    let here = format!("{where_}: current");
    let Value::Table(table) = value else {
        return fail(format!("{here} must be a table, e.g. {{ min_ma = 60 }}"));
    };
    if table.is_empty() {
        return fail(format!(
            "{here} must set at least one of min_ma, max_ma, peak_ma"
        ));
    }
    let mut bad: Vec<&String> = table
        .keys()
        .filter(|k| !["min_ma", "max_ma", "peak_ma"].contains(&k.as_str()))
        .collect();
    bad.sort();
    if !bad.is_empty() {
        return fail(format!(
            "{here} has unknown keys {}; allowed: min_ma, max_ma, peak_ma",
            py_list_repr(&bad)
        ));
    }
    if !raw.contains_key("duration") {
        return fail(format!(
            "{here} needs 'duration': the current is judged over a watch window"
        ));
    }
    let bound = |key: &str| -> Result<Option<f64>, ConfigError> {
        let value = number(table, key, None, &format!("{here}.{key}"))?;
        if value.is_some_and(|v| v <= 0.0) {
            return fail(format!("{here}.{key} must be > 0"));
        }
        Ok(value)
    };
    let low = bound("min_ma")?;
    let high = bound("max_ma")?;
    let peak = bound("peak_ma")?;
    if low.is_some_and(|l| l < HUB_FLOOR_MA) {
        return fail(format!(
            "{here}.min_ma must be >= {HUB_FLOOR_MA}: the hub reads 0 below {HUB_FLOOR_MA} mA"
        ));
    }
    if let (Some(l), Some(h)) = (low, high)
        && l > h
    {
        return fail(format!("{here}: min_ma must not exceed max_ma"));
    }
    if let (Some(h), Some(p)) = (high, peak)
        && h > p
    {
        return fail(format!(
            "{here}: max_ma must not exceed peak_ma: a mean cannot pass max_ma and still reach peak_ma, so the peak bound could never trigger"
        ));
    }
    if let (Some(l), Some(p)) = (low, peak)
        && l > p
    {
        return fail(format!("{here}: min_ma must not exceed peak_ma"));
    }
    Ok(Some(CurrentBounds {
        min_ma: low,
        max_ma: high,
        peak_ma: peak,
    }))
}

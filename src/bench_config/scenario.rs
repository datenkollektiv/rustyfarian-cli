//! One `bench/<board>/<check>.toml`: examples, shared steps, setup and teardown hooks.

use std::collections::BTreeSet;
use std::path::Path;

use toml::{Table, Value};

use super::format::{command, parse};
use super::pattern::{compile, group_names, placeholders, resolve};
use super::step::parse_step;
use super::value::{number, py_repr};
use super::{
    Board, ConfigError, DataSwitch, PROBE_FIELDS, Power, ResetMode, Scenario, Step, read_toml, set,
};

/// A scenario's `setup` or `teardown`: a list of argv lists; empty when absent.
fn commands(
    raw: &Table,
    name: &str,
    where_: &str,
    allowed: &BTreeSet<String>,
) -> Result<Vec<Vec<String>>, ConfigError> {
    let Some(value) = raw.get(name) else {
        return Ok(Vec::new());
    };
    let Value::Array(items) = value else {
        return Err(ConfigError::new(format!(
            "{where_}: '{name}' must be a list of argv lists, e.g. [[\"just\", \"up\"]]"
        )));
    };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| command(item, &format!("{where_}: {name}[{i}]"), allowed))
        .collect()
}

fn examples(value: &Value, where_: &str) -> Result<Vec<String>, ConfigError> {
    let items: Option<Vec<String>> = match value {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(a) => a.iter().map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => None,
    };
    match items {
        Some(items)
            if !items.is_empty()
                && items
                    .iter()
                    .all(|v| !v.is_empty() && !v.contains('/') && !v.contains("..")) =>
        {
            Ok(items)
        }
        _ => Err(ConfigError::new(format!(
            "{where_}: 'examples' must be a non-empty list of names without '/' or '..'"
        ))),
    }
}

/// Whether a command's parts use the field `{port}`; `{{` escapes are not fields.
fn uses_port<'a>(parts: impl Iterator<Item = &'a String>) -> bool {
    // the text was validated when the step loaded, so a parse error cannot occur here
    parts
        .filter_map(|p| parse(p).ok())
        .flatten()
        .any(|piece| piece.field.is_some_and(|f| f.name == "port"))
}

/// `_check_outage`: an `expect` step may not run while the board is powered or data-cut off.
///
/// Judged for every mode's selected steps, so `--unattended` cannot drop an "on" partner.
fn check_outage(steps: &[Step], where_: &str) -> Result<(), ConfigError> {
    for mode in [None, Some("unattended"), Some("attended")] {
        let (mut power_off, mut data_off) = (false, false);
        for (i, step) in steps.iter().enumerate() {
            // the steps a run in `mode` covers, as `runner.steps_for` selects them
            if mode.is_some_and(|m| step.needs_person() != (m == "attended")) {
                continue;
            }
            if let Some(p) = step.power {
                power_off = p == Power::Off;
            }
            if let Some(d) = step.data {
                data_off = d == DataSwitch::Off;
            }
            let suffix = mode.map(|m| format!(" ({m} run)")).unwrap_or_default();
            let n = i + 1;
            if !step.expect.is_empty() && (power_off || data_off) {
                let what = if power_off {
                    "power = \"off\""
                } else {
                    "data = \"off\""
                };
                return Err(ConfigError::new(format!(
                    "{where_} step {n}: 'expect' after {what} and before its \"on\" step{suffix}"
                )));
            }
            if (power_off || data_off) && uses_port(step.run.iter().chain(&step.probe)) {
                let cut = if power_off { "power" } else { "data" };
                return Err(ConfigError::new(format!(
                    "{where_} step {n}: `{{port}}` while the board's {cut} is cut; the board has no port then{suffix}"
                )));
            }
        }
    }
    Ok(())
}

/// Load and validate one scenario file; `where_` is its path relative to the repo.
pub(crate) fn load_scenario(
    path: &Path,
    where_: &str,
    board: &Board,
) -> Result<Scenario, ConfigError> {
    let raw = read_toml(path)?;
    let Some(examples_raw) = raw.get("examples") else {
        return Err(ConfigError::new(format!("{where_}: missing 'examples'")));
    };
    let raw_steps: &[Value] = match raw.get("step") {
        None => &[],
        Some(Value::Array(a)) => a,
        Some(_) => {
            return Err(ConfigError::new(format!(
                "{where_}: 'step' must be an array of [[step]] tables"
            )));
        }
    };
    let mut steps: Vec<Step> = Vec::new();
    let mut captures: BTreeSet<String> = BTreeSet::new();
    for (i, s) in raw_steps.iter().enumerate() {
        let step = parse_step(s, &format!("{where_} step {}", i + 1), &captures)?;
        let dummies = placeholders(&captures);
        let mut found = Vec::new();
        for p in &step.expect {
            let resolved = resolve(p, &dummies);
            let re = compile(&resolved).map_err(|e| {
                ConfigError::new(format!(
                    "{where_} step {}: invalid regex in 'expect' ({}): {e}",
                    i + 1,
                    py_repr(&resolved)
                ))
            })?;
            found.extend(group_names(&re, &resolved));
        }
        captures.extend(found);
        steps.push(step);
    }
    let setup = commands(&raw, "setup", where_, &set(&["example", "board"]))?;
    let teardown = commands(&raw, "teardown", where_, &set(&PROBE_FIELDS))?;
    let hook_timeout = number(&raw, "hook_timeout", Some(60.0), where_)?.unwrap_or(60.0);
    if hook_timeout <= 0.0 {
        return Err(ConfigError::new(format!(
            "{where_}: 'hook_timeout' must be > 0"
        )));
    }
    if board.reset == ResetMode::None && steps.iter().any(|s| s.reset) {
        return Err(ConfigError::new(format!(
            "{where_}: a step sets 'reset', but board {} has reset = none",
            board.key
        )));
    }
    if steps.is_empty() {
        return Err(ConfigError::new(format!("{where_}: no [[step]] entries")));
    }
    check_outage(&steps, where_)?;
    Ok(Scenario {
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        board: board.clone(),
        examples: examples(examples_raw, where_)?,
        steps,
        path: path.to_path_buf(),
        setup,
        teardown,
        hook_timeout,
    })
}

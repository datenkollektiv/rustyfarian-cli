//! Typed reads from `toml::Table`s, with Python's messages and Python's string rules.

use toml::{Table, Value};

use super::{ConfigError, ResetMode};

/// Python's `str.isspace` set: Unicode White_Space plus the ASCII separators `\x1c`-`\x1f`.
fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python's `str.strip()` emptiness test.
pub(crate) fn is_blank(s: &str) -> bool {
    s.chars().all(is_py_space)
}

/// Python's `repr()` of a `str`: single quotes unless the text holds `'` and no `"`.
pub(crate) fn py_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let n = c as u32;
                if n < 0x100 {
                    out.push_str(&format!("\\x{n:02x}"));
                } else if n < 0x10000 {
                    out.push_str(&format!("\\u{n:04x}"));
                } else {
                    out.push_str(&format!("\\U{n:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `repr()` of a `list[str]`: `['a', 'b']`.
pub(crate) fn py_list_repr<S: AsRef<str>>(items: &[S]) -> String {
    let inner: Vec<String> = items.iter().map(|s| py_repr(s.as_ref())).collect();
    format!("[{}]", inner.join(", "))
}

/// `_str_tuple`: a string or a list of strings.
pub(crate) fn str_tuple(value: &Value, where_: &str) -> Result<Vec<String>, ConfigError> {
    match value {
        Value::String(s) => Ok(vec![s.clone()]),
        Value::Array(items) => items
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| not_strings(where_)),
        _ => Err(not_strings(where_)),
    }
}

fn not_strings(where_: &str) -> ConfigError {
    ConfigError::new(format!("{where_}: expected a string or a list of strings"))
}

/// `_bool`: a TOML boolean, nothing else.
pub(crate) fn boolean(
    raw: &Table,
    key: &str,
    default: bool,
    where_: &str,
) -> Result<bool, ConfigError> {
    match raw.get(key) {
        None => Ok(default),
        Some(Value::Boolean(b)) => Ok(*b),
        Some(_) => Err(ConfigError::new(format!(
            "{where_}: '{key}' must be true or false"
        ))),
    }
}

/// `_baud`: a positive integer.
pub(crate) fn baud(raw: &Table, where_: &str) -> Result<u64, ConfigError> {
    match raw.get("baud") {
        None => Ok(115_200),
        Some(Value::Integer(i)) if *i > 0 => Ok(*i as u64),
        Some(_) => Err(ConfigError::new(format!(
            "{where_}.baud: must be a positive integer"
        ))),
    }
}

/// `_reset`: `rts`, `dtr` or `none`.
pub(crate) fn reset(raw: &Table, where_: &str) -> Result<ResetMode, ConfigError> {
    match raw.get("reset") {
        None => Ok(ResetMode::Rts),
        Some(Value::String(s)) if s == "rts" => Ok(ResetMode::Rts),
        Some(Value::String(s)) if s == "dtr" => Ok(ResetMode::Dtr),
        Some(Value::String(s)) if s == "none" => Ok(ResetMode::None),
        Some(_) => Err(ConfigError::new(format!(
            "{where_}.reset: must be one of rts, dtr, none"
        ))),
    }
}

/// `_number`: an integer or a finite float, never a boolean.
pub(crate) fn number(
    raw: &Table,
    key: &str,
    default: Option<f64>,
    where_: &str,
) -> Result<Option<f64>, ConfigError> {
    let Some(value) = raw.get(key) else {
        return Ok(default);
    };
    let n = match value {
        Value::Integer(i) => Some(*i as f64),
        Value::Float(f) if f.is_finite() => Some(*f),
        _ => None,
    };
    n.map(Some)
        .ok_or_else(|| ConfigError::new(format!("{where_}: '{key}' must be a finite number")))
}

/// `_text`: a string that is not blank after Python's `strip()`; the value is returned unstripped.
pub(crate) fn text(raw: &Table, key: &str, where_: &str) -> Result<Option<String>, ConfigError> {
    match raw.get(key) {
        None => Ok(None),
        Some(Value::String(s)) if !is_blank(s) => Ok(Some(s.clone())),
        Some(_) => Err(ConfigError::new(format!(
            "{where_}: '{key}' must be a non-empty string"
        ))),
    }
}

/// `_table`: a sub-table, empty when absent.
pub(crate) fn table(data: &Table, key: &str, where_: &str) -> Result<Table, ConfigError> {
    match data.get(key) {
        None => Ok(Table::new()),
        Some(Value::Table(t)) => Ok(t.clone()),
        Some(_) => Err(ConfigError::new(format!(
            "{where_}: '{key}' must be a table"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repr_picks_python_quotes() {
        assert_eq!(py_repr("a"), "'a'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("it's \"x\""), "'it\\'s \"x\"'");
        assert_eq!(py_repr("a\nb\\"), "'a\\nb\\\\'");
        assert_eq!(py_repr("\u{1}"), "'\\x01'");
        assert_eq!(py_list_repr(&["a", "b"]), "['a', 'b']");
    }

    #[test]
    fn blank_uses_pythons_whitespace() {
        assert!(is_blank(" \t\u{1c}\u{a0}"));
        assert!(!is_blank(" x "));
    }
}

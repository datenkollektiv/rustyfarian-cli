//! `_parse_board`: one `[boards.<key>]` table, from bench.toml or merged with the local file.

use std::collections::BTreeSet;

use toml::Value;

use super::format::command;
use super::value::{baud, boolean, py_list_repr, reset, str_tuple, table, text};
use super::{Board, ConfigError, LOCAL_BOARD_KEYS, set};

/// `vid:pid`, four hex digits each.
fn is_usb_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 9
        && b[4] == b':'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || c.is_ascii_hexdigit())
}

/// A MAC as espflash prints it: six hex pairs joined by `:`.
fn is_mac(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 17
        && b.iter().enumerate().all(|(i, c)| {
            if i % 3 == 2 {
                *c == b':'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// A board's own command, checked like `[commands]`; empty when absent.
fn board_command(
    raw: &toml::Table,
    key: &str,
    where_: &str,
    allowed: &BTreeSet<String>,
) -> Result<Vec<String>, ConfigError> {
    match raw.get(key) {
        Some(v) => command(v, &format!("{where_}.{key}"), allowed),
        None => Ok(Vec::new()),
    }
}

/// `committed`: the board as bench.toml alone defines it; `None` when parsing bench.toml itself.
pub(crate) fn parse_board(
    key: &str,
    raw: &Value,
    where_: &str,
    mac_source: Option<&str>,
    committed: Option<&Board>,
) -> Result<Board, ConfigError> {
    let Value::Table(raw) = raw else {
        return Err(ConfigError::new(format!("{where_}: must be a table")));
    };
    let chip = text(raw, "chip", where_)?
        .ok_or_else(|| ConfigError::new(format!("{where_}: missing 'chip'")))?;
    let name = text(raw, "name", where_)?;
    let checks = match raw.get("checks") {
        Some(v) => str_tuple(v, &format!("{where_}.checks"))?,
        None => Vec::new(),
    };
    let duplicated: BTreeSet<&String> = checks
        .iter()
        .filter(|c| checks.iter().filter(|o| o == c).count() > 1)
        .collect();
    if !duplicated.is_empty() {
        let names: Vec<&String> = duplicated.into_iter().collect();
        return Err(ConfigError::new(format!(
            "{where_}.checks: duplicate names {}",
            py_list_repr(&names)
        )));
    }
    let detect = boolean(raw, "detect", true, where_)?;
    let usb_id = text(raw, "usb_id", where_)?;
    let usb_serial = text(raw, "usb_serial", where_)?;
    if usb_id.as_deref().is_some_and(|u| !is_usb_id(u)) {
        return Err(ConfigError::new(format!(
            "{where_}.usb_id: expected 'vid:pid' in hex, e.g. '0403:6001'"
        )));
    }
    if usb_serial.is_some() && usb_id.is_none() {
        return Err(ConfigError::new(format!(
            "{where_}.usb_serial: needs usb_id"
        )));
    }
    if usb_id.is_some() && detect {
        return Err(ConfigError::new(format!(
            "{where_}.usb_id: only for boards with detect = false"
        )));
    }
    let mac = text(raw, "mac", where_)?;
    if mac.as_deref().is_some_and(|m| !is_mac(m)) {
        return Err(ConfigError::new(format!(
            "{where_}.mac: expected the form aa:bb:cc:dd:ee:ff"
        )));
    }
    let baud = baud(raw, where_)?;
    let build = board_command(raw, "build", where_, &set(&["example"]))?;
    let flash = board_command(raw, "flash", where_, &set(&["example", "port"]))?;
    let image = board_command(raw, "image", where_, &set(&["example", "image"]))?;
    let reset = reset(raw, where_)?;
    Ok(Board {
        key: key.to_owned(),
        chip,
        name: name.unwrap_or_else(|| key.to_owned()),
        checks,
        build,
        flash,
        image,
        detect,
        baud,
        reset,
        usb_id: usb_id.map(|u| u.to_ascii_lowercase()),
        usb_serial,
        mac_source: mac.as_ref().and(mac_source).map(str::to_owned),
        committed_mac: match committed {
            None => mac.clone(),
            Some(c) => c.committed_mac.clone(),
        },
        committed_baud: committed.map_or(baud, |c| c.committed_baud),
        mac,
    })
}

/// The `[boards]` entries of `bench.local.toml` in file order, checked against bench.toml.
pub(crate) fn local_overrides(
    path: &std::path::Path,
    committed: &toml::Table,
) -> Result<Vec<(String, toml::Table)>, ConfigError> {
    let shown = path.display().to_string();
    let raw = super::read_toml(path)?;
    let extra: Vec<&String> = {
        let mut e: Vec<&String> = raw.keys().filter(|k| *k != "boards").collect();
        e.sort();
        e
    };
    if !extra.is_empty() {
        return Err(ConfigError::new(format!(
            "{shown}: only a [boards] table is allowed, found {}",
            py_list_repr(&extra)
        )));
    }
    let mut overrides = Vec::new();
    for (key, value) in &table(&raw, "boards", &shown)? {
        let where_ = format!("{shown}: boards.{key}");
        if !committed.contains_key(key) {
            return Err(ConfigError::new(format!(
                "{where_}: board is not defined in bench.toml"
            )));
        }
        let Value::Table(values) = value else {
            return Err(ConfigError::new(format!("{where_}: must be a table")));
        };
        let mut bad: Vec<&String> = values
            .keys()
            .filter(|k| !LOCAL_BOARD_KEYS.contains(&k.as_str()))
            .collect();
        bad.sort();
        if !bad.is_empty() {
            return Err(ConfigError::new(format!(
                "{where_}: key {} not allowed here; allowed keys: {}",
                py_list_repr(&bad),
                py_list_repr(&LOCAL_BOARD_KEYS)
            )));
        }
        overrides.push((key.clone(), values.clone()));
    }
    Ok(overrides)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_shapes() {
        assert!(is_usb_id("0403:6001"));
        assert!(is_usb_id("ABcd:0f0F"));
        assert!(!is_usb_id("403:6001"));
        assert!(!is_usb_id("0403:6001\n"));
        assert!(is_mac("aa:bb:cc:dd:ee:ff"));
        assert!(!is_mac("aa:bb:cc:dd:ee:ff\n"));
        assert!(!is_mac("aabbccddeeff"));
        assert!(!is_mac("dc:54:75:..."));
    }
}

//! Strict readers for the fleet backend's own JSON views (`/rest/v1/fleet/*`).
//!
//! The backend's types live in a private repository, so the views are read from
//! `serde_json::Value` with small checked accessors. Every error is a fixed text that names the
//! place and the field, never the value: what a server sent may be hostile, and must not be
//! echoed back to a terminal or a log. Unknown fields pass untouched.

use serde_json::{Map, Value};

/// One JSON object being read, and where it sits (`"device 3"`) for error texts.
pub(crate) struct Fields<'a> {
    map: &'a Map<String, Value>,
    at: String,
}

impl<'a> Fields<'a> {
    pub(crate) fn of(value: &'a Value, at: impl Into<String>) -> Result<Fields<'a>, String> {
        let at = at.into();
        match value {
            Value::Object(map) => Ok(Fields { map, at }),
            _ => Err(format!("{at} is not a JSON object")),
        }
    }

    fn wrong(&self, key: &str, kind: &str) -> String {
        format!("{}: \"{key}\" is missing or not {kind}", self.at)
    }

    /// A field that may be absent or null; anything else must pass `read`.
    fn optional<T>(
        &self,
        key: &str,
        kind: &str,
        read: impl Fn(&'a Value) -> Option<T>,
    ) -> Result<Option<T>, String> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => read(v).map(Some).ok_or_else(|| self.wrong(key, kind)),
        }
    }

    pub(crate) fn u64(&self, key: &str) -> Result<u64, String> {
        self.map
            .get(key)
            .and_then(Value::as_u64)
            .ok_or_else(|| self.wrong(key, "a non-negative integer"))
    }

    pub(crate) fn opt_u64(&self, key: &str) -> Result<Option<u64>, String> {
        self.optional(key, "a non-negative integer", Value::as_u64)
    }

    pub(crate) fn str(&self, key: &str) -> Result<&'a str, String> {
        self.map
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| self.wrong(key, "a string"))
    }

    pub(crate) fn opt_str(&self, key: &str) -> Result<Option<&'a str>, String> {
        self.optional(key, "a string", Value::as_str)
    }

    pub(crate) fn bool(&self, key: &str) -> Result<bool, String> {
        self.map
            .get(key)
            .and_then(Value::as_bool)
            .ok_or_else(|| self.wrong(key, "true or false"))
    }

    pub(crate) fn array(&self, key: &str) -> Result<&'a [Value], String> {
        self.map
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .ok_or_else(|| self.wrong(key, "a list"))
    }

    /// A string that must be one of `set` (a closed set of wire names). The error does not
    /// say which value was sent.
    pub(crate) fn one_of(&self, key: &str, set: &[&'static str]) -> Result<&'static str, String> {
        let got = self.str(key)?;
        set.iter()
            .copied()
            .find(|known| *known == got)
            .ok_or_else(|| format!("{}: \"{key}\" is not one of the known values", self.at))
    }
}

/// A bare string value that must be one of `set`; the error names `at`, never the value.
pub(crate) fn name_in(
    value: &Value,
    at: &str,
    set: &[&'static str],
) -> Result<&'static str, String> {
    value
        .as_str()
        .and_then(|got| set.iter().copied().find(|known| *known == got))
        .ok_or_else(|| format!("{at} is not one of the known values"))
}

/// The reason a body is not JSON at all: a position, never the text there.
pub(crate) fn parse_json(body: &str) -> Result<Value, String> {
    serde_json::from_str(body).map_err(|e| {
        format!(
            "the answer is not valid JSON (line {}, column {})",
            e.line(),
            e.column()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_the_field_and_never_the_value() {
        let v: Value = serde_json::json!({"health": "secret-looking-value", "n": -1});
        let f = Fields::of(&v, "device 2").expect("object");
        let e = f
            .one_of("health", &["ok", "stale"])
            .expect_err("not in the set");
        assert_eq!(e, "device 2: \"health\" is not one of the known values");
        assert!(!e.contains("secret-looking-value"));
        assert_eq!(
            f.u64("n").expect_err("negative"),
            "device 2: \"n\" is missing or not a non-negative integer"
        );
        assert_eq!(f.opt_u64("absent").expect("absent is fine"), None);
        assert!(Fields::of(&Value::Null, "view").is_err());
    }

    #[test]
    fn a_json_syntax_error_is_a_position_only() {
        let e = parse_json("{\"a\": hostile").expect_err("not JSON");
        assert!(e.starts_with("the answer is not valid JSON (line 1, column "));
        assert!(!e.contains("hostile"));
    }
}

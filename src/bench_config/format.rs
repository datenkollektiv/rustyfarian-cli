//! Placeholder checks for commands and prompts: the grammar of Python's `str.format`.
//!
//! `parse` ports `string.Formatter().parse` (CPython's `MarkupIterator`); `dry_run` ports the
//! checks `vformat` would raise for a value `"x"`: the conversion and the `str.__format__` spec.

use std::collections::BTreeSet;

use super::ConfigError;
use toml::Value;

use super::value::{py_list_repr, py_repr, str_tuple};

/// A replacement field: the whole field name (`a.b`, `a[0]`, ``), spec and conversion.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Field {
    pub name: String,
    pub spec: String,
    pub conversion: Option<char>,
}

/// One literal run and the field that follows it, if any.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub literal: String,
    pub field: Option<Field>,
}

/// `string.Formatter().parse(text)`; the error is the `ValueError` message.
pub(crate) fn parse(text: &str) -> Result<Vec<Piece>, String> {
    let chars: Vec<char> = text.chars().collect();
    let end = chars.len();
    let mut pos = 0;
    let mut pieces = Vec::new();
    while pos < end {
        let start = pos;
        let mut c = '\0';
        let mut markup = false;
        while pos < end {
            c = chars[pos];
            pos += 1;
            if c == '{' || c == '}' {
                markup = true;
                break;
            }
        }
        let at_end = pos >= end;
        let mut len = pos - start;
        if c == '}' && markup && (at_end || chars[pos] != c) {
            return Err("Single '}' encountered in format string".into());
        }
        if at_end && c == '{' && markup {
            return Err("Single '{' encountered in format string".into());
        }
        if markup && !at_end {
            if chars[pos] == c {
                pos += 1; // an escaped brace: the literal keeps one of the pair
                markup = false;
            } else {
                len -= 1;
            }
        }
        let literal: String = chars[start..start + len].iter().collect();
        if !markup {
            pieces.push(Piece {
                literal,
                field: None,
            });
            continue;
        }
        let field = parse_field(&chars, &mut pos)?;
        pieces.push(Piece {
            literal,
            field: Some(field),
        });
    }
    Ok(pieces)
}

fn parse_field(chars: &[char], pos: &mut usize) -> Result<Field, String> {
    let end = chars.len();
    let name_start = *pos;
    let mut c = '\0';
    while *pos < end {
        c = chars[*pos];
        *pos += 1;
        match c {
            '{' => return Err("unexpected '{' in field name".into()),
            '[' => {
                while *pos < end && chars[*pos] != ']' {
                    *pos += 1;
                }
                continue;
            }
            '}' | ':' | '!' => break,
            _ => continue,
        }
    }
    let name_end = (*pos).saturating_sub(1).max(name_start);
    let name: String = chars[name_start..name_end].iter().collect();
    if c == '!' || c == ':' {
        let mut conversion = None;
        if c == '!' {
            if *pos >= end {
                return Err("end of string while looking for conversion specifier".into());
            }
            conversion = Some(chars[*pos]);
            *pos += 1;
            if *pos < end {
                let next = chars[*pos];
                *pos += 1;
                if next == '}' {
                    return Ok(Field {
                        name,
                        spec: String::new(),
                        conversion,
                    });
                }
                if next != ':' {
                    return Err("expected ':' after conversion specifier".into());
                }
            }
        }
        let spec_start = *pos;
        let mut depth = 1;
        while *pos < end {
            let ch = chars[*pos];
            *pos += 1;
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(Field {
                            name,
                            spec: chars[spec_start..*pos - 1].iter().collect(),
                            conversion,
                        });
                    }
                }
                _ => {}
            }
        }
        return Err("unmatched '{' in format spec".into());
    }
    if c != '}' {
        return Err("expected '}' before end of string".into());
    }
    Ok(Field {
        name,
        spec: String::new(),
        conversion: None,
    })
}

/// `str.__format__("x", spec)`: the error is the `ValueError` message.
fn check_str_spec(spec: &str) -> Result<(), String> {
    if spec.is_empty() {
        return Ok(());
    }
    let s: Vec<char> = spec.chars().collect();
    let end = s.len();
    let is_align = |c: char| matches!(c, '<' | '>' | '=' | '^');
    let mut pos = 0;
    let mut align = '<';
    let mut fill_specified = false;
    if end >= 2 && is_align(s[1]) {
        align = s[1];
        fill_specified = true;
        pos = 2;
    } else if end >= 1 && is_align(s[0]) {
        align = s[0];
        pos = 1;
    }
    let sign = (pos < end && matches!(s[pos], '+' | '-' | ' ')).then(|| s[pos]);
    if sign.is_some() {
        pos += 1;
    }
    let no_neg_0 = pos < end && s[pos] == 'z';
    if no_neg_0 {
        pos += 1;
    }
    let alternate = pos < end && s[pos] == '#';
    if alternate {
        pos += 1;
    }
    if !fill_specified && pos < end && s[pos] == '0' {
        pos += 1;
    }
    let digits = |pos: &mut usize| -> Result<usize, String> {
        let mut n: usize = 0;
        let mut consumed = 0;
        while *pos < end && s[*pos].is_ascii_digit() {
            let d = s[*pos] as usize - '0' as usize;
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add(d))
                .filter(|n| *n <= isize::MAX as usize)
                .ok_or("Too many decimal digits in format string")?;
            consumed += 1;
            *pos += 1;
        }
        Ok(consumed)
    };
    digits(&mut pos)?;
    let mut thousands = None;
    if pos < end && s[pos] == ',' {
        thousands = Some(',');
        pos += 1;
    }
    if pos < end && s[pos] == '_' {
        if thousands.is_some() {
            return Err("Cannot specify both ',' and '_'.".into());
        }
        thousands = Some('_');
        pos += 1;
    }
    if pos < end && s[pos] == ',' && thousands == Some('_') {
        return Err("Cannot specify both ',' and '_'.".into());
    }
    if pos < end && s[pos] == '.' {
        pos += 1;
        if digits(&mut pos)? == 0 {
            return Err("Format specifier missing precision".into());
        }
    }
    if end - pos > 1 {
        return Err(format!(
            "Invalid format specifier '{spec}' for object of type 'str'"
        ));
    }
    let kind = if end - pos == 1 { s[pos] } else { 's' };
    if let Some(sep) = thousands
        && !matches!(kind, 'd' | 'e' | 'f' | 'g' | 'E' | 'G' | '%' | 'F')
    {
        return Err(format!("Cannot specify '{sep}' with '{kind}'."));
    }
    if kind != 's' {
        return Err(format!(
            "Unknown format code '{kind}' for object of type 'str'"
        ));
    }
    match sign {
        Some(' ') => return Err("Space not allowed in string format specifier".into()),
        Some(_) => return Err("Sign not allowed in string format specifier".into()),
        None => {}
    }
    if no_neg_0 {
        return Err("Negative zero coercion (z) not allowed in format specifier".into());
    }
    if alternate {
        return Err("Alternate form (#) not allowed in string format specifier".into());
    }
    if align == '=' {
        return Err("'=' alignment not allowed in string format specifier".into());
    }
    Ok(())
}

/// What `vformat` raises for a field whose value is the string `"x"`.
fn dry_run(field: &Field) -> Result<(), String> {
    if let Some(conv) = field.conversion
        && !matches!(conv, 'r' | 's' | 'a')
    {
        return Err(format!("Unknown conversion specifier {conv}"));
    }
    check_str_spec(&field.spec)
}

/// `_check_fields`: fail on a brace that is malformed or names a field outside `allowed`.
pub(crate) fn check_fields(
    part: &str,
    where_: &str,
    allowed: &BTreeSet<String>,
) -> Result<(), ConfigError> {
    let bad_placeholder = |e: String| {
        ConfigError::new(format!(
            "{where_}: bad placeholder in {}: {e}",
            py_repr(part)
        ))
    };
    let pieces = parse(part).map_err(bad_placeholder)?;
    let fields: Vec<&Field> = pieces.iter().filter_map(|p| p.field.as_ref()).collect();
    if fields.iter().any(|f| f.spec.contains('{')) {
        return Err(ConfigError::new(format!(
            "{where_}: nested placeholder in {}: a format spec cannot contain a field",
            py_repr(part)
        )));
    }
    if let Some(bad) = fields.iter().find(|f| !allowed.contains(&f.name)) {
        let names: Vec<&String> = allowed.iter().collect();
        return Err(ConfigError::new(format!(
            "{where_}: unknown placeholder {{{}}}; allowed: {}",
            bad.name,
            py_list_repr(&names)
        )));
    }
    for field in fields {
        dry_run(field).map_err(bad_placeholder)?;
    }
    Ok(())
}

/// `_command`: a non-empty argv whose every part passes `check_fields`.
pub(crate) fn command(
    value: &Value,
    where_: &str,
    allowed: &BTreeSet<String>,
) -> Result<Vec<String>, ConfigError> {
    let command = str_tuple(value, where_)?;
    if command.is_empty() {
        return Err(ConfigError::new(format!("{where_}: must not be empty")));
    }
    for part in &command {
        check_fields(part, where_, allowed)?;
    }
    Ok(command)
}

/// `part.format(**values)` for a command part, after the same checks `check_fields` makes: the
/// text of a failure is that of a bad placeholder in the config, so the two cannot disagree.
pub(crate) fn render(
    part: &str,
    where_: &str,
    values: &[(&str, &str)],
) -> Result<String, ConfigError> {
    let bad_placeholder = |e: String| {
        ConfigError::new(format!(
            "{where_}: bad placeholder in {}: {e}",
            py_repr(part)
        ))
    };
    let pieces = parse(part).map_err(bad_placeholder)?;
    let mut out = String::new();
    for piece in &pieces {
        out.push_str(&piece.literal);
        let Some(field) = &piece.field else { continue };
        if field.spec.contains('{') {
            return Err(ConfigError::new(format!(
                "{where_}: nested placeholder in {}: a format spec cannot contain a field",
                py_repr(part)
            )));
        }
        let Some((_, value)) = values.iter().find(|(name, _)| *name == field.name) else {
            let names: Vec<&&str> = values.iter().map(|(n, _)| n).collect();
            return Err(ConfigError::new(format!(
                "{where_}: unknown placeholder {{{}}}; allowed: {}",
                field.name,
                py_list_repr(&names)
            )));
        };
        dry_run(field).map_err(bad_placeholder)?;
        let converted = match field.conversion {
            Some('r') => py_repr(value),
            Some('a') => ascii_only(&py_repr(value)),
            _ => (*value).to_string(),
        };
        out.push_str(&apply_spec(&converted, &field.spec));
    }
    Ok(out)
}

/// `ascii()`: the repr with every non-ASCII character escaped.
fn ascii_only(repr: &str) -> String {
    let mut out = String::new();
    for c in repr.chars() {
        match c as u32 {
            _ if c.is_ascii() => out.push(c),
            n if n <= 0xff => out.push_str(&format!("\\x{n:02x}")),
            n if n <= 0xffff => out.push_str(&format!("\\u{n:04x}")),
            n => out.push_str(&format!("\\U{n:08x}")),
        }
    }
    out
}

/// `str.__format__` for a spec `check_str_spec` accepted: `[[fill]align][0][width][.precision][s]`.
fn apply_spec(text: &str, spec: &str) -> String {
    if spec.is_empty() {
        return text.to_string();
    }
    let s: Vec<char> = spec.chars().collect();
    let is_align = |c: char| matches!(c, '<' | '>' | '^');
    let (mut fill, mut align, mut pos) = (' ', '<', 0);
    if s.len() >= 2 && is_align(s[1]) {
        (fill, align, pos) = (s[0], s[1], 2);
    } else if !s.is_empty() && is_align(s[0]) {
        (align, pos) = (s[0], 1);
    } else if s[0] == '0' {
        fill = '0';
    }
    let number = |pos: &mut usize| -> Option<usize> {
        let start = *pos;
        while *pos < s.len() && s[*pos].is_ascii_digit() {
            *pos += 1;
        }
        s[start..*pos].iter().collect::<String>().parse().ok()
    };
    let width = number(&mut pos).unwrap_or(0);
    let precision = if s.get(pos) == Some(&'.') {
        pos += 1;
        number(&mut pos)
    } else {
        None
    };
    let body: String = match precision {
        Some(p) => text.chars().take(p).collect(),
        None => text.to_string(),
    };
    let pad = width.saturating_sub(body.chars().count());
    let (left, right) = match align {
        '>' => (pad, 0),
        '^' => (pad / 2, pad - pad / 2),
        _ => (0, pad),
    };
    let fill = |n: usize| std::iter::repeat_n(fill, n).collect::<String>();
    format!("{}{body}{}", fill(left), fill(right))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(text: &str) -> Field {
        let mut pieces = parse(text).expect("parses");
        pieces.remove(0).field.expect("has a field")
    }

    #[test]
    fn parse_returns_whole_field_names() {
        assert_eq!(field("{a.b}").name, "a.b");
        assert_eq!(field("{a[0]}").name, "a[0]");
        assert_eq!(field("{}").name, "");
        assert_eq!(field("{!r}").name, "");
        assert_eq!(field("{0}").name, "0");
        assert_eq!(field("{a[}]}").name, "a[}]");
    }

    #[test]
    fn parse_splits_conversion_and_spec() {
        let f = field("{port!r:>5}");
        assert_eq!(
            (f.name.as_str(), f.conversion, f.spec.as_str()),
            ("port", Some('r'), ">5")
        );
        let f = field("{port!s}");
        assert_eq!((f.conversion, f.spec.as_str()), (Some('s'), ""));
        assert_eq!(field("{p:{q}}").spec, "{q}");
    }

    #[test]
    fn parse_collapses_escaped_braces_into_literals() {
        let pieces = parse("a{{b}}c{x}").expect("parses");
        let literals: Vec<_> = pieces.iter().map(|p| p.literal.as_str()).collect();
        assert_eq!(literals, ["a{", "b}", "c"]);
        assert_eq!(pieces[2].field.as_ref().map(|f| f.name.as_str()), Some("x"));
    }

    #[test]
    fn parse_reports_python_errors() {
        assert_eq!(parse("{x"), Err("expected '}' before end of string".into()));
        assert_eq!(
            parse("x}"),
            Err("Single '}' encountered in format string".into())
        );
        assert_eq!(
            parse("x{"),
            Err("Single '{' encountered in format string".into())
        );
        assert_eq!(parse("{a{b}}"), Err("unexpected '{' in field name".into()));
        assert_eq!(
            parse("{a!rx}"),
            Err("expected ':' after conversion specifier".into())
        );
        assert_eq!(
            parse("{a!"),
            Err("end of string while looking for conversion specifier".into())
        );
        // `}` is taken as the conversion character, so nothing closes the field
        assert_eq!(parse("{a!}"), Err("unmatched '{' in format spec".into()));
        assert_eq!(parse("{a:x"), Err("unmatched '{' in format spec".into()));
    }

    #[test]
    fn spec_mini_language_for_str() {
        for ok in [
            "", ">5", "*^10", "<", "05", ".3", "10.3", "s", ">10.2s", "x<5",
        ] {
            assert_eq!(check_str_spec(ok), Ok(()), "{ok}");
        }
        for bad in [
            "=5", "+", "-5", " 5", "z", "#", "5,", "5_", ".", "d", "xyz", "5.3x", ",d",
        ] {
            assert!(check_str_spec(bad).is_err(), "{bad}");
        }
        assert_eq!(
            check_str_spec("d"),
            Err("Unknown format code 'd' for object of type 'str'".into())
        );
        assert_eq!(
            check_str_spec("5,"),
            Err("Cannot specify ',' with 's'.".into())
        );
    }

    #[test]
    fn conversions_other_than_r_s_a_fail_the_dry_run() {
        let allowed: BTreeSet<String> = ["port".to_string()].into();
        assert!(check_fields("{port!r}", "w", &allowed).is_ok());
        let e = check_fields("{port!x}", "w", &allowed).unwrap_err();
        assert!(e.to_string().contains("Unknown conversion specifier x"));
    }

    #[test]
    fn render_substitutes_escapes_and_formats() {
        let v = [("example", "blink"), ("image", "/t/image.bin")];
        let r = |p: &str| render(p, "w", &v).expect("renders");
        assert_eq!(r("--out={image}"), "--out=/t/image.bin");
        assert_eq!(r("{{example}}={example}"), "{example}=blink");
        assert_eq!(r("{example!r}"), "'blink'");
        assert_eq!(r("{example:>7}"), "  blink");
        assert_eq!(r("{example:*^9}"), "**blink**");
        assert_eq!(r("{example:.3}"), "bli");
        assert_eq!(r("{example:08}"), "blink000");
        assert_eq!(r("{example!a}"), "'blink'");
    }

    #[test]
    fn render_fails_with_the_config_texts() {
        let v = [("example", "x")];
        let e = |p: &str| render(p, "w", &v).expect_err("fails").message().to_string();
        assert_eq!(
            e("{port}"),
            "w: unknown placeholder {port}; allowed: ['example']"
        );
        assert!(e("a}").contains("Single '}' encountered"));
        assert!(e("{example!q}").contains("Unknown conversion specifier q"));
        assert!(e("{example:{example}}").contains("nested placeholder"));
    }

    /// Whatever `check_fields` accepts for the allowed names must render, so a config that
    /// loads never fails at run time.
    #[test]
    fn every_command_check_fields_accepts_renders() {
        const FRAGMENTS: [&str; 18] = [
            "a",
            "{",
            "}",
            "{{",
            "}}",
            "{example}",
            "{image}",
            "{port}",
            "!r",
            "!s",
            "!x",
            ":",
            ">8",
            "^",
            ".2",
            "0",
            ",",
            "{image!a:*<4}",
        ];
        let allowed = crate::bench_config::set(&["example", "image"]);
        let values = [("example", "blink"), ("image", "/t/i.bin")];
        let mut accepted = 0;
        let mut texts = vec![String::new()];
        for _ in 0..4 {
            let mut next = Vec::new();
            for t in &texts {
                for f in FRAGMENTS {
                    next.push(format!("{t}{f}"));
                }
            }
            for t in &next {
                if check_fields(t, "w", &allowed).is_ok() {
                    accepted += 1;
                    assert!(
                        render(t, "w", &values).is_ok(),
                        "{t:?} is accepted but fails"
                    );
                }
            }
            texts = next;
        }
        assert!(
            accepted > 100,
            "only {accepted} accepted: the corpus is too narrow"
        );
    }
}

//! Text the fleet commands print: untrusted server strings made safe for a terminal, bounded
//! table cells, UTC times and the column grid.
//!
//! Everything a server sends is untrusted. It must not move the cursor, recolour the terminal
//! or reorder what the operator reads, so controls, bidi controls and invisible characters are
//! shown as `\u{..}` escapes (tables, messages) or as `\uXXXX` JSON escapes (`--json`).

const EMPTY: &str = "-";
const ELLIPSIS: char = '…';

/// Controls, bidi controls and zero-width or invisible characters: not to be sent to a terminal
/// as themselves.
pub(crate) fn is_hostile(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E007F}'
                | '\u{E0100}'..='\u{E01EF}'
        )
}

/// Untrusted server text made safe for a table cell or a one-line message: escaped, then cut to
/// `max` characters with `…`. No quotes are added. Column alignment is right for ASCII only.
pub(crate) fn cell(s: &str, max: usize) -> String {
    let pieces: Vec<String> = s
        .chars()
        .map(|c| {
            if is_hostile(c) {
                format!("\\u{{{:x}}}", u32::from(c))
            } else {
                c.to_string()
            }
        })
        .collect();
    let width = |p: &String| p.chars().count();
    if pieces.iter().map(width).sum::<usize>() <= max {
        return pieces.concat();
    }
    let budget = max.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0usize;
    for p in &pieces {
        if used.saturating_add(width(p)) > budget {
            break;
        }
        out.push_str(p);
        used += width(p);
    }
    if max > 0 {
        out.push(ELLIPSIS);
    }
    out
}

/// A cell for an optional text: absent or empty is `-`.
pub(crate) fn opt_cell(s: Option<&str>, max: usize) -> String {
    match s {
        Some(s) if !s.is_empty() => cell(s, max),
        _ => EMPTY.to_string(),
    }
}

/// Pretty-printed JSON made safe for a terminal. JSON escapes only the C0 controls, so DEL, the
/// C1 controls and invisible or bidi characters would arrive raw. They occur only inside
/// strings, where `\uXXXX` means the same character: the document stays valid and equal.
pub(crate) fn terminal_safe_json(json: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(json.len());
    let mut units = [0u16; 2];
    for c in json.chars() {
        // Pretty-printing puts newlines between tokens, never inside a string.
        if c == '\n' || !is_hostile(c) {
            out.push(c);
            continue;
        }
        for unit in c.encode_utf16(&mut units) {
            // Writing to a String cannot fail.
            let _ = write!(out, "\\u{unit:04x}");
        }
    }
    out
}

/// Howard Hinnant's `civil_from_days`, for days at or after the epoch.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days.saturating_add(719_468);
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ`; a negative time counts as the epoch.
pub(crate) fn utc(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    let (year, month, day) = civil_from_days(secs / 86_400);
    let of_day = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// Columns padded to the widest cell, two spaces apart, the last one unpadded.
pub(crate) fn grid(table: &[Vec<String>]) -> String {
    let mut out = String::new();
    let columns = table[0].len();
    let widths: Vec<usize> = (0..columns)
        .map(|c| {
            table
                .iter()
                .map(|l| l[c].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for line in table {
        let mut text = String::new();
        for (c, value) in line.iter().enumerate() {
            if c > 0 {
                text.push_str("  ");
            }
            text.push_str(value);
            // The last column is not padded: no trailing blanks.
            if c + 1 < columns {
                let pad = widths[c].saturating_sub(value.chars().count());
                text.extend(std::iter::repeat_n(' ', pad));
            }
        }
        out.push_str(&text);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_formats_known_instants() {
        assert_eq!(utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc(999), "1970-01-01T00:00:00Z");
        assert_eq!(utc(951_782_400_000), "2000-02-29T00:00:00Z");
        assert_eq!(utc(1_709_251_199_000), "2024-02-29T23:59:59Z");
        assert_eq!(utc(1_709_251_200_000), "2024-03-01T00:00:00Z");
        assert_eq!(utc(1_795_342_530_000), "2026-11-22T10:15:30Z");
        assert_eq!(utc(4_102_444_800_000), "2100-01-01T00:00:00Z");
    }

    #[test]
    fn cell_makes_terminal_controls_visible_and_bounds_the_width() {
        assert_eq!(cell("plain-1.0.0", 40), "plain-1.0.0");
        assert_eq!(cell("\u{1b}[2Jx\u{9b}31m", 40), "\\u{1b}[2Jx\\u{9b}31m");
        assert_eq!(cell("a\r\nb\tc\u{7f}", 40), "a\\u{d}\\u{a}b\\u{9}c\\u{7f}");
        assert_eq!(
            cell("a\u{202e}b\u{200b}c\u{2066}d\u{feff}", 60),
            "a\\u{202e}b\\u{200b}c\\u{2066}d\\u{feff}"
        );
        // Invisible fillers and variation selectors the operator CLI also escapes.
        assert_eq!(cell("a\u{3164}b\u{2800}", 60), "a\\u{3164}b\\u{2800}");
        assert_eq!(cell("abcdefg", 6), "abcde…");
        assert_eq!(cell(&"x".repeat(500), 10).chars().count(), 10);
    }

    #[test]
    fn terminal_safe_json_escapes_what_json_leaves_raw_and_stays_equal() {
        let value = serde_json::json!({
            "a": "x\u{7f}y\u{9b}z\u{202e}w\u{200b}",
            "b": ["\u{1b}[2J", "ok"],
            "emoji": "\u{1F600}",
            "tag": "\u{E0041}"
        });
        let pretty = serde_json::to_string_pretty(&value).expect("pretty");
        let safe = terminal_safe_json(&pretty);
        assert!(
            safe.chars().all(|c| c == '\n' || !is_hostile(c)),
            "a hostile character survived: {safe:?}"
        );
        assert!(safe.contains("\\u007f"));
        assert!(safe.contains("\\u009b"));
        assert!(safe.contains("\\u202e"));
        // A character outside the BMP becomes a surrogate pair, which JSON reads back.
        assert!(safe.contains("\\udb40\\udc41"));
        let back: serde_json::Value = serde_json::from_str(&safe).expect("still JSON");
        assert_eq!(back, value);
    }
}

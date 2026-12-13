//! Pure partition-table CSV reading for `board erase-parts`: text in, a row or a refusal out.
//!
//! Only what the guard needs: name (field 0), offset (field 3), size (field 4). The format is
//! ESP-IDF's `partitions.csv`: `# Name, Type, SubType, Offset, Size, Flags`.

use std::fmt;

use crate::bench_http::safe;

/// A partition row needs name, type, subtype, offset and size.
const MIN_FIELDS: usize = 5;

/// Why a partition label cannot be erased. Every variant means "refuse, run nothing".
#[derive(Debug, PartialEq, Eq)]
pub enum PartitionError {
    TableUnreadable {
        path: String,
        reason: String,
        /// The default `partitions.csv` was used, so point at `--partition-table`.
        hint: bool,
    },
    NoSuchLabel {
        label: String,
    },
    DuplicateLabel {
        label: String,
    },
    MalformedRow {
        label: String,
        fields: usize,
    },
    Misplaced {
        label: String,
        offset: String,
        size: String,
        expected: String,
    },
    /// Blank, suffixed (`24K`), non-numeric or over-64-bit offset or size.
    BadNumber {
        label: String,
        field: &'static str,
        value: String,
    },
    ZeroSize {
        label: String,
    },
    Unaligned {
        label: String,
        field: &'static str,
        value: u64,
    },
    PastEnd {
        label: String,
        offset: u64,
        size: u64,
    },
}

impl fmt::Display for PartitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PartitionError::TableUnreadable { path, reason, hint } => {
                write!(f, "cannot read the partition table {path}: {reason}")?;
                if *hint {
                    f.write_str(" (pass --partition-table FILE)")?;
                }
                Ok(())
            }
            PartitionError::NoSuchLabel { label } => {
                write!(f, "the partition table has no partition named \"{label}\"")
            }
            PartitionError::DuplicateLabel { label } => write!(
                f,
                "the partition table names \"{label}\" more than once; refusing to guess which to erase"
            ),
            PartitionError::MalformedRow { label, fields } => write!(
                f,
                "the row of \"{label}\" has {fields} fields; a partition row needs at least {MIN_FIELDS} (name, type, subtype, offset, size)"
            ),
            PartitionError::Misplaced {
                label,
                offset,
                size,
                expected,
            } => write!(
                f,
                "partition \"{label}\" is at offset \"{}\" size \"{}\" in the table, but {expected} was expected; refusing to erase",
                safe(offset),
                safe(size)
            ),
            PartitionError::BadNumber {
                label,
                field,
                value,
            } => write!(
                f,
                "partition \"{label}\" has {field} \"{}\", which cannot be erased: write an explicit 0x-hex or decimal value (blank, K/M suffixes and non-numbers are refused)",
                safe(value)
            ),
            PartitionError::ZeroSize { label } => {
                write!(
                    f,
                    "partition \"{label}\" has size 0; refusing to erase nothing"
                )
            }
            PartitionError::Unaligned {
                label,
                field,
                value,
            } => write!(
                f,
                "partition \"{label}\" has {field} {value:#x}, which is not a multiple of {FLASH_SECTOR:#x}; espflash erase-region needs 4 KiB alignment"
            ),
            PartitionError::PastEnd {
                label,
                offset,
                size,
            } => write!(
                f,
                "partition \"{label}\" (offset {offset:#x}, size {size:#x}) ends past {:#x}; offset + size must fit in 32 bits for espflash erase-region, refusing to erase",
                u32::MAX
            ),
        }
    }
}

impl std::error::Error for PartitionError {}

/// The offset and size fields of a partition row, exactly as written in the table.
#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub offset: String,
    pub size: String,
}

/// espflash `erase-region` requires 4 KiB-aligned addresses and sizes.
const FLASH_SECTOR: u64 = 0x1000;

/// The numbers to erase, parsed once from a [`Row`]; the guard, the argv and the success
/// message all use these, so nothing re-reads the table text.
#[derive(Debug, PartialEq, Eq)]
pub struct Region {
    pub offset: u64,
    pub size: u64,
}

/// A number from `0x` + at least one hex digit, or plain decimal digits; nothing else.
/// No sign, no `K`/`M` suffix, no whitespace; overflow of `u64` is an error.
pub fn parse_number(text: &str) -> Result<u64, String> {
    let (digits, radix) = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        Some(hex) => (hex, 16),
        None => (text, 10),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return Err(format!(
            "\"{text}\" is not a number: use decimal or 0x-hex digits only (no sign, suffix or spaces)"
        ));
    }
    u64::from_str_radix(digits, radix).map_err(|_| format!("\"{text}\" does not fit in 64 bits"))
}

/// Split one CSV line on commas, honouring double-quoted fields (`""` is a literal quote).
fn split_fields(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => fields.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    fields.push(cur.trim().to_string());
    fields
}

/// The single row named `label` (exact, case-sensitive match on field 0).
pub fn locate(table: &str, label: &str) -> Result<Row, PartitionError> {
    let mut hits: Vec<Vec<String>> = table
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.is_empty() && !t.starts_with('#')
        })
        .map(split_fields)
        .filter(|f| f.first().is_some_and(|n| n == label))
        .collect();
    let label = label.to_string();
    match hits.len() {
        0 => Err(PartitionError::NoSuchLabel { label }),
        1 => {
            let mut row = hits.remove(0);
            if row.len() < MIN_FIELDS {
                return Err(PartitionError::MalformedRow {
                    label,
                    fields: row.len(),
                });
            }
            let size = row.swap_remove(4);
            let offset = row.swap_remove(3);
            Ok(Row { offset, size })
        }
        _ => Err(PartitionError::DuplicateLabel { label }),
    }
}

/// Parse a row into a [`Region`], or refuse: unparseable values (blank, `24K`, junk), zero
/// size, values not on a 4 KiB boundary, or an end (offset + size) above `u32::MAX`.
/// An end of exactly 2^32 is refused on purpose: espflash takes 32-bit address and size, and
/// keeping their sum in 32 bits too rules out a wrap; no ESP flash reaches 4 GiB anyway.
pub fn resolve(label: &str, row: &Row) -> Result<Region, PartitionError> {
    let num = |field: &'static str, value: &str| {
        parse_number(value).map_err(|_| PartitionError::BadNumber {
            label: label.to_string(),
            field,
            value: value.to_string(),
        })
    };
    let offset = num("offset", &row.offset)?;
    let size = num("size", &row.size)?;
    if size == 0 {
        return Err(PartitionError::ZeroSize {
            label: label.to_string(),
        });
    }
    for (field, value) in [("offset", offset), ("size", size)] {
        if value % FLASH_SECTOR != 0 {
            return Err(PartitionError::Unaligned {
                label: label.to_string(),
                field,
                value,
            });
        }
    }
    match offset.checked_add(size) {
        Some(end) if end <= u64::from(u32::MAX) => Ok(Region { offset, size }),
        _ => Err(PartitionError::PastEnd {
            label: label.to_string(),
            offset,
            size,
        }),
    }
}

/// Refuse unless the region is exactly `want_offset` and `want_size`. `row` is only used to
/// show the values as the table writes them.
pub fn check_guard(
    label: &str,
    row: &Row,
    region: &Region,
    want_offset: u64,
    want_size: u64,
) -> Result<(), PartitionError> {
    if region.offset == want_offset && region.size == want_size {
        Ok(())
    } else {
        Err(PartitionError::Misplaced {
            label: label.to_string(),
            offset: row.offset.clone(),
            size: row.size.clone(),
            expected: format!("offset {want_offset:#x} size {want_size:#x}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "# Name, Type, SubType, Offset, Size, Flags\n\
\n\
   # indented comment\n\
nvs,      data, nvs,     0x9000,  0x6000,\n\
nvs_keys, data, nvs_keys,0xf000,  0x1000,\n\
\"phy init\", data, phy, 0x10000, 0x1000,\n\
factory,  app,  factory, 0x20000, 1M,\n";

    #[test]
    fn numbers() {
        assert_eq!(parse_number("0x9000"), Ok(0x9000));
        assert_eq!(parse_number("0XfF"), Ok(255));
        assert_eq!(parse_number("36864"), Ok(36864));
        for bad in [
            "", "0x", "24K", "1M", "-1", "+1", " 1", "1 ", "0x1g", "abc", "1_0",
        ] {
            assert!(parse_number(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parse_number("0xffffffffffffffff"), Ok(u64::MAX));
        assert!(parse_number("0x10000000000000000").is_err());
        assert!(parse_number("18446744073709551616").is_err());
    }

    #[test]
    fn finds_row_skipping_comments_and_blanks() {
        let row = locate(TABLE, "nvs").unwrap();
        assert_eq!(row.offset, "0x9000");
        assert_eq!(row.size, "0x6000");
    }

    #[test]
    fn nvs_does_not_match_nvs_keys() {
        assert_eq!(locate(TABLE, "nvs_keys").unwrap().offset, "0xf000");
        assert!(matches!(
            locate("nvs_keys, data, nvs_keys, 0xf000, 0x1000,\n", "nvs"),
            Err(PartitionError::NoSuchLabel { .. })
        ));
    }

    #[test]
    fn label_match_is_case_sensitive() {
        assert!(matches!(
            locate(TABLE, "NVS"),
            Err(PartitionError::NoSuchLabel { .. })
        ));
    }

    #[test]
    fn quoted_fields_and_commas() {
        assert_eq!(locate(TABLE, "phy init").unwrap().size, "0x1000");
        let t = "\"a,b\", data, nvs, 0x1000, 0x2000\n";
        assert_eq!(locate(t, "a,b").unwrap().offset, "0x1000");
    }

    #[test]
    fn duplicate_is_refused() {
        let t = "nvs, data, nvs, 0x9000, 0x6000\nnvs, data, nvs, 0xa000, 0x1000\n";
        assert!(matches!(
            locate(t, "nvs"),
            Err(PartitionError::DuplicateLabel { .. })
        ));
    }

    #[test]
    fn short_row_is_malformed() {
        assert_eq!(
            locate("nvs, data, nvs, 0x9000\n", "nvs"),
            Err(PartitionError::MalformedRow {
                label: "nvs".into(),
                fields: 4
            })
        );
    }

    fn row(o: &str, s: &str) -> Row {
        Row {
            offset: o.into(),
            size: s.into(),
        }
    }

    #[test]
    fn guard_accepts_hex_and_decimal() {
        let r = row("0x9000", "0x6000");
        let region = resolve("nvs", &r).unwrap();
        assert!(check_guard("nvs", &r, &region, 0x9000, 0x6000).is_ok());
        assert!(check_guard("nvs", &r, &region, 36864, 24576).is_ok());
    }

    #[test]
    fn guard_refuses_mismatch() {
        let r = row("0x9000", "0x6000");
        let region = resolve("nvs", &r).unwrap();
        for (o, s) in [(0x9001, 0x6000), (0x9000, 0x5000)] {
            let err = check_guard("nvs", &r, &region, o, s).unwrap_err();
            assert!(matches!(err, PartitionError::Misplaced { .. }));
        }
    }

    #[test]
    fn resolve_parses_hex_and_decimal() {
        assert_eq!(
            resolve("nvs", &row("0x9000", "24576")),
            Ok(Region {
                offset: 0x9000,
                size: 0x6000
            })
        );
    }

    #[test]
    fn resolve_refuses_blank_suffixed_and_junk() {
        for (o, s) in [
            ("", "0x6000"),
            ("0x9000", "24K"),
            ("0x9000", "1M"),
            ("0x9000x", "0x6000"),
            ("0x9000", "99999999999999999999"),
        ] {
            let err = resolve("nvs", &row(o, s)).unwrap_err();
            assert!(
                matches!(err, PartitionError::BadNumber { .. }),
                "{o:?} {s:?}"
            );
        }
    }

    #[test]
    fn resolve_refuses_zero_size() {
        assert!(matches!(
            resolve("nvs", &row("0x9000", "0")),
            Err(PartitionError::ZeroSize { .. })
        ));
    }

    #[test]
    fn resolve_refuses_unaligned() {
        assert!(matches!(
            resolve("nvs", &row("0x9100", "0x6000")),
            Err(PartitionError::Unaligned {
                field: "offset",
                ..
            })
        ));
        assert!(matches!(
            resolve("nvs", &row("0x9000", "0x6100")),
            Err(PartitionError::Unaligned { field: "size", .. })
        ));
    }

    #[test]
    fn resolve_refuses_end_beyond_u32_and_overflow() {
        assert!(resolve("x", &row("0xfffff000", "0x1000")).is_err());
        assert!(resolve("x", &row("0xffffe000", "0x1000")).is_ok());
        assert!(matches!(
            resolve("x", &row("0xfffffffffffff000", "0x2000")),
            Err(PartitionError::PastEnd { .. })
        ));
    }

    #[test]
    fn locating_does_not_parse_numbers() {
        // factory has size "1M": locating it is fine; only resolve parses numbers.
        assert_eq!(locate(TABLE, "factory").unwrap().size, "1M");
    }
}

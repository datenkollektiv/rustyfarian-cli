//! The portal PSK record and the secret type that holds a PSK.
//!
//! Copied from `rustyfarian-rgb-clock` `crates/clock-pure/src/portal_psk.rs`
//! (`encode_psk_record`, `parse_psk_record`, CRC-32); keep the two in step. The firmware parses
//! what this module writes, so the layout is a contract.
//!
//! | Bytes   | Field                                         |
//! |:--------|:----------------------------------------------|
//! | 0..4    | magic `RCPK`                                  |
//! | 4       | version (`1`)                                 |
//! | 5       | PSK length (8 to 63)                          |
//! | 6..8    | reserved, zero                                |
//! | 8..72   | PSK bytes, zero-padded to 64                  |
//! | 72..76  | CRC-32 (IEEE) over bytes 0..72, little-endian |
//!
//! The record sits at the start of a 4096-byte flash sector; the rest is `0xFF` (erased flash).
//!
//! Errors never carry key bytes, and [`Psk`] has a redacting `Debug`, no `Display` and no `Clone`.

use std::fmt;

/// Record length in bytes.
pub(crate) const RECORD_LEN: usize = 76;
/// The `portal_psk` partition is one flash sector.
pub(crate) const SECTOR_LEN: usize = 4096;
const MAGIC: [u8; 4] = *b"RCPK";
const VERSION: u8 = 1;
const MIN_PSK_LEN: usize = 8;
const MAX_PSK_LEN: usize = 63;
const PSK_FIELD_LEN: usize = 64;
const PSK_START: usize = 8;
const CRC_START: usize = PSK_START + PSK_FIELD_LEN;

/// Length of a generated PSK.
pub(crate) const GENERATED_LEN: usize = 24;
const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
/// Bytes at or above this would favour the first characters (256 is not a multiple of 62).
const REJECT_FROM: u8 = 248;

/// Why a PSK or a record was rejected. Carries no key material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PskRecordError {
    TooShort,
    BadMagic,
    BadVersion,
    BadLength,
    BadCrc,
    BadChar,
    BadSpace,
    BadPadding,
}

impl fmt::Display for PskRecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TooShort => "PSK record too short",
            Self::BadMagic => "PSK record magic mismatch",
            Self::BadVersion => "PSK record version unsupported",
            Self::BadLength => "PSK length must be 8 to 63 bytes",
            Self::BadCrc => "PSK record CRC mismatch",
            Self::BadChar => "PSK must be printable ASCII (0x20 to 0x7E)",
            Self::BadSpace => "PSK must not start or end with a space",
            Self::BadPadding => "PSK record reserved or padding bytes not zero",
        })
    }
}

impl std::error::Error for PskRecordError {}

/// A portal PSK. Redacted in `Debug`, no `Display`, no `Clone`: the value leaves only through
/// [`Psk::expose`].
pub(crate) struct Psk(String);

impl fmt::Debug for Psk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Psk(***)")
    }
}

impl Psk {
    /// Wraps a PSK after the record's own validation (8 to 63 printable ASCII bytes, no
    /// leading or trailing space).
    pub(crate) fn new(value: String) -> Result<Psk, PskRecordError> {
        validate(value.as_bytes())?;
        Ok(Psk(value))
    }

    /// A fresh PSK from the operating system's random source.
    pub(crate) fn generate() -> Result<Psk, getrandom::Error> {
        Psk::generate_with(getrandom::fill)
    }

    /// Rejection sampling over the 62 alphanumerics: a byte of 248 or more is dropped, so
    /// every character is equally likely.
    fn generate_with(
        mut fill: impl FnMut(&mut [u8]) -> Result<(), getrandom::Error>,
    ) -> Result<Psk, getrandom::Error> {
        let mut out = String::with_capacity(GENERATED_LEN);
        let mut buf = [0u8; 32];
        while out.len() < GENERATED_LEN {
            fill(&mut buf)?;
            for &b in buf.iter().filter(|&&b| b < REJECT_FROM) {
                if out.len() < GENERATED_LEN {
                    out.push(char::from(ALPHABET[usize::from(b) % ALPHABET.len()]));
                }
            }
        }
        Ok(Psk(out))
    }

    /// The clear text. Keep it away from argv, environment, logs and `Debug`.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

/// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn validate(psk: &[u8]) -> Result<(), PskRecordError> {
    if !(MIN_PSK_LEN..=MAX_PSK_LEN).contains(&psk.len()) {
        return Err(PskRecordError::BadLength);
    }
    if psk.iter().any(|b| !(0x20..=0x7E).contains(b)) {
        return Err(PskRecordError::BadChar);
    }
    if psk.first() == Some(&b' ') || psk.last() == Some(&b' ') {
        return Err(PskRecordError::BadSpace);
    }
    Ok(())
}

/// The 76-byte record for `psk`.
pub(crate) fn encode(psk: &Psk) -> Result<[u8; RECORD_LEN], PskRecordError> {
    let bytes = psk.0.as_bytes();
    validate(bytes)?;
    let mut rec = [0u8; RECORD_LEN];
    rec[..4].copy_from_slice(&MAGIC);
    rec[4] = VERSION;
    rec[5] = u8::try_from(bytes.len()).map_err(|_| PskRecordError::BadLength)?;
    rec[PSK_START..PSK_START + bytes.len()].copy_from_slice(bytes);
    let crc = crc32(&rec[..CRC_START]);
    rec[CRC_START..].copy_from_slice(&crc.to_le_bytes());
    Ok(rec)
}

/// The whole `portal_psk` sector: the record, then `0xFF`.
pub(crate) fn sector(psk: &Psk) -> Result<[u8; SECTOR_LEN], PskRecordError> {
    let mut out = [0xFFu8; SECTOR_LEN];
    out[..RECORD_LEN].copy_from_slice(&encode(psk)?);
    Ok(out)
}

/// Reads the PSK from a record or from a whole sector (only the first 76 bytes count).
pub(crate) fn parse(raw: &[u8]) -> Result<Psk, PskRecordError> {
    let rec = raw.get(..RECORD_LEN).ok_or(PskRecordError::TooShort)?;
    if rec[..4] != MAGIC {
        return Err(PskRecordError::BadMagic);
    }
    if rec[4] != VERSION {
        return Err(PskRecordError::BadVersion);
    }
    let mut stored = [0u8; 4];
    stored.copy_from_slice(&rec[CRC_START..]);
    if u32::from_le_bytes(stored) != crc32(&rec[..CRC_START]) {
        return Err(PskRecordError::BadCrc);
    }
    let len = usize::from(rec[5]);
    if !(MIN_PSK_LEN..=MAX_PSK_LEN).contains(&len) {
        return Err(PskRecordError::BadLength);
    }
    if rec[6] != 0 || rec[7] != 0 {
        return Err(PskRecordError::BadPadding);
    }
    let (psk, pad) = rec[PSK_START..CRC_START].split_at(len);
    if pad.iter().any(|&b| b != 0) {
        return Err(PskRecordError::BadPadding);
    }
    validate(psk)?;
    let text = std::str::from_utf8(psk).map_err(|_| PskRecordError::BadChar)?;
    Ok(Psk(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "abcdEFGH1234";

    fn psk(s: &str) -> Psk {
        Psk::new(s.to_owned()).unwrap()
    }

    fn good() -> [u8; RECORD_LEN] {
        encode(&psk(GOOD)).unwrap()
    }

    fn refresh_crc(rec: &mut [u8; RECORD_LEN]) {
        let crc = crc32(&rec[..CRC_START]);
        rec[CRC_START..].copy_from_slice(&crc.to_le_bytes());
    }

    /// Written out by hand from the layout; the CRC was computed with gzip, not this code.
    fn golden() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"RCPK"); // magic
        v.extend_from_slice(&[0x01, 0x0c, 0x00, 0x00]); // version 1, length 12, reserved
        v.extend_from_slice(b"abcdEFGH1234"); // 61 62 63 64 45 46 47 48 31 32 33 34
        v.extend_from_slice(&[0u8; 52]); // zero padding to 64
        v.extend_from_slice(&[0x77, 0xa4, 0x60, 0x47]); // CRC-32 0x4760a477, little-endian
        v
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn encode_matches_the_golden_bytes() {
        assert!(good().as_slice() == golden().as_slice());
        let s = sector(&psk(GOOD)).unwrap();
        assert_eq!(s.len(), 4096);
        assert!(s[..RECORD_LEN] == *golden().as_slice());
        assert!(s[RECORD_LEN..].iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn round_trip_record_and_sector() {
        assert!(parse(&good()).unwrap().expose() == GOOD);
        let s = sector(&psk(GOOD)).unwrap();
        assert!(parse(&s).unwrap().expose() == GOOD);
    }

    #[test]
    fn erased_zeroed_and_short_flash_rejected() {
        assert_eq!(
            parse(&[0xFF; RECORD_LEN]).unwrap_err(),
            PskRecordError::BadMagic
        );
        assert_eq!(
            parse(&[0x00; RECORD_LEN]).unwrap_err(),
            PskRecordError::BadMagic
        );
        assert_eq!(
            parse(&good()[..RECORD_LEN - 1]).unwrap_err(),
            PskRecordError::TooShort
        );
        assert_eq!(parse(&[]).unwrap_err(), PskRecordError::TooShort);
    }

    #[test]
    fn bad_header_fields() {
        let mut rec = good();
        rec[0] = b'X';
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadMagic);
        let mut rec = good();
        rec[4] = 2;
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadVersion);
        let mut rec = good();
        rec[PSK_START] ^= 1;
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadCrc);
    }

    #[test]
    fn length_boundaries() {
        for (n, ok) in [(7, false), (8, true), (63, true), (64, false)] {
            assert_eq!(Psk::new("a".repeat(n)).is_ok(), ok, "len {n}");
        }
        let mut rec = good();
        rec[5] = 64;
        refresh_crc(&mut rec);
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadLength);
        rec[5] = 7;
        refresh_crc(&mut rec);
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadLength);
    }

    #[test]
    fn character_rules() {
        let err = |s: &str| Psk::new(s.to_owned()).unwrap_err();
        assert_eq!(err("abcd\u{1}efgh"), PskRecordError::BadChar);
        assert_eq!(err("abcd\u{7f}efgh"), PskRecordError::BadChar);
        assert_eq!(err("abcd\u{e9}efgh"), PskRecordError::BadChar);
        assert_eq!(err(" abcdefgh"), PskRecordError::BadSpace);
        assert_eq!(err("abcdefgh "), PskRecordError::BadSpace);
        assert!(Psk::new("abcd efgh".to_owned()).is_ok());
        let mut rec = good();
        rec[PSK_START] = 0x01;
        refresh_crc(&mut rec);
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadChar);
        let mut rec = good();
        rec[PSK_START] = b' ';
        refresh_crc(&mut rec);
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadSpace);
    }

    #[test]
    fn nonzero_padding_and_reserved_rejected() {
        let mut rec = good();
        rec[CRC_START - 1] = 1;
        refresh_crc(&mut rec);
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadPadding);
        let mut rec = good();
        rec[6] = 1;
        refresh_crc(&mut rec);
        assert_eq!(parse(&rec).unwrap_err(), PskRecordError::BadPadding);
    }

    #[test]
    fn errors_and_debug_carry_no_key() {
        let err = Psk::new(" secretvalue".to_owned()).unwrap_err();
        let text = format!("{err} {err:?}");
        assert!(!text.contains("secretvalue"));
        let p = psk("secretvalue");
        let dbg = format!("{p:?} {:?}", Some(&p));
        assert!(!dbg.contains("secretvalue"));
        assert!(dbg.contains("***"));
    }

    #[test]
    fn generated_psk_has_the_alphabet_and_length() {
        for _ in 0..50 {
            let p = Psk::generate().unwrap();
            assert_eq!(p.expose().len(), GENERATED_LEN);
            assert!(p.expose().bytes().all(|b| b.is_ascii_alphanumeric()));
            assert!(encode(&p).is_ok());
        }
        // Two draws differ (a collision has probability 62^-24).
        assert!(Psk::generate().unwrap().expose() != Psk::generate().unwrap().expose());
    }

    #[test]
    fn generator_rejects_bytes_from_248_up() {
        // 247 is the last byte kept (247 % 62 = 61, '9'); 248..=255 must never be used.
        let mut calls = 0;
        let p = Psk::generate_with(|buf| {
            calls += 1;
            for (i, b) in buf.iter_mut().enumerate() {
                *b = if i % 2 == 0 { 255 } else { 247 };
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(p.expose(), "9".repeat(GENERATED_LEN));
        assert_eq!(calls, 2, "16 usable bytes per fill of 32");

        // Every kept byte maps onto the alphabet in order.
        let p = Psk::generate_with(|buf| {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = u8::try_from(i).unwrap();
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(p.expose(), "ABCDEFGHIJKLMNOPQRSTUVWX");
    }

    #[test]
    fn generator_reports_a_getrandom_failure() {
        let err = Psk::generate_with(|_| Err(getrandom::Error::UNSUPPORTED));
        assert!(err.is_err());
    }
}

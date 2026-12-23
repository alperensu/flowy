//! Text decoding for untrusted playlist files: UTF-8 (with or without BOM), UTF-16 LE/BE
//! (BOM, or detected from the NUL pattern) and Windows-1254 as the fallback for text that
//! is not valid UTF-8 (Turkish Windows programs). Binary data is refused.

use super::FileError;
use crate::{cap_text, is_unsafe_text_char};

/// Windows-1254 code points for 0x80..=0x9F (`\u{FFFD}` = undefined).
const CP1254_HIGH: [char; 32] = [
    '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}', '\u{FFFD}', '\u{FFFD}',
    '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{FFFD}', '\u{FFFD}', '\u{0178}',
];

fn cp1254(b: u8) -> char {
    match b {
        0x80..=0x9F => CP1254_HIGH[(b - 0x80) as usize],
        0xD0 => '\u{011E}',
        0xDD => '\u{0130}',
        0xDE => '\u{015E}',
        0xF0 => '\u{011F}',
        0xFD => '\u{0131}',
        0xFE => '\u{015F}',
        _ => char::from(b),
    }
}

fn utf16(bytes: &[u8], big_endian: bool) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|p| {
        if big_endian {
            u16::from_be_bytes([p[0], p[1]])
        } else {
            u16::from_le_bytes([p[0], p[1]])
        }
    });
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

/// UTF-16 without a BOM: ASCII-heavy text has a zero byte in every second position. A few
/// characters of other blocks (`Ā` = 00 01) put a zero in the other position, so a small
/// minority there is tolerated (the guess is checked again by [`utf16_strict`]).
fn guess_utf16(bytes: &[u8]) -> Option<bool> {
    let head = &bytes[..bytes.len().min(512) & !1];
    if head.len() < 4 {
        return None;
    }
    let pairs = head.len() / 2;
    let even_zero = head.iter().step_by(2).filter(|&&b| b == 0).count();
    let odd_zero = head.iter().skip(1).step_by(2).filter(|&&b| b == 0).count();
    if odd_zero * 10 >= pairs * 3 && even_zero * 4 <= odd_zero {
        Some(false)
    } else if even_zero * 10 >= pairs * 3 && odd_zero * 4 <= even_zero {
        Some(true)
    } else {
        None
    }
}

/// Valid UTF-16 only: an unpaired surrogate means the guess was wrong.
fn utf16_strict(bytes: &[u8], big_endian: bool) -> Option<String> {
    let units = bytes.as_chunks::<2>().0.iter().map(|p| {
        if big_endian {
            u16::from_be_bytes([p[0], p[1]])
        } else {
            u16::from_le_bytes([p[0], p[1]])
        }
    });
    char::decode_utf16(units)
        .collect::<Result<String, _>>()
        .ok()
}

/// True for bytes of a UTF-16 text file (BOM).
pub(super) fn utf16_bom(head: &[u8]) -> Option<bool> {
    match head {
        [0xFF, 0xFE, ..] => Some(false),
        [0xFE, 0xFF, ..] => Some(true),
        _ => None,
    }
}

/// UTF-16 detection for the start of a file: `(big_endian, bytes to skip)`. A BOM decides;
/// without one the zero-byte pattern does. Used before the format is chosen, so UTF-16
/// text and UTF-16 XML (no BOM) reach the right reader.
pub(super) fn utf16_kind(head: &[u8]) -> Option<(bool, usize)> {
    if let Some(be) = utf16_bom(head) {
        return Some((be, 2));
    }
    let be = guess_utf16(head)?;
    // The sample must be valid UTF-16 (cut at an even length, a pair may be split).
    let n = head.len().min(512) & !3;
    utf16_strict(&head[..n], be).map(|_| (be, 0))
}

/// UTF-16 (BOM or guessed) bytes to UTF-8 bytes, BOM dropped.
pub(super) fn utf16_to_utf8(bytes: &[u8]) -> Option<Vec<u8>> {
    let (be, skip) = utf16_kind(bytes)?;
    Some(utf16(&bytes[skip..], be).into_bytes())
}

/// Decodes `bytes` to text. Errors: [`FileError::Binary`] for NUL bytes in non-UTF-16
/// data or many control characters.
pub(super) fn decode(bytes: &[u8]) -> Result<String, FileError> {
    let text = if let Some(be) = utf16_bom(bytes) {
        utf16(&bytes[2..], be)
    } else if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(rest).into_owned()
    } else if let Some(text) = guess_utf16(bytes).and_then(|be| utf16_strict(bytes, be)) {
        text
    } else {
        match std::str::from_utf8(bytes) {
            Ok(s) => s.to_owned(),
            Err(_) => {
                if bytes.contains(&0) {
                    return Err(FileError::Binary);
                }
                bytes.iter().map(|&b| cp1254(b)).collect()
            }
        }
    };
    // Binary guard on the decoded head: NUL or a high share of control characters.
    let mut total = 0usize;
    let mut bad = 0usize;
    for c in text.chars().take(64 * 1024) {
        total += 1;
        if c == '\0' || (c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{0C}')) {
            bad += 1;
        }
    }
    if bad > 0 && (text.contains('\0') || bad * 50 > total) {
        return Err(FileError::Binary);
    }
    Ok(text)
}

/// A display-safe field: invisible/bidi characters dropped, whitespace collapsed, capped.
pub(super) fn clean(s: &str) -> String {
    let filtered: String = s
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| !is_unsafe_text_char(c))
        .collect();
    cap_text(&filtered.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Longest track kept: 100 hours.
const MAX_DURATION_MS: u64 = 100 * 3600 * 1000;

/// How a bare number in a duration column is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DurationUnit {
    Millis,
    /// Seconds below 10 000, otherwise milliseconds (a column of unknown unit).
    Auto,
    /// Whole seconds (M3U `#EXTINF`).
    Seconds,
}

/// "3:45", "1:02:03", "225" (seconds), "225000" (ms) or "225.4" to milliseconds.
pub(super) fn parse_duration(s: &str, unit: DurationUnit) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() || s.len() > 16 {
        return None;
    }
    let ms = if s.contains(':') {
        let mut total: u64 = 0;
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() > 3 {
            return None;
        }
        for p in &parts {
            let whole = p.split('.').next()?;
            total = total
                .checked_mul(60)?
                .checked_add(whole.parse::<u64>().ok()?)?;
        }
        total.checked_mul(1000)?
    } else {
        let v: f64 = s.parse().ok()?;
        if !v.is_finite() || v <= 0.0 {
            return None;
        }
        let ms = match unit {
            DurationUnit::Millis => v,
            DurationUnit::Seconds => v * 1000.0,
            DurationUnit::Auto if v < 10_000.0 => v * 1000.0,
            DurationUnit::Auto => v,
        };
        ms as u64
    };
    (ms > 0 && ms <= MAX_DURATION_MS).then_some(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bom_and_utf16_and_cp1254() {
        assert_eq!(decode(b"\xEF\xBB\xBFabc").unwrap(), "abc");
        let mut le = vec![0xFF, 0xFE];
        for u in "Şarkı - ğ\n".encode_utf16() {
            le.extend(u.to_le_bytes());
        }
        assert_eq!(decode(&le).unwrap(), "Şarkı - ğ\n");
        let mut be = vec![0xFE, 0xFF];
        for u in "abc\u{1F3B5}".encode_utf16() {
            be.extend(u.to_be_bytes());
        }
        assert_eq!(decode(&be).unwrap(), "abc\u{1F3B5}");
        // BOM-less UTF-16 LE.
        let mut raw = vec![];
        for u in "Hello world".encode_utf16() {
            raw.extend(u.to_le_bytes());
        }
        assert_eq!(decode(&raw).unwrap(), "Hello world");
        // Windows-1254: "Işık" = 49 FE FD 6B
        assert_eq!(decode(&[0x49, 0xFE, 0xFD, 0x6B]).unwrap(), "Işık");
        assert_eq!(decode(&[0xDD, 0xD0, 0xDE]).unwrap(), "İĞŞ");
    }

    #[test]
    fn bomless_utf16_with_low_byte_zero_characters_is_still_utf16() {
        // "Ā" (U+0100) has a zero low byte: the old "no zero byte at all in the other
        // position" rule turned this into binary / Windows-1254 garbage.
        for be in [false, true] {
            let mut raw = vec![];
            for u in "Ā - Song\nBā - Other\n".encode_utf16() {
                raw.extend(if be { u.to_be_bytes() } else { u.to_le_bytes() });
            }
            assert_eq!(decode(&raw).unwrap(), "Ā - Song\nBā - Other\n", "be={be}");
            assert!(utf16_kind(&raw).is_some());
        }
        // Not UTF-16: an unpaired surrogate refuses the guess.
        let bad = [0x41, 0, 0x00, 0xD8, 0x42, 0, 0x43, 0];
        assert!(utf16_strict(&bad, false).is_none());
    }

    #[test]
    fn binary_is_refused_and_truncated_utf16_does_not_panic() {
        assert_eq!(
            decode(&[0, 1, 2, 3, 0xFF, 0xFE, 0, 0, 9, 9]),
            Err(FileError::Binary)
        );
        assert!(decode(&[0xFF, 0xFE, 0x41]).is_ok());
        assert!(decode(&[0xFE]).is_ok());
        assert!(decode(b"").is_ok());
    }

    #[test]
    fn durations() {
        use DurationUnit::*;
        assert_eq!(parse_duration("3:45", Auto), Some(225_000));
        assert_eq!(parse_duration("1:02:03", Auto), Some(3_723_000));
        assert_eq!(parse_duration("225", Auto), Some(225_000));
        assert_eq!(parse_duration("225000", Auto), Some(225_000));
        assert_eq!(parse_duration("225000", Millis), Some(225_000));
        assert_eq!(parse_duration("225", Seconds), Some(225_000));
        assert_eq!(parse_duration("-1", Seconds), None);
        assert_eq!(parse_duration("0", Auto), None);
        assert_eq!(parse_duration("abc", Auto), None);
        assert_eq!(parse_duration("9999999999999", Millis), None);
        assert_eq!(parse_duration("1:2:3:4", Auto), None);
    }

    #[test]
    fn clean_drops_invisible_and_caps() {
        assert_eq!(clean("  a\u{202E}b \u{200B} c\n"), "ab c");
        assert_eq!(clean(&"x".repeat(1000)).chars().count(), 300);
    }
}

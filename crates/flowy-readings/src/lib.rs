//! Pronunciation of lyrics: Japanese, Korean and Chinese in Latin letters. All of it is worked
//! out here, the lyrics are sent nowhere.
//!
//! The dictionaries are packed in the binary and unpacked by [`read`] only when the lyrics need
//! them; they are gone again when it returns (about 6 MB while it runs).
// Ported from Rustify (https://github.com/Davidonchik/rustify, commit 56326d4c), MIT License,
// Copyright (c) 2026 Rustify contributors. See THIRD_PARTY_NOTICES.md.

mod japanese;
mod latin;

use std::io::Read;

/// Largest unpacked dictionaries that are accepted (the real ones have 4.7 MB and 49 kB).
const JAPANESE_MAX: usize = 8 << 20;
const CHINESE_MAX: usize = 1 << 20;
/// Letters after which a Japanese line is read in parts, so that no line takes long.
const LONGEST: usize = 300;

fn unpack(packed: &[u8], max: usize) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    flate2::read::ZlibDecoder::new(packed)
        .take(max as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() <= max).then_some(data)
}

fn kanji(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '々' | '〆' | 'ヶ')
}
fn kana(c: char) -> bool {
    matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ') && !kanji(c)
}
fn hangul(c: char) -> bool {
    matches!(c, '가'..='힣')
}
/// Forms that only become the letters above once the text is composed.
fn decomposed(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{11ff}' | '\u{3131}'..='\u{318e}' | '\u{ff66}'..='\u{ffdc}')
}

/// Whether [`read`] has something to say about this line. Cheap: Latin, Cyrillic and other
/// lyrics cost one look at each letter.
pub fn has_reading(line: &str) -> bool {
    !line.is_ascii()
        && line
            .chars()
            .any(|c| c >= '\u{1100}' && (kanji(c) || kana(c) || hangul(c) || decomposed(c)))
}

/// Reads every line; a line that is already written in other letters, and one that cannot be
/// read, gives an empty string. This takes a moment, so it belongs on a thread of its own.
pub fn read(lines: &[String]) -> Vec<String> {
    read_with(lines, japanese::Dictionary::open, latin::Pinyin::open)
}

fn read_with(
    lines: &[String],
    japanese: impl FnOnce() -> Option<japanese::Dictionary>,
    pinyin: impl FnOnce() -> Option<latin::Pinyin>,
) -> Vec<String> {
    let nfkc = icu_normalizer::ComposingNormalizerBorrowed::new_nfkc();
    let lines: Vec<_> = lines
        .iter()
        .map(|l| has_reading(l).then(|| nfkc.normalize(l)))
        .collect();
    let any = |of: fn(char) -> bool| lines.iter().flatten().any(|l| l.contains(of));
    // Kanji alone may be Chinese, the lines around them tell. Between Korean lines they are
    // hanja, which are not read the Chinese way: they stay.
    let has_kana = any(kana);
    let japanese = has_kana.then(japanese).flatten();
    let pinyin = (!has_kana && any(kanji)).then(pinyin).flatten();
    let line = |line: &Option<std::borrow::Cow<'_, str>>| {
        let Some(line) = line else {
            return String::new();
        };
        let korean = line.contains(hangul);
        let mut out = if korean {
            latin::korean(line)
        } else {
            line.to_string()
        };
        if let Some(d) = &japanese
            && out.contains(|c| kana(c) || kanji(c))
        {
            out = japanese_line(d, &out);
        } else if let Some(p) = &pinyin
            && !korean
            && out.contains(kanji)
        {
            out = p.read(&out);
        }
        let out = out.trim();
        if out == line.trim() {
            String::new()
        } else {
            out.to_string()
        }
    };
    lines.iter().map(line).collect()
}

fn japanese_line(d: &japanese::Dictionary, mut line: &str) -> String {
    let mut out = String::new();
    while !line.is_empty() {
        let end = line.char_indices().nth(LONGEST).map_or(line.len(), |c| c.0);
        let (part, rest) = line.split_at(end);
        out.push_str(&japanese::romaji(part, &d.split(part)));
        line = rest;
    }
    out
}

#[cfg(test)]
mod tests;

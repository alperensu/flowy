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
/// Count repeated timed lines separately. Leave the remaining rows empty to keep them aligned.
const SONG_LIMIT: usize = 100_000;
const LINE_LIMIT: usize = 4_096;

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
    read_cancellable(lines, || false).expect("reading without cancellation")
}

/// Stop without returning partial results when the caller supersedes this song.
pub fn read_cancellable(lines: &[String], cancelled: impl Fn() -> bool) -> Option<Vec<String>> {
    read_with(
        lines,
        japanese::Dictionary::open,
        latin::Pinyin::open,
        cancelled,
    )
}

fn read_with(
    lines: &[String],
    japanese: impl FnOnce() -> Option<japanese::Dictionary>,
    pinyin: impl FnOnce() -> Option<latin::Pinyin>,
    cancelled: impl Fn() -> bool,
) -> Option<Vec<String>> {
    let nfkc = icu_normalizer::ComposingNormalizerBorrowed::new_nfkc();
    let mut remaining = SONG_LIMIT;
    let mut normalized = Vec::with_capacity(lines.len());
    let mut has_kana = false;
    let mut has_kanji = false;
    for line in lines {
        if cancelled() {
            return None;
        }
        let count = line.chars().take(remaining.min(LINE_LIMIT) + 1).count();
        if count > remaining {
            break;
        }
        remaining -= count;
        let line = (count <= LINE_LIMIT && has_reading(line)).then(|| nfkc.normalize(line));
        if let Some(text) = &line {
            has_kana |= text.contains(kana);
            has_kanji |= text.contains(kanji);
        }
        normalized.push(line);
    }
    // Kanji alone may be Chinese, the lines around them tell. Between Korean lines they are
    // hanja, which are not read the Chinese way: they stay.
    if cancelled() {
        return None;
    }
    let japanese = has_kana.then(japanese).flatten();
    let pinyin = (!has_kana && has_kanji).then(pinyin).flatten();
    let mut result = Vec::with_capacity(lines.len());
    for line in normalized {
        if cancelled() {
            return None;
        }
        let Some(line) = line else {
            result.push(String::new());
            continue;
        };
        let korean = line.contains(hangul);
        let mut out = if korean {
            latin::korean(&line)
        } else {
            line.to_string()
        };
        if let Some(d) = &japanese
            && out.contains(|c| kana(c) || kanji(c))
        {
            out = japanese_line(d, &out, &cancelled)?;
        } else if let Some(p) = &pinyin
            && !korean
            && out.contains(kanji)
        {
            out = p.read(&out);
        }
        let out = out.trim();
        result.push(if out == line.trim() {
            String::new()
        } else {
            out.to_string()
        });
    }
    result.resize_with(lines.len(), String::new);
    (!cancelled()).then_some(result)
}

fn japanese_line(
    d: &japanese::Dictionary,
    mut line: &str,
    cancelled: &impl Fn() -> bool,
) -> Option<String> {
    let mut out = String::new();
    while !line.is_empty() {
        if cancelled() {
            return None;
        }
        let end = line.char_indices().nth(LONGEST).map_or(line.len(), |c| c.0);
        let (part, rest) = line.split_at(end);
        out.push_str(&japanese::romaji(part, &d.split(part)));
        line = rest;
    }
    Some(out)
}

#[cfg(test)]
mod tests;

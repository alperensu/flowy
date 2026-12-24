//! The one text folding of personal search, for every script: what is typed, the user's songs,
//! provider results, artist weights and remembered choices all go through [`fold_search`].
//!
//! `normalize_name` stays as it is: its output is stored (hidden artists, statistics keys).

use std::borrow::Cow;

use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};

/// Accents of Latin, Greek and Cyrillic letters. The Japanese voicing marks are not here: か and
/// が are different letters.
fn is_accent(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// Fewest letters in a row that are a word written with its letters apart ("R E M").
const MIN_APART: usize = 3;

/// Letters of the scripts whose words are sometimes written with the letters apart. A single
/// Japanese or Korean character is a word or syllable of its own.
fn is_apart_letter(c: char) -> bool {
    matches!(c as u32,
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x370..=0x52F | 0x1E00..=0x1FFF
        | 0xFF21..=0xFF3A | 0xFF41..=0xFF5A)
        && c.is_alphabetic()
}

/// Joins letters written apart: "S E V M E M İ Ş  G İ B İ" to "SEVMEMİŞ GİBİ", "Y.M.C.A." to
/// "YMCA." A gap wider than the narrowest one of the run separates words. The second value says
/// that a run had no such gap, so any spaces between its words are lost.
fn join_apart(s: &str) -> (Cow<'_, str>, bool) {
    // The letters of the run: where each begins and ends, and the width of the gap before it.
    let mut run: Vec<(usize, usize, usize)> = Vec::new();
    let mut out = String::new();
    let mut copied = 0;
    let mut lost = false;
    let mut end_run = |run: &mut Vec<(usize, usize, usize)>| {
        if run.len() >= MIN_APART {
            let narrow = run[1..].iter().map(|l| l.2).min().unwrap_or(0);
            let mut spaced = false;
            out.push_str(&s[copied..run[0].0]);
            for (i, (from, to, gap)) in run.iter().enumerate() {
                if i > 0 && *gap > narrow {
                    out.push(' ');
                    spaced = true;
                }
                out.push_str(&s[*from..*to]);
                copied = *to;
            }
            lost |= !spaced;
        }
        run.clear();
    };
    let mut chars = s.char_indices().peekable();
    let mut gap = 0;
    while let Some((from, c)) = chars.next() {
        if c.is_alphanumeric() {
            let mut to = from + c.len_utf8();
            let mut alone = is_apart_letter(c);
            while let Some((i, n)) = chars.next_if(|(_, n)| n.is_alphanumeric() || is_accent(*n)) {
                alone &= is_accent(n);
                to = i + n.len_utf8();
            }
            if alone {
                run.push((from, to, gap));
            } else {
                end_run(&mut run);
            }
            gap = 0;
        } else if c.is_whitespace() {
            // En, em and ideographic spaces are wide by themselves.
            gap += if matches!(c, '\u{2000}'..='\u{2003}' | '\u{3000}') {
                2
            } else {
                1
            };
        } else if !matches!(c, '.' | '\u{B7}' | '\u{2022}' | '-' | '_' | '*') {
            end_run(&mut run);
        }
    }
    end_run(&mut run);
    if copied == 0 {
        return (Cow::Borrowed(s), false);
    }
    out.push_str(&s[copied..]);
    (Cow::Owned(out), lost)
}

/// Whether the text has a word written with its letters apart whose own spaces, if it had any,
/// cannot be told from the gaps: "S E V M E M İ Ş G İ B İ" folds to "sevmemisgibi".
pub(crate) fn loses_spaces(s: &str) -> bool {
    join_apart(s).1
}

/// Lower-case letters and digits without accents, words separated by single spaces. Composed
/// and decomposed forms of a text (and full-width letters, half-width kana) give the same
/// result: "Beyoncé" = "beyonce", "Самолёт" = "самолет", "İSTANBUL" = "istanbul". A word with
/// its letters written apart is one word: "R E M" and "R.E.M." = "rem".
pub(crate) fn fold_search(s: &str) -> String {
    let (joined, _) = join_apart(s);
    let s = joined.as_ref();
    let text: Cow<'_, str> = if s.is_ascii() {
        Cow::Borrowed(s)
    } else {
        let plain: String = DecomposingNormalizerBorrowed::new_nfkd()
            .normalize(s)
            .chars()
            .filter(|c| !is_accent(*c))
            .flat_map(|c| if c == 'ı' { 'i' } else { c }.to_lowercase())
            .filter(|c| !is_accent(*c))
            .collect();
        // Puts the Japanese voicing marks and Hangul syllables back together.
        Cow::Owned(
            ComposingNormalizerBorrowed::new_nfc()
                .normalize(&plain)
                .into_owned(),
        )
    };
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out.truncate(out.trim_end().len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composed_and_decomposed_texts_fold_alike_in_every_script() {
        let nfd = DecomposingNormalizerBorrowed::new_nfd();
        for (s, want) in [
            ("İSTANBUL ılık Şağ", "istanbul ilik sag"),
            ("Beyoncé", "beyonce"),
            ("Самолёт й", "самолет и"),
            ("ガラスの街", "ガラスの街"),
            ("  Mira  Solen!! ", "mira solen"),
            ("Ｍｉｒａ", "mira"),
            ("?!", ""),
        ] {
            assert_eq!(fold_search(s), want);
            assert_eq!(fold_search(&nfd.normalize(s)), want, "{s} (NFD)");
        }
        assert_ne!(fold_search("か"), fold_search("が"));
    }

    #[test]
    fn letters_written_apart_are_one_word() {
        let nfd = DecomposingNormalizerBorrowed::new_nfd();
        for (s, want) in [
            // The wider gap is the space between words.
            ("S E V M E M İ Ş  G İ B İ", "sevmemis gibi"),
            ("S E V M E M İ Ş\u{2003}G İ B İ", "sevmemis gibi"),
            ("S.E.V.M.E.M.İ.Ş G.İ.B.İ", "sevmemis gibi"),
            ("S E V M E M İ Ş G İ B İ", "sevmemisgibi"),
            ("S E V M E K Zor", "sevmek zor"),
            ("A B C", "abc"),
            ("Y.M.C.A.", "ymca"),
            ("R.E.M.", "rem"),
            ("R E M", "rem"),
            ("M I A", "mia"),
            ("Л О Д", "лод"),
            // Not spelled out: two letters, words, digits, other scripts, lists of letters.
            ("E T", "e t"),
            ("Mira S", "mira s"),
            ("Sen O Ben", "sen o ben"),
            ("1 2 3", "1 2 3"),
            ("A, B, C", "a b c"),
            ("か き く", "か き く"),
            ("나 너 우", "나 너 우"),
            ("夢 の 花", "夢 の 花"),
        ] {
            assert_eq!(fold_search(s), want, "{s}");
            assert_eq!(fold_search(&nfd.normalize(s)), want, "{s} (NFD)");
        }
    }
}

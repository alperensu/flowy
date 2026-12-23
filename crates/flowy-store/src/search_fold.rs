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

/// Lower-case letters and digits without accents, words separated by single spaces. Composed
/// and decomposed forms of a text (and full-width letters, half-width kana) give the same
/// result: "Beyoncé" = "beyonce", "Самолёт" = "самолет", "İSTANBUL" = "istanbul".
pub(crate) fn fold_search(s: &str) -> String {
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

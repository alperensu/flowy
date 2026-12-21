//! Text cleaning shared by the app and the LAN host: a remote device (or any user input)
//! must not be able to put control characters or bidirectional overrides into a playlist
//! name, a track title, a device label or a toast that the owner reads.

/// Control characters plus invisible/bidi formatting code points that can disguise text in a
/// UI (RTL override, marks, zero-width characters, ...). U+200C/U+200D (ZWNJ/ZWJ) stay: emoji
/// sequences and Persian text need them.
pub fn is_unsafe_text_char(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}' | '\u{200E}' | '\u{200F}'
            | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
}

/// Display text: unsafe characters are dropped (a tab is kept) and at most `max` characters
/// remain.
pub fn safe_text(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| *c == '\t' || !is_unsafe_text_char(*c))
        .take(max)
        .collect()
}

/// Longest playlist name, in characters.
pub const MAX_PLAYLIST_NAME_CHARS: usize = 100;

/// A playlist or folder name: cleaned, trimmed and cut to [`MAX_PLAYLIST_NAME_CHARS`];
/// `None` when nothing is left.
pub fn clean_playlist_name(s: &str) -> Option<String> {
    let cleaned = safe_text(s, usize::MAX);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(MAX_PLAYLIST_NAME_CHARS).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_characters_are_dropped() {
        assert_eq!(safe_text("a\u{202E}b\u{0007}c\u{200B}d", 10), "abcd");
        assert_eq!(safe_text("a\tb", 10), "a\tb");
        assert_eq!(safe_text("abcdef", 3), "abc");
        // Emoji joiners survive.
        assert_eq!(safe_text("👩\u{200D}🎤", 10), "👩\u{200D}🎤");
    }

    #[test]
    fn playlist_names_are_trimmed_and_bounded() {
        assert_eq!(clean_playlist_name("  Yol \u{202E}"), Some("Yol".into()));
        assert_eq!(clean_playlist_name(" \u{0001} "), None);
        assert_eq!(
            clean_playlist_name(&"x".repeat(300))
                .unwrap()
                .chars()
                .count(),
            MAX_PLAYLIST_NAME_CHARS
        );
    }
}

use crate::{LyricBeat, LyricGap};
use flowy_plugin_api::LyricsLine;
use slint::SharedString;

const STEP_MS: i64 = 100;
pub(super) const MAX_OFFSET_MS: i64 = i32::MAX as i64 / STEP_MS * STEP_MS;

pub(super) fn step_offset(offset: i64, direction: i32) -> i64 {
    (offset + i64::from(direction.signum()) * STEP_MS).clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS)
}

pub(super) fn offset_label(offset: i64) -> String {
    let sign = if offset < 0 {
        "−"
    } else if offset > 0 {
        "+"
    } else {
        ""
    };
    let ms = offset.unsigned_abs();
    format!("{sign}{},{:01} sn", ms / 1000, ms % 1000 / 100)
}

pub(super) fn adjusted_active_line(lines: &[LyricsLine], position: u64, offset: i64) -> i32 {
    // A positive offset delays the lyrics; a negative offset advances them.
    if offset > 0 && position < offset as u64 {
        return -1;
    }
    super::active_line(lines, position.saturating_add_signed(-offset))
}

pub(super) fn lyric_seek_position(start: u64, offset: i64) -> i32 {
    start.saturating_add_signed(offset).min(i32::MAX as u64) as i32
}

/// Slint'te ölçülecek parçanın sınırları bayt değil Unicode kod noktasıdır.
pub fn lyric_slice(text: SharedString, first: i32, last: i32) -> SharedString {
    let start = first.max(0) as usize;
    let count = last.max(first).max(0) as usize - start;
    text.chars()
        .skip(start)
        .take(count)
        .collect::<String>()
        .into()
}

/// Satır sonunu ölçerken bir sözcüğün ortasında kesmek, sözcüğü bir önceki
/// satıra sığdırabilir. Boşlukla ayrılan sözcüğü tamamla, Japonca gibi
/// karakterler arasından doğal olarak kırılan yazılarda sınırı koru.
pub fn lyric_prefix(text: SharedString, end: i32) -> SharedString {
    let end = end.max(0) as usize;
    let mut chars = text.chars();
    let mut prefix = chars.by_ref().take(end).collect::<String>();
    if prefix.ends_with(|c: char| c.is_alphanumeric() && c < '\u{3000}') {
        prefix.extend(chars.take_while(|c| !c.is_whitespace() && *c < '\u{3000}'));
    }
    prefix.into()
}

/// Gösterilen metin kırpılmış ve temizlenmiş olabilir. Zaman damgalarını
/// özgün satırdan, ölçüm sınırlarını ekrandaki metinden al.
fn displayed_index(line: &LyricsLine, index: usize) -> i32 {
    let leading = line.text.chars().count() - line.text.trim_start().chars().count();
    line.text
        .trim()
        .chars()
        .take(index.saturating_sub(leading))
        .filter(|c| !super::is_unsafe_char(*c))
        .take(super::PLAIN_LYRICS_MAX_LINE_CHARS)
        .count() as i32
}

pub(super) fn word_beat(line: &LyricsLine, position: u64, offset: i64) -> Option<LyricBeat> {
    let last = line.words.last()?;
    let pos = position.saturating_add_signed(-offset);
    let index = line.words.partition_point(|w| w.start_ms <= pos);
    if let Some(word) = index.checked_sub(1).and_then(|i| line.words.get(i))
        && pos < word.end_ms
    {
        let first = displayed_index(line, word.start_char);
        return Some(LyricBeat {
            first,
            last: displayed_index(line, word.end_char).max(first),
            start_ms: (word.start_ms.min(i32::MAX as u64) as i64 + offset)
                .clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            end_ms: lyric_seek_position(word.end_ms, offset),
        });
    }
    let held = if pos >= last.end_ms {
        displayed_index(line, usize::MAX)
    } else if index > 0 {
        displayed_index(line, line.words[index - 1].end_char)
    } else {
        0
    };
    Some(LyricBeat {
        first: held,
        last: held,
        ..Default::default()
    })
}

// Karaoke.fraction ile aynı satır tahmini. Aranın başlangıcı da bu süreyi kullanır.
fn estimated_span(line: &LyricsLine, next_start_ms: Option<u64>, duration_ms: u64) -> u64 {
    let chars = line.text.chars().count() as u64;
    next_start_ms
        .map(|next| next.saturating_sub(line.start_ms))
        .unwrap_or_else(|| {
            if duration_ms > line.start_ms {
                duration_ms - line.start_ms
            } else {
                4000
            }
        })
        .min((chars * 85).max(1200))
        .max(1)
}

/// Ara, söz zaman çizelgesinde ölçülür. Ofset yalnız görünür aralığı kaydırır.
pub(super) fn instrumental_gap(
    lines: &[LyricsLine],
    index: i32,
    position: u64,
    offset: i64,
    duration: u64,
) -> Option<LyricGap> {
    let (start, end, empty) = if index < 0 {
        (0, lines.first()?.start_ms, false)
    } else {
        let i = index as usize;
        let line = lines.get(i)?;
        let empty = line.text.trim().is_empty();
        let end = match lines.get(i + 1) {
            Some(next) => next.start_ms,
            None if empty => duration,
            None => return None,
        };
        let start = if empty {
            line.start_ms
        } else if let Some(last) = line.words.last() {
            last.end_ms
        } else {
            line.start_ms
                .saturating_add(estimated_span(line, Some(end), duration))
        };
        (start, end, empty)
    };
    if end.saturating_sub(start) < 6000 {
        return None;
    }
    let start_ms = lyric_seek_position(start, offset);
    let end_ms = lyric_seek_position(end, offset);
    if !(start_ms..end_ms).contains(&lyric_seek_position(position, 0)) {
        return None;
    }
    Some(LyricGap {
        start_ms,
        end_ms,
        shrink_ms: lyric_seek_position(end - 600, offset),
        empty,
    })
}

/// Satırdaki dolgunun kesirli Unicode kod noktası konumu.
/// Tüm zamanlar sözlerin zaman çizelgesinde, ofset uygulanmadan verilir.
pub fn line_fill(
    line: &LyricsLine,
    position_ms: u64,
    next_start_ms: Option<u64>,
    duration_ms: u64,
) -> f64 {
    let chars = line.text.chars().count();
    if line.words.is_empty() {
        let span = estimated_span(line, next_start_ms, duration_ms);
        let elapsed = position_ms.saturating_sub(line.start_ms).min(span);
        return chars as f64 * (elapsed as f64 / span as f64);
    }

    let mut filled = 0;
    for word in &line.words {
        if position_ms < word.start_ms {
            break;
        }
        let start = word.start_char.clamp(filled, chars);
        let end = word.end_char.clamp(start, chars);
        if position_ms < word.end_ms {
            let fraction =
                (position_ms - word.start_ms) as f64 / (word.end_ms - word.start_ms) as f64;
            return start as f64 + (end - start) as f64 * fraction;
        }
        filled = end;
    }
    if position_ms >= line.words.last().unwrap().end_ms {
        return chars as f64;
    }
    filled as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_uses_the_same_span_as_karaoke() {
        let mut line = LyricsLine {
            start_ms: 1000,
            text: "İz🌱a".into(),
            words: vec![],
        };
        let fill = |pos, next, duration| line_fill(&line, pos, next, duration);
        assert_eq!(fill(999, None, 0), 0.0);
        assert_eq!(fill(1600, None, 0), 2.0);
        assert_eq!(fill(1100, Some(1200), 0), 2.0);
        assert_eq!(fill(1100, None, 1200), 2.0);
        assert_eq!(fill(1001, Some(1000), 0), 4.0);
        assert_eq!(fill(u64::MAX, None, u64::MAX), 4.0);
        line.text = "x".repeat(100);
        assert_eq!(line_fill(&line, 3000, None, 1000), 50.0);
        assert_eq!(line_fill(&line, 5250, Some(20_000), 0), 50.0);
        line.text.clear();
        assert_eq!(line_fill(&line, 3000, None, 0), 0.0);
    }

    #[test]
    fn fill_interpolates_words_and_holds_through_gaps() {
        use flowy_plugin_api::LyricWord;
        let line = LyricsLine {
            start_ms: 1000,
            text: "İz  🌱e\u{301}".into(),
            words: vec![
                LyricWord {
                    start_char: 0,
                    end_char: 2,
                    start_ms: 1100,
                    end_ms: 1500,
                },
                LyricWord {
                    start_char: 4,
                    end_char: 7,
                    start_ms: 1700,
                    end_ms: 2000,
                },
            ],
        };
        let fill = |pos| line_fill(&line, pos, Some(1800), 0);
        assert_eq!(fill(1050), 0.0);
        assert_eq!(fill(1200), 0.5);
        assert_eq!(fill(1600), 2.0);
        assert_eq!(fill(1850), 5.5);
        assert_eq!(fill(2000), 7.0);
        assert_eq!(fill(u64::MAX), 7.0);
        let mut previous = 0.0;
        for pos in 0..=2100 {
            let value = fill(pos);
            assert!((previous..=7.0).contains(&value));
            previous = value;
        }
    }

    #[test]
    fn word_at_seek_uses_displayed_characters_and_offset() {
        let line = LyricsLine {
            start_ms: 1000,
            text: "  İşığı  夜明け  ".into(),
            words: vec![
                flowy_plugin_api::LyricWord {
                    start_char: 2,
                    end_char: 7,
                    start_ms: 1000,
                    end_ms: 2000,
                },
                flowy_plugin_api::LyricWord {
                    start_char: 9,
                    end_char: 12,
                    start_ms: 2500,
                    end_ms: 3000,
                },
            ],
        };
        let beat = word_beat(&line, 1750, 250).unwrap();
        assert_eq!(
            (beat.first, beat.last, beat.start_ms, beat.end_ms),
            (0, 5, 1250, 2250)
        );
        assert_eq!(line_fill(&line, 1500, None, 0), 4.5);
        let beat = word_beat(&line, 2400, 250).unwrap();
        assert_eq!((beat.first, beat.last), (5, 5));
        let beat = word_beat(&line, 2250, -500).unwrap();
        assert_eq!((beat.first, beat.last), (7, 10));
        assert_eq!(
            lyric_slice("İşığı  夜明け".into(), beat.first, beat.last),
            "夜明け"
        );
        assert_eq!(lyric_prefix("İşığı  夜明け".into(), 2), "İşığı");
        assert_eq!(lyric_prefix("İşığı  夜明け".into(), 8), "İşığı  夜");
        assert!(
            word_beat(
                &LyricsLine {
                    words: vec![],
                    ..line
                },
                2250,
                0
            )
            .is_none()
        );
    }

    #[test]
    fn gaps_follow_singing_empty_lines_and_song_changes() {
        let mut lines = vec![
            LyricsLine {
                start_ms: 6000,
                text: "İz".into(),
                words: vec![flowy_plugin_api::LyricWord {
                    start_char: 0,
                    end_char: 2,
                    start_ms: 6000,
                    end_ms: 8000,
                }],
            },
            LyricsLine {
                start_ms: 14000,
                text: " ".into(),
                words: vec![],
            },
            LyricsLine {
                start_ms: 20000,
                text: "ışık".into(),
                words: vec![],
            },
        ];
        let gap = |lines: &[LyricsLine], pos, offset| {
            let index = adjusted_active_line(lines, pos, offset);
            instrumental_gap(lines, index, pos, offset, 30000)
        };
        assert_eq!(gap(&lines, 0, 0).unwrap().end_ms, 6000);
        assert!(gap(&lines, 7999, 0).is_none());
        let active = gap(&lines, 8250, 250).unwrap();
        assert_eq!(
            (active.start_ms, active.shrink_ms, active.end_ms),
            (8250, 13650, 14250)
        );
        assert!(!active.empty);
        assert!(gap(&lines, 14000, 0).unwrap().empty);
        assert!(gap(&lines, 20000, 0).is_none());
        lines[1].start_ms -= 1;
        assert!(gap(&lines, 8000, 0).is_none());
        lines[0].words.clear();
        assert_eq!(gap(&lines, 7200, 0).unwrap().start_ms, 7200);
        lines[0].start_ms = 5999;
        assert!(gap(&lines, 0, 0).is_none());
        assert!(gap(&[], 8000, 0).is_none());
        assert!(gap(&lines[1..2], 25000, 0).unwrap().empty);
    }

    #[test]
    fn seek_and_highlight_follow_the_same_offset() {
        let lines = [
            LyricsLine {
                start_ms: 0,
                text: "a".into(),
                words: Vec::new(),
            },
            LyricsLine {
                start_ms: 1000,
                text: "b".into(),
                words: Vec::new(),
            },
        ];
        assert_eq!(adjusted_active_line(&lines, 499, 500), -1);
        assert_eq!(adjusted_active_line(&lines, 1499, 500), 0);
        assert_eq!(adjusted_active_line(&lines, 1500, 500), 1);
        assert_eq!(adjusted_active_line(&lines, 500, -500), 1);
        assert_eq!(lyric_seek_position(1000, 500), 1500);
        assert_eq!(lyric_seek_position(1000, -500), 500);
        assert_eq!(lyric_seek_position(100, -500), 0);
        assert_eq!(lyric_seek_position(u64::MAX, 500), i32::MAX);
        assert_eq!(step_offset(0, -1), -100);
        assert_eq!(step_offset(-100, 1), 0);
        assert_eq!(offset_label(-1500), "−1,5 sn");
    }
}

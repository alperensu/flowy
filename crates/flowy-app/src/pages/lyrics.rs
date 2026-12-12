use flowy_plugin_api::LyricsLine;

const STEP_MS: i64 = 500;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_and_highlight_follow_the_same_offset() {
        let lines = [
            LyricsLine {
                start_ms: 0,
                text: "a".into(),
            },
            LyricsLine {
                start_ms: 1000,
                text: "b".into(),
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
        assert_eq!(step_offset(0, -1), -500);
        assert_eq!(step_offset(-500, 1), 0);
        assert_eq!(offset_label(-1500), "−1,5 sn");
    }
}

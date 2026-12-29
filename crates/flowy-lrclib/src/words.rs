use flowy_plugin_api::{LyricWord, LyricsLine};
use serde::Deserialize;
use serde_saphyr::{Budget, Options};

use super::{MAX_BODY, MAX_LINE_CHARS, MAX_LINES};

const MAX_WORDS_PER_LINE: usize = 256;
const MAX_WORDS: usize = 10_000;
const MAX_CHARS: usize = 200_000;
const MAX_SPAN_MS: u64 = 30_000;
const MAX_START_MS: u64 = i32::MAX as u64;

#[derive(Deserialize)]
struct Document {
    lines: Vec<Line>,
}

#[derive(Deserialize)]
struct Line {
    text: String,
    start_ms: u64,
    end_ms: Option<i64>,
    words: Option<Vec<Word>>,
}

#[derive(Deserialize)]
struct Word {
    text: String,
    start_ms: i64,
    end_ms: Option<i64>,
}

pub(super) fn parse(yaml: &str) -> Option<Vec<LyricsLine>> {
    if yaml.len() > MAX_BODY {
        return None;
    }
    let mut budget = Budget::default();
    budget.max_depth = 12;
    budget.flow_nesting_limit = 12;
    budget.max_events = 120_000;
    budget.max_total_scalar_bytes = MAX_BODY;
    budget.max_documents = 1;
    budget.max_anchors = 0;
    budget.max_aliases = 0;
    budget.max_merge_keys = 0;
    let mut options = Options::default();
    options.budget = Some(budget);
    options.reject_unsupported_tags = true;
    let mut doc: Document = serde_saphyr::from_str_with_options(yaml, options).ok()?;
    if doc.lines.len() > MAX_LINES || !doc.lines.iter().any(|l| !l.text.trim().is_empty()) {
        return None;
    }
    let mut chars = 0;
    let mut words = 0;
    for line in &doc.lines {
        let count = line.text.chars().count();
        if count > MAX_LINE_CHARS || line.start_ms > MAX_START_MS {
            return None;
        }
        chars += count;
        if let Some(list) = &line.words {
            words += list.len();
            chars += list.iter().map(|w| w.text.chars().count()).sum::<usize>();
        }
        if words > MAX_WORDS || chars > MAX_CHARS {
            return None;
        }
    }
    doc.lines.sort_by_key(|l| l.start_ms);
    let mut lines = doc.lines.iter().peekable();
    let mut result = Vec::with_capacity(doc.lines.len());
    while let Some(line) = lines.next() {
        let next = lines.peek().map(|l| l.start_ms);
        result.push(LyricsLine {
            start_ms: line.start_ms,
            text: line.text.clone(),
            words: timed_words(line, next).unwrap_or_default(),
        });
    }
    Some(result)
}

pub(super) fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn timed_words(line: &Line, next: Option<u64>) -> Option<Vec<LyricWord>> {
    let words = line.words.as_ref()?;
    if words.is_empty() || words.len() > MAX_WORDS_PER_LINE {
        return None;
    }
    let limit = line.start_ms + MAX_SPAN_MS;
    // Açık bitiş, sonraki satırla örtüşebilir.
    let end = match line.end_ms {
        Some(ms) => u64::try_from(ms).ok()?,
        None => next
            .filter(|&ms| ms > line.start_ms)
            .unwrap_or(limit)
            .min(limit),
    };
    if end <= line.start_ms || end > limit || end > MAX_START_MS {
        return None;
    }
    let first = u64::try_from(words.first()?.start_ms).ok()?;
    let last = u64::try_from(words.last()?.start_ms).ok()?;
    if first < line.start_ms
        || last >= end
        || last.checked_sub(first)? < 100 * (words.len() - 1) as u64
    {
        return None;
    }

    let joined: String = words.iter().map(|w| w.text.as_str()).collect();
    if normalized(&joined) != normalized(&line.text) {
        return None;
    }
    // Boşlukların sayısı değişse de boşluk dışındaki kod noktaları bire bir eşleşir.
    let mut positions = line
        .text
        .chars()
        .enumerate()
        .filter(|(_, c)| !c.is_whitespace());
    let mut result = Vec::with_capacity(words.len());
    for (index, word) in words.iter().enumerate() {
        let start_ms = u64::try_from(word.start_ms).ok()?;
        let following = words.get(index + 1);
        let boundary = match following {
            Some(w) => u64::try_from(w.start_ms).ok()?,
            None => end,
        };
        if boundary > end || boundary < start_ms + 30 {
            return None;
        }
        let end_ms = match word.end_ms {
            Some(ms) => u64::try_from(ms).ok()?.min(boundary),
            None if following.is_none() && line.end_ms.is_none() => boundary.min(start_ms + 400),
            None => boundary,
        };
        if end_ms <= start_ms || word.end_ms.is_some_and(|ms| ms > end as i64) {
            return None;
        }
        let count = word.text.chars().filter(|c| !c.is_whitespace()).count();
        if count == 0 {
            return None;
        }
        let start_char = positions.next()?.0;
        let end_char = if count == 1 {
            start_char + 1
        } else {
            positions.nth(count - 2)?.0 + 1
        };
        result.push(LyricWord {
            start_char,
            end_char,
            start_ms,
            end_ms,
        });
    }
    Some(result)
}

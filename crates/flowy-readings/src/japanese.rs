//! Finds the most likely words of a Japanese text and how they are read.
// Ported from Rustify (https://github.com/Davidonchik/rustify, commit 56326d4c), MIT License,
// Copyright (c) 2026 Rustify contributors. See THIRD_PARTY_NOTICES.md.
use super::{kanji, latin::hiragana};

/// The costs in the file are divided by this.
const STEP: i32 = 64;
/// Follows the word before it without a space in Latin letters.
const JOINS: u8 = 1;
/// The same for short forms such as てる, but not for いる.
const JOINS_SHORT: u8 = 2;
/// The word after it follows without a space.
const OPENS: u8 = 4;
/// Contexts IPADIC gives to words that are in no dictionary.
const UNKNOWN_WORD: usize = 1285;
const UNKNOWN_DIGIT: usize = 1295;

/// IPADIC. The words are sorted, `at` and `reading_at` say where each one begins.
pub struct Dictionary {
    contexts: usize,
    spacing: Vec<u8>,
    /// Cost of a word of one context after a word of another.
    matrix: Vec<u8>,
    text: Vec<u8>,
    at: Vec<u32>,
    context: Vec<u16>,
    cost: Vec<i16>,
    /// Kana at the end of the word that are read as they are written.
    cut: Vec<u8>,
    readings: Vec<u8>,
    reading_at: Vec<u32>,
}
pub struct Token {
    pub start: usize,
    pub end: usize,
    /// Kana, where the word has kanji and is known.
    pub reading: Option<String>,
    joins: bool,
    opens: bool,
}
struct Node {
    start: usize,
    context: usize,
    cost: i32,
    before: usize,
    word: Option<usize>,
}

impl Dictionary {
    pub fn open() -> Option<Self> {
        Self::from_packed(include_bytes!("../data/japanese.bin"))
    }

    /// `None` when the data is damaged: everything `split` and `reading` index with is checked
    /// here, so they need no checks of their own.
    pub fn from_packed(packed: &[u8]) -> Option<Self> {
        let data = super::unpack(packed, super::JAPANESE_MAX)?;
        let mut rest = &data[..];
        let mut part = || {
            let (size, tail) = rest.split_first_chunk::<4>()?;
            let (part, tail) = tail.split_at_checked(u32::from_le_bytes(*size) as usize)?;
            rest = tail;
            Some(part)
        };
        let (spacing, matrix) = (part()?.to_vec(), part()?.to_vec());
        let (same, ends, mut tails) = (part()?, part()?, part()?);
        let (context, context_high) = (part()?, part()?);
        let (cost, cost_high) = (part()?, part()?);
        let (cut, readings) = (part()?.to_vec(), part()?.to_vec());
        let (contexts, words) = (spacing.len(), same.len());
        let sizes = [ends, context, context_high, cost, cost_high, &cut];
        if contexts <= UNKNOWN_DIGIT
            || contexts.checked_mul(contexts) != Some(matrix.len())
            || words == 0
            || sizes.iter().any(|s| s.len() != words)
        {
            return None;
        }
        let context: Vec<u16> = context
            .iter()
            .zip(context_high)
            .map(|(a, b)| u16::from_le_bytes([*a, *b]))
            .collect();
        if context.iter().any(|c| usize::from(*c) >= contexts) {
            return None;
        }
        let cost = cost
            .iter()
            .zip(cost_high)
            .map(|(a, b)| i16::from_le_bytes([*a, *b]))
            .collect();
        let (mut text, mut at, mut last) = (
            Vec::with_capacity(3 << 20),
            Vec::with_capacity(words + 1),
            0,
        );
        for (same, end) in same.iter().zip(ends) {
            let (from, same) = (text.len(), usize::from(*same));
            if same > from - last {
                return None;
            }
            text.extend_from_within(last..last + same);
            let (tail, next) = tails.split_at_checked(usize::from(*end))?;
            text.extend_from_slice(tail);
            (tails, last) = (next, from);
            at.push(u32::try_from(from).ok()?)
        }
        at.push(u32::try_from(text.len()).ok()?);
        let mut reading_at = vec![0];
        reading_at.extend(
            readings
                .iter()
                .enumerate()
                .filter(|b| *b.1 == 0)
                .map(|b| b.0 as u32 + 1),
        );
        if reading_at.len() != words + 1 || readings.last() != Some(&0) {
            return None;
        }
        Some(Self {
            contexts,
            spacing,
            matrix,
            text,
            at,
            context,
            cost,
            cut,
            readings,
            reading_at,
        })
    }
    fn word(&self, n: usize) -> &[u8] {
        &self.text[self.at[n] as usize..self.at[n + 1] as usize]
    }
    fn reading(&self, n: usize) -> Option<String> {
        let own = &self.readings[self.reading_at[n] as usize..self.reading_at[n + 1] as usize - 1];
        if own.is_empty() {
            return None;
        }
        let word = std::str::from_utf8(self.word(n)).ok()?;
        let kana = own.iter().map(|b| {
            if *b == 0x57 {
                'ー'
            } else {
                char::from_u32(0x3040 + *b as u32).unwrap_or('ー')
            }
        });
        let written = word.chars().count().checked_sub(self.cut[n] as usize)?;
        Some(kana.chain(word.chars().skip(written)).collect())
    }
    /// Words that `text` begins with: which, and how long they are.
    fn beginnings(&self, text: &str) -> Vec<(usize, usize)> {
        let (mut from, mut to) = (0, self.context.len());
        let mut out = Vec::new();
        for (i, c) in text.char_indices() {
            let end = i + c.len_utf8();
            let start = &text.as_bytes()[..end];
            let part = |from: usize, to: usize, before: &dyn Fn(&[u8]) -> bool| {
                let (mut a, mut b) = (from, to);
                while a < b {
                    let mid = (a + b) / 2;
                    if before(self.word(mid)) {
                        a = mid + 1
                    } else {
                        b = mid
                    }
                }
                a
            };
            from = part(from, to, &|w| w < start);
            to = part(from, to, &|w| w.starts_with(start));
            if from == to {
                break;
            }
            out.extend(
                (from..to)
                    .take_while(|n| self.word(*n).len() == end)
                    .map(|n| (n, end)),
            )
        }
        out
    }
    /// The words of `line` that fit together best.
    pub fn split(&self, line: &str) -> Vec<Token> {
        let mut nodes = vec![Node {
            start: 0,
            context: 0,
            cost: 0,
            before: 0,
            word: None,
        }];
        // Nodes that end at a byte.
        let mut ends: Vec<Vec<usize>> = vec![Vec::new(); line.len() + 1];
        ends[0].push(0);
        for (at, c) in line.char_indices() {
            if ends[at].is_empty() {
                continue;
            }
            let rest = &line[at..];
            let mut found: Vec<(usize, usize, i32, Option<usize>)> = self
                .beginnings(rest)
                .into_iter()
                .map(|(n, end)| (end, self.context[n] as usize, self.cost[n] as i32, Some(n)))
                .collect();
            unknown(rest, c, &mut found);
            for (end, context, cost, word) in found {
                let after = |n: &usize| {
                    let n = &nodes[*n];
                    n.cost + (self.matrix[n.context * self.contexts + context] as i8) as i32
                };
                let Some((before, cost_before)) =
                    ends[at].iter().map(|n| (*n, after(n))).min_by_key(|x| x.1)
                else {
                    continue;
                };
                nodes.push(Node {
                    start: at,
                    context,
                    cost: cost_before + cost,
                    before,
                    word,
                });
                ends[at + end].push(nodes.len() - 1)
            }
        }
        let close = |n: &usize| {
            nodes[*n].cost + (self.matrix[nodes[*n].context * self.contexts] as i8) as i32
        };
        let mut out = Vec::new();
        let mut end = line.len();
        let mut at = ends[end].iter().copied().min_by_key(close).unwrap_or(0);
        while at != 0 {
            let n = &nodes[at];
            let spacing = self.spacing[n.context];
            let short = spacing == JOINS_SHORT
                && line[n.start..].starts_with(['て', 'で', 'ち', 'じ', 'と', 'ど']);
            out.push(Token {
                start: n.start,
                end,
                reading: n.word.and_then(|w| self.reading(w)),
                joins: spacing == JOINS || short,
                opens: spacing == OPENS,
            });
            (end, at) = (n.start, n.before)
        }
        out.reverse();
        out
    }
}

/// Words that are in no dictionary, with their context and cost in IPADIC.
fn unknown(text: &str, first: char, found: &mut Vec<(usize, usize, i32, Option<usize>)>) {
    #[derive(PartialEq)]
    enum Kind {
        Kanji,
        Hiragana,
        Katakana,
        Digit,
        Letter,
        Space,
        Sign,
    }
    let kind = |c: char| match c {
        _ if kanji(c) => Kind::Kanji,
        'ぁ'..='ゟ' => Kind::Hiragana,
        'ァ'..='ヿ' | 'ｦ'..='ﾟ' => Kind::Katakana,
        c if c.is_numeric() => Kind::Digit,
        c if c.is_alphabetic() => Kind::Letter,
        c if c.is_whitespace() => Kind::Space,
        _ => Kind::Sign,
    };
    let own = kind(first);
    let all = text
        .char_indices()
        .find(|c| kind(c.1) != own)
        .map_or(text.len(), |c| c.0);
    let (context, cost) = match own {
        Kind::Kanji => (UNKNOWN_WORD, 11426),
        Kind::Hiragana => (UNKNOWN_WORD, 13069),
        Kind::Katakana => (UNKNOWN_WORD, 9461),
        Kind::Digit => (UNKNOWN_DIGIT, 27386),
        Kind::Letter => (UNKNOWN_WORD, 13398),
        Kind::Space => (9, 8903),
        Kind::Sign => (5, 4769),
    };
    if !found.is_empty() && own != Kind::Katakana {
        return;
    }
    let mut ends = vec![first.len_utf8()];
    if matches!(own, Kind::Kanji | Kind::Hiragana | Kind::Katakana) {
        ends.extend(
            text.char_indices()
                .nth(1)
                .filter(|c| c.0 < all)
                .map(|c| c.0 + c.1.len_utf8()),
        )
    }
    if !matches!(own, Kind::Kanji | Kind::Sign) {
        ends.push(all)
    }
    ends.dedup();
    found.extend(
        ends.into_iter()
            .map(|end| (end, context, cost / STEP, None)),
    )
}

/// The line in Latin letters.
pub fn romaji(line: &str, tokens: &[Token]) -> String {
    // These end with は or へ, which are read in another way as particles.
    const TOPICS: [&str; 10] = [
        "は",
        "では",
        "には",
        "とは",
        "ては",
        "または",
        "あるいは",
        "それでは",
        "こんにちは",
        "こんばんは",
    ];
    let mut kana = String::new();
    let mut open = true;
    for t in tokens {
        let word = &line[t.start..t.end];
        let mut read = t
            .reading
            .clone()
            .unwrap_or_else(|| word.chars().map(hiragana).collect());
        if word == "へ" {
            read = "え".into()
        } else if TOPICS.contains(&word) {
            read.pop();
            read.push('わ')
        }
        let sign = !word.starts_with(char::is_alphanumeric) && !word.starts_with('ー');
        let opening = word.ends_with(['「', '『', '（', '(', '"', '“']);
        if !(open || t.joins || sign && !opening || kana.ends_with(['っ', ' '])) {
            kana.push(' ')
        }
        open = t.opens || opening;
        kana.push_str(&read)
    }
    super::latin::kana(&kana)
}

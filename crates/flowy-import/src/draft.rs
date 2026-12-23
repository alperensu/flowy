//! An unfinished (or not yet saved) file import, so it can continue after a restart.
//!
//! A [`Draft`] holds the source songs and the outcome of every one that was matched so
//! far. Matching resumes with [`Draft::pending`] only; finished songs are never searched
//! again, and an outcome is stored by its source index, so applying the same outcome
//! twice changes nothing (idempotent). The playlist itself is created once, together with
//! the removal of the draft (see `Store::create_import_playlist`).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::{FailKind, ImportItem, ImportResult, MatchOutcome, SourceKind, SourceTrack};

/// Newest format written; older/newer ones are dropped on load.
pub const DRAFT_VERSION: u32 = 1;
/// A draft whose JSON is larger than this is not saved (the import still works).
pub const MAX_DRAFT_BYTES: usize = 24 * 1024 * 1024;

/// A review decision of the user, kept with the draft so a restart does not lose it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SavedPick {
    Undecided,
    /// "Hiçbiri": not added.
    Nothing,
    /// Chosen candidates (0 = best guess), ascending.
    Chosen(Vec<usize>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub version: u32,
    pub kind: SourceKind,
    pub title: String,
    pub sources: Vec<SourceTrack>,
    /// Same length as `sources`; `None` = not matched yet.
    pub outcomes: Vec<Option<MatchOutcome>>,
    /// Review decisions, same length as `sources` (empty = none made yet).
    #[serde(default)]
    pub picks: Vec<SavedPick>,
    /// The list name the user typed for the new playlist.
    #[serde(default)]
    pub name: Option<String>,
}

impl Draft {
    pub fn new(kind: SourceKind, title: String, sources: Vec<SourceTrack>) -> Draft {
        let outcomes = vec![None; sources.len()];
        Draft {
            version: DRAFT_VERSION,
            kind,
            title,
            sources,
            outcomes,
            picks: Vec::new(),
            name: None,
        }
    }

    /// Stable identity of the import: the same file read again gives the same key, so
    /// saving again replaces the row instead of adding one.
    pub fn key(&self) -> String {
        let mut h = Sha256::new();
        h.update(format!("{:?}\u{0}{}\u{0}", self.kind, self.title).as_bytes());
        for s in &self.sources {
            h.update(s.title.as_bytes());
            h.update([0]);
            for a in &s.artists {
                h.update(a.as_bytes());
                h.update([1]);
            }
            h.update([0]);
            h.update(s.duration_ms.unwrap_or(0).to_le_bytes());
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Records the outcome of source `index` (ignored when out of range). Recording
    /// the same index again replaces it.
    pub fn record(&mut self, index: usize, outcome: MatchOutcome) {
        if let Some(slot) = self.outcomes.get_mut(index) {
            *slot = Some(outcome);
        }
    }

    /// An outcome that is final: matched, uncertain (decided in the review) or not found.
    /// A failed search (network, time limit) is tried again on resume.
    fn is_final(o: &MatchOutcome) -> bool {
        match o {
            MatchOutcome::Matched { .. }
            | MatchOutcome::Uncertain { .. }
            | MatchOutcome::NotFound => true,
            MatchOutcome::Failed { kind, .. } => !kind.retryable(),
        }
    }

    /// Source indices that still need matching, in source order.
    pub fn pending(&self) -> Vec<usize> {
        self.outcomes
            .iter()
            .enumerate()
            .filter(|(_, o)| !o.as_ref().is_some_and(Self::is_final))
            .map(|(i, _)| i)
            .collect()
    }

    /// Songs with a final outcome.
    pub fn done(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| o.as_ref().is_some_and(Self::is_final))
            .count()
    }

    pub fn total(&self) -> usize {
        self.sources.len()
    }

    /// The sources of [`Draft::pending`], in the same order.
    pub fn pending_sources(&self) -> Vec<SourceTrack> {
        self.pending()
            .into_iter()
            .map(|i| self.sources[i].clone())
            .collect()
    }

    /// Puts the items of a finished run over `pending` (same order) back in place.
    pub fn apply_batch(&mut self, pending: &[usize], items: Vec<ImportItem>) {
        for (&i, item) in pending.iter().zip(items) {
            self.record(i, item.outcome);
        }
    }

    /// The import as one result, in source order; a song without outcome is `Failed`
    /// (retryable), so a stopped run is shown honestly.
    pub fn to_result(&self, stopped: Option<String>) -> ImportResult {
        let items = self
            .sources
            .iter()
            .zip(&self.outcomes)
            .map(|(s, o)| ImportItem {
                source: s.clone(),
                outcome: o.clone().unwrap_or(MatchOutcome::Failed {
                    reason: "aktarma yarım kaldı".into(),
                    kind: FailKind::Network,
                }),
            })
            .collect::<Vec<_>>();
        ImportResult {
            title: self.title.clone(),
            kind: self.kind,
            source_total: u32::try_from(items.len()).ok(),
            truncated: false,
            items,
            stopped,
        }
    }

    /// JSON for the store; `None` when it would exceed [`MAX_DRAFT_BYTES`] (writing stops
    /// there, the rest is not serialized just to be thrown away).
    pub fn encode(&self) -> Option<String> {
        struct Capped(Vec<u8>);
        impl std::io::Write for Capped {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                if self.0.len() + b.len() > MAX_DRAFT_BYTES {
                    return Err(std::io::Error::other("draft too large"));
                }
                self.0.extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        if self.sources.len() > crate::MAX_MATCH_TRACKS {
            return None;
        }
        let mut out = Capped(Vec::new());
        serde_json::to_writer(&mut out, self).ok()?;
        String::from_utf8(out.0).ok()
    }

    /// Whether this copy of the same import holds more of the user's work than `other`:
    /// more finished songs, or as many and review decisions the other one lacks.
    pub fn is_ahead_of(&self, other: &Draft) -> bool {
        match self.done().cmp(&other.done()) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => other.picks.is_empty() && !self.picks.is_empty(),
        }
    }

    /// Reads a stored draft. Anything damaged, of another version or inconsistent is
    /// `None` (the caller drops the row); never panics.
    pub fn decode(json: &str) -> Option<Draft> {
        if json.len() > MAX_DRAFT_BYTES {
            return None;
        }
        let d: Draft = serde_json::from_str(json).ok()?;
        (d.version == DRAFT_VERSION
            && d.sources.len() == d.outcomes.len()
            && d.sources.len() <= crate::MAX_MATCH_TRACKS
            && (d.picks.is_empty() || d.picks.len() == d.sources.len())
            && d.picks
                .iter()
                .all(|p| !matches!(p, SavedPick::Chosen(v) if v.is_empty() || v.len() > 64))
            && !d.sources.is_empty())
        .then_some(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flowy_plugin_api::Track;

    fn src(i: usize) -> SourceTrack {
        SourceTrack {
            title: format!("Song {i}"),
            artists: vec![format!("Artist {i}")],
            album: None,
            duration_ms: Some(200_000),
            isrc: None,
            spotify_id: None,
        }
    }

    fn matched(i: usize) -> MatchOutcome {
        MatchOutcome::Matched {
            track: Track {
                provider: "ytmusic".into(),
                id: format!("id{i}"),
                title: format!("Song {i}"),
                artists: vec![],
                album: None,
                duration_ms: Some(200_000),
                thumbnails: vec![],
                explicit: false,
                view_count: None,
            },
            confidence: 0.9,
        }
    }

    fn net() -> MatchOutcome {
        MatchOutcome::Failed {
            reason: "x".into(),
            kind: FailKind::Network,
        }
    }

    #[test]
    fn pending_skips_final_outcomes_and_retries_failures() {
        let mut d = Draft::new(SourceKind::M3u, "L".into(), (0..5).map(src).collect());
        assert_eq!(d.pending(), [0, 1, 2, 3, 4]);
        d.record(0, matched(0));
        d.record(1, MatchOutcome::NotFound);
        d.record(2, net());
        assert_eq!(d.pending(), [2, 3, 4]);
        assert_eq!(d.done(), 2);
        // Recording the same outcome twice is the same as once.
        let before = d.clone();
        d.record(0, matched(0));
        assert_eq!(d, before);
        d.record(99, matched(1));
        assert_eq!(d, before);
    }

    #[test]
    fn json_round_trip_and_damage_is_dropped() {
        let mut d = Draft::new(SourceKind::PlainText, "L".into(), (0..3).map(src).collect());
        d.record(1, matched(1));
        let json = d.encode().unwrap();
        assert_eq!(Draft::decode(&json), Some(d.clone()));
        assert_eq!(Draft::decode("{"), None);
        assert_eq!(Draft::decode(""), None);
        assert_eq!(Draft::decode("{\"version\":1}"), None);
        let mut bad = d.clone();
        bad.outcomes.pop();
        assert_eq!(Draft::decode(&serde_json::to_string(&bad).unwrap()), None);
        let mut other = d.clone();
        other.version = 99;
        assert_eq!(Draft::decode(&serde_json::to_string(&other).unwrap()), None);
        assert_eq!(Draft::decode(&json[..json.len() / 2]), None);
    }

    #[test]
    fn key_is_stable_and_depends_on_content() {
        let a = Draft::new(SourceKind::M3u, "L".into(), (0..3).map(src).collect());
        let mut b = a.clone();
        b.record(0, matched(0));
        assert_eq!(a.key(), b.key());
        let c = Draft::new(SourceKind::M3u, "L".into(), (0..4).map(src).collect());
        assert_ne!(a.key(), c.key());
        assert_eq!(a.key().len(), 64);
    }

    #[test]
    fn oversize_is_not_saved() {
        let big = Draft::new(
            SourceKind::PlainText,
            "L".into(),
            (0..crate::MAX_MATCH_TRACKS + 1).map(src).collect(),
        );
        assert!(big.encode().is_none());
    }

    #[test]
    fn to_result_marks_unfinished_as_failed() {
        let mut d = Draft::new(SourceKind::M3u, "L".into(), (0..3).map(src).collect());
        d.record(0, matched(0));
        let r = d.to_result(None);
        assert_eq!(r.items.len(), 3);
        assert!(matches!(r.items[1].outcome, MatchOutcome::Failed { .. }));
    }

    #[test]
    fn review_decisions_and_name_round_trip_and_bad_ones_are_dropped() {
        let mut d = Draft::new(SourceKind::M3u, "L".into(), vec![src(0), src(1)]);
        d.record(0, matched(0));
        d.picks = vec![SavedPick::Chosen(vec![0, 2]), SavedPick::Nothing];
        d.name = Some("Benim adım".into());
        let back = Draft::decode(&d.encode().unwrap()).unwrap();
        assert_eq!(back.picks, d.picks);
        assert_eq!(back.name.as_deref(), Some("Benim adım"));
        // An old draft without the fields still loads.
        let mut v: serde_json::Value = serde_json::from_str(&d.encode().unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("picks");
        v.as_object_mut().unwrap().remove("name");
        let old = Draft::decode(&v.to_string()).unwrap();
        assert!(old.picks.is_empty() && old.name.is_none());
        // Wrong length / empty choice: refused.
        d.picks = vec![SavedPick::Nothing];
        assert!(Draft::decode(&serde_json::to_string(&d).unwrap()).is_none());
        d.picks = vec![SavedPick::Chosen(vec![]), SavedPick::Nothing];
        assert!(Draft::decode(&serde_json::to_string(&d).unwrap()).is_none());
    }

    #[test]
    fn a_copy_with_more_work_is_ahead() {
        let fresh = Draft::new(SourceKind::M3u, "L".into(), (0..3).map(src).collect());
        let mut some = fresh.clone();
        some.record(0, matched(0));
        assert!(some.is_ahead_of(&fresh) && !fresh.is_ahead_of(&some));
        assert!(!fresh.is_ahead_of(&fresh));
        let mut decided = some.clone();
        decided.picks = vec![SavedPick::Nothing; 3];
        assert!(decided.is_ahead_of(&some) && !some.is_ahead_of(&decided));
    }
}

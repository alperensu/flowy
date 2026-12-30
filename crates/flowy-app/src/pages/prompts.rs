//! Which one-time question to show next (sayaç onayı, deneyim geri bildirimi).
//! The decision is pure so it can be tested without a window.

use std::time::Duration;

use flowy_store::Store;

pub const FIRST_RUN_KEY: &str = "feedback.first_run";
pub const LAST_PROMPT_KEY: &str = "feedback.last_prompt";
pub const NEVER_KEY: &str = "feedback.never";

const MIN_APP_AGE_S: i64 = 7 * 86_400;
const MIN_LISTENED_MS: u64 = 3 * 3_600_000;
const REPEAT_S: i64 = 30 * 86_400;
const MIN_SESSION: Duration = Duration::from_secs(10 * 60);

/// What the periodic check decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    None,
    /// "Flowy dinlenme sayacına katkıda bulunmak ister misin?"
    CounterConsent,
    /// "Flowy deneyimin nasıl?"
    Feedback,
}

/// Stored state of the periodic feedback question.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FeedbackPrefs {
    /// Unix seconds of the first run.
    pub first_run: Option<i64>,
    /// Unix seconds the question was last shown (or answered).
    pub last_prompt: Option<i64>,
    /// "Bir daha sorma".
    pub never: bool,
}

impl FeedbackPrefs {
    pub fn load(store: &Store) -> FeedbackPrefs {
        FeedbackPrefs {
            first_run: store.get(FIRST_RUN_KEY),
            last_prompt: store.get(LAST_PROMPT_KEY),
            never: store.get(NEVER_KEY).unwrap_or(false),
        }
    }
}

/// Time-only part of the rule, cheap to evaluate: at least 7 days since the first run, at most
/// every 30 days, never after "Bir daha sorma", never in the first 10 minutes of a session.
pub fn feedback_time_ok(p: &FeedbackPrefs, now_s: i64, session_age: Duration) -> bool {
    let Some(first) = p.first_run else {
        return false;
    };
    !p.never
        && session_age >= MIN_SESSION
        && now_s.saturating_sub(first) >= MIN_APP_AGE_S
        && p.last_prompt
            .is_none_or(|last| now_s.saturating_sub(last) >= REPEAT_S)
}

/// The full rule: the time rule and at least 3 hours of listening.
pub fn feedback_due(
    p: &FeedbackPrefs,
    now_s: i64,
    listened_ms: u64,
    session_age: Duration,
) -> bool {
    feedback_time_ok(p, now_s, session_age) && listened_ms >= MIN_LISTENED_MS
}

/// Consent comes first and is asked exactly once (until answered); the feedback question
/// follows its schedule. Records the first run on the first call.
pub fn next_prompt(store: &Store, now_s: i64, session_age: Duration) -> Prompt {
    let mut prefs = FeedbackPrefs::load(store);
    if prefs.first_run.is_none() {
        let _ = store.set(FIRST_RUN_KEY, &now_s);
        prefs.first_run = Some(now_s);
    }
    if !store.counter_asked() && store.setting_len(crate::setup::KEY).is_none() {
        return Prompt::CounterConsent;
    }
    // The (possibly large) listening total is only summed once the cheap time rule passes.
    if feedback_time_ok(&prefs, now_s, session_age)
        && store
            .total_listened_ms()
            .is_ok_and(|ms| feedback_due(&prefs, now_s, ms, session_age))
    {
        return Prompt::Feedback;
    }
    Prompt::None
}

/// How the periodic question ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// "Daha sonra", closed, or feedback sent: ask again in 30 days at the earliest.
    Later,
    NeverAgain,
}

pub fn record_outcome(store: &Store, outcome: Outcome, now_s: i64) {
    let _ = match outcome {
        Outcome::Later => store.set(LAST_PROMPT_KEY, &now_s),
        Outcome::NeverAgain => store.set(NEVER_KEY, &true),
    };
}

/// The send button is enabled for a 1..=5 rating, online, and while nothing is being sent.
pub fn can_submit(rating: i32, offline: bool, sending: bool) -> bool {
    (1..=5).contains(&rating) && !offline && !sending
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400;
    const SESSION: Duration = Duration::from_secs(11 * 60);
    const HOURS_3: u64 = 3 * 3_600_000;

    fn prefs(first: i64) -> FeedbackPrefs {
        FeedbackPrefs {
            first_run: Some(first),
            ..Default::default()
        }
    }

    #[test]
    fn consent_is_asked_until_answered_and_nothing_is_enabled_before() {
        let store = Store::open_in_memory().unwrap();
        assert!(!store.counter_enabled(), "no consent: nothing is sent");
        assert_eq!(next_prompt(&store, 1_000, SESSION), Prompt::CounterConsent);
        store.set(flowy_store::COUNTER_ASKED_KEY, &true).unwrap();
        assert_eq!(next_prompt(&store, 1_000, SESSION), Prompt::None);
        assert!(!store.counter_enabled(), "\"Hayır\" keeps it off");
    }

    #[test]
    fn feedback_needs_a_week_three_hours_and_a_settled_session() {
        let p = prefs(0);
        let now = 7 * DAY;
        assert!(feedback_due(&p, now, HOURS_3, SESSION));
        assert!(
            !feedback_due(&p, now - 1, HOURS_3, SESSION),
            "6 gün 23 sa 59 dk"
        );
        assert!(
            !feedback_due(&p, now, HOURS_3 - 1, SESSION),
            "3 saatten az dinleme"
        );
        assert!(
            !feedback_due(&p, now, HOURS_3, Duration::from_secs(599)),
            "ilk 10 dk"
        );
        assert!(feedback_due(&p, now, HOURS_3, Duration::from_secs(600)));
        assert!(
            !feedback_due(&FeedbackPrefs::default(), now, HOURS_3, SESSION),
            "ilk açılış yok"
        );
    }

    #[test]
    fn feedback_repeats_every_thirty_days_and_never_after_opt_out() {
        let mut p = prefs(0);
        p.last_prompt = Some(10 * DAY);
        assert!(!feedback_due(&p, 10 * DAY + 30 * DAY - 1, HOURS_3, SESSION));
        assert!(feedback_due(&p, 10 * DAY + 30 * DAY, HOURS_3, SESSION));
        p.never = true;
        assert!(!feedback_due(&p, 1000 * DAY, HOURS_3, SESSION));
    }

    #[test]
    fn next_prompt_follows_the_stored_schedule_and_outcomes() {
        let store = Store::open_in_memory().unwrap();
        store.set(flowy_store::COUNTER_ASKED_KEY, &true).unwrap();
        // First call records the first run: not due yet.
        assert_eq!(next_prompt(&store, 100, SESSION), Prompt::None);
        assert_eq!(store.get::<i64>(FIRST_RUN_KEY), Some(100));
        // A week later but without 3 h of listening: still nothing.
        let later = 100 + 8 * DAY;
        assert_eq!(next_prompt(&store, later, SESSION), Prompt::None);
        let ev = flowy_store::ListenEvent {
            provider: "ytmusic".into(),
            track_id: "t".into(),
            title: "t".into(),
            artists: vec![flowy_store::ListenArtist {
                id: None,
                name: "A".into(),
            }],
            album_id: None,
            album_name: None,
            duration_ms: None,
            listened_ms: HOURS_3,
            started_at_ms: flowy_store::unix_now_ms() - 60_000,
            ended_reason: flowy_store::EndedReason::Completed,
            utc_offset_min: 0,
        };
        assert!(store.record_listen(ev).unwrap());
        assert_eq!(next_prompt(&store, later, SESSION), Prompt::Feedback);
        record_outcome(&store, Outcome::Later, later);
        assert_eq!(next_prompt(&store, later + 29 * DAY, SESSION), Prompt::None);
        assert_eq!(
            next_prompt(&store, later + 30 * DAY, SESSION),
            Prompt::Feedback
        );
        record_outcome(&store, Outcome::NeverAgain, later + 30 * DAY);
        assert_eq!(
            next_prompt(&store, later + 400 * DAY, SESSION),
            Prompt::None
        );
    }

    #[test]
    fn submit_is_gated_by_rating_connection_and_sending() {
        assert!(can_submit(1, false, false));
        assert!(can_submit(5, false, false));
        assert!(!can_submit(0, false, false), "puan seçilmedi");
        assert!(!can_submit(6, false, false));
        assert!(!can_submit(3, true, false), "çevrimdışı");
        assert!(!can_submit(3, false, true), "gönderim sürüyor");
    }
}

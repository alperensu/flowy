//! Which one-time question to show next (sayaç onayı, deneyim geri bildirimi).
//! The decision is pure so it can be tested without a window.

use flowy_store::Store;

/// What the periodic check decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    None,
    /// "Flowy dinlenme sayacına katkıda bulunmak ister misin?"
    CounterConsent,
}

/// Consent comes first and is asked exactly once (until answered).
pub fn next_prompt(store: &Store) -> Prompt {
    if !store.counter_asked() {
        return Prompt::CounterConsent;
    }
    Prompt::None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_is_asked_until_answered_and_nothing_is_enabled_before() {
        let store = Store::open_in_memory().unwrap();
        assert!(!store.counter_enabled(), "no consent: nothing is sent");
        assert_eq!(next_prompt(&store), Prompt::CounterConsent);
        store.set(flowy_store::COUNTER_ASKED_KEY, &true).unwrap();
        assert_eq!(next_prompt(&store), Prompt::None);
        assert!(!store.counter_enabled(), "\"Hayır\" keeps it off");
    }
}

//! A background loop that fails the same way on every pass logs that once, not every pass.
//! [`Repeats`] remembers the last failure reported per key (a project, usually), so a loop
//! logs when a failure starts or changes, and once when it clears.
use std::{
    collections::HashMap,
    hash::Hash,
    sync::{LazyLock, Mutex},
};

pub struct Repeats<K>(LazyLock<Mutex<HashMap<K, String>>>);

impl<K: Eq + Hash> Repeats<K> {
    pub const fn new() -> Self {
        Self(LazyLock::new(Default::default))
    }

    /// Records `failure` for `key`: true when it is new for this key, so the caller logs it.
    pub fn failed(&self, key: K, failure: &str) -> bool {
        let mut last = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if last.get(&key).is_some_and(|known| known == failure) {
            return false;
        }
        last.insert(key, failure.to_owned());
        true
    }

    /// Clears `key` after a pass that worked: true when it had failed, so the caller logs
    /// the recovery.
    pub fn recovered(&self, key: &K) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(key)
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::Repeats;

    #[test]
    fn logs_a_failure_when_it_starts_changes_and_clears() {
        static SEEN: Repeats<u8> = Repeats::new();
        assert!(SEEN.failed(1, "down"));
        assert!(!SEEN.failed(1, "down"));
        assert!(SEEN.failed(2, "down"));
        assert!(SEEN.failed(1, "refused"));
        assert!(SEEN.recovered(&1));
        assert!(!SEEN.recovered(&1));
        assert!(SEEN.failed(1, "refused"));
    }
}

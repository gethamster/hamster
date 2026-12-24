//! The context window a call assumes. Adam shortens a conversation when it nears that window,
//! so a window that is too small shortens a conversation that still fits its model.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

/// The most Studio may name, and what stands for "do not shorten".
pub(crate) const LARGEST: u64 = 2_000_000;
/// More models than an installation selects. Past it a new model is not remembered.
const REMEMBERED_MODELS: usize = 256;

pub(crate) fn valid(tokens: u64) -> bool {
    (4096..=LARGEST).contains(&tokens)
}

/// What Studio says of one model's window.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Advertised<'a> {
    pub provider: &'a str,
    pub model_id: &'a str,
    pub tokens: Option<u64>,
    /// Studio could not read the model list, so an absent window says nothing of the model.
    pub unavailable: bool,
}

/// The windows this process has seen, across its conversations.
#[derive(Default)]
struct Seen {
    windows: BTreeMap<String, u64>,
    /// Models whose missing window is already in the log, until Studio names one again.
    reported: BTreeSet<String>,
}

/// The window to assume, or `None` when the model has none and the agent's own default holds.
pub(crate) fn assumed(advertised: Advertised<'_>) -> Option<u64> {
    static SEEN: Mutex<Seen> = Mutex::new(Seen {
        windows: BTreeMap::new(),
        reported: BTreeSet::new(),
    });
    SEEN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .assume(advertised)
}

impl Seen {
    fn assume(&mut self, advertised: Advertised<'_>) -> Option<u64> {
        let model = format!("{}/{}", advertised.provider, advertised.model_id);
        if let Some(tokens) = advertised.tokens.filter(|tokens| valid(*tokens)) {
            self.reported.remove(&model);
            if self.windows.len() < REMEMBERED_MODELS || self.windows.contains_key(&model) {
                self.windows.insert(model, tokens);
            }
            return Some(tokens);
        }
        if !advertised.unavailable {
            return None;
        }
        let seen = self.windows.get(&model).copied();
        let tokens = seen.unwrap_or(LARGEST);
        if self.reported.len() < REMEMBERED_MODELS && self.reported.insert(model) {
            tracing::warn!(
                provider = advertised.provider,
                model = advertised.model_id,
                tokens,
                seen_before = seen.is_some(),
                "Studio could not read the model list; the model's last known context limit holds, or none"
            );
        }
        Some(tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(model_id: &str, tokens: Option<u64>, unavailable: bool) -> Advertised<'_> {
        Advertised {
            provider: "anthropic",
            model_id,
            tokens,
            unavailable,
        }
    }

    #[test]
    fn the_last_window_seen_holds_while_the_list_cannot_be_read() {
        let mut seen = Seen::default();
        assert_eq!(seen.assume(says("a", Some(200_000), false)), Some(200_000));
        assert_eq!(seen.assume(says("a", None, true)), Some(200_000));
        assert_eq!(
            seen.assume(says("a", Some(1_000_000), false)),
            Some(1_000_000)
        );
        assert_eq!(seen.assume(says("a", None, true)), Some(1_000_000));
    }

    #[test]
    fn a_model_never_seen_is_not_shortened_while_the_list_cannot_be_read() {
        let mut seen = Seen::default();
        seen.assume(says("a", Some(200_000), false));
        assert_eq!(seen.assume(says("b", None, true)), Some(LARGEST));
        // The same name at another provider is another model.
        let elsewhere = Advertised {
            provider: "bedrock",
            ..says("a", None, true)
        };
        assert_eq!(seen.assume(elsewhere), Some(LARGEST));
        // The guess is not remembered as something Studio said.
        assert_eq!(seen.assume(says("b", None, false)), None);
    }

    #[test]
    fn a_model_the_list_has_no_window_for_keeps_the_agents_default() {
        let mut seen = Seen::default();
        assert_eq!(seen.assume(says("a", None, false)), None);
        assert_eq!(seen.assume(says("a", Some(10), false)), None);
    }

    #[test]
    fn an_unreadable_list_is_reported_once_until_it_can_be_read_again() {
        let mut seen = Seen::default();
        seen.assume(says("a", None, true));
        seen.assume(says("a", None, true));
        assert_eq!(seen.reported.len(), 1);
        seen.assume(says("a", Some(200_000), false));
        assert!(seen.reported.is_empty());
    }

    #[test]
    fn what_is_remembered_has_a_bound() {
        let mut seen = Seen::default();
        for number in 0..REMEMBERED_MODELS + 10 {
            seen.assume(says(&number.to_string(), Some(200_000), false));
        }
        assert_eq!(seen.windows.len(), REMEMBERED_MODELS);
        assert_eq!(seen.assume(says("0", Some(300_000), false)), Some(300_000));
        assert_eq!(seen.assume(says("0", None, true)), Some(300_000));
    }
}

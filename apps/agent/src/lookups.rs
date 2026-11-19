//! A turn's repository lookups, counted so a long run of them is pointed out where the
//! agent reads it: in the result of the lookup itself.
//!
//! Foundry, 11 November 2026: asked to start a delivery whose request already gave the
//! outcome and its acceptance, Chief made 38 searches and reads before it delegated. Its
//! own reasoning named the guidance against that at the eighth step and went on.
use adam::JsonValue;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
};

/// Lookups a turn makes before each further result carries the note. A question about the
/// code is usually answered within this many.
const NOTE_AFTER: u32 = 6;
/// Sessions remembered at once. Past this the map starts again: a count that restarts only
/// delays the note.
const SESSIONS: usize = 4096;

static TURNS: LazyLock<Mutex<HashMap<String, (String, u32)>>> = LazyLock::new(Default::default);

/// Whether `tool` reads the repository.
pub fn counted(tool: &str) -> bool {
    matches!(tool, "research_read" | "research_search")
}

/// Count one lookup in `turn` of `session` and return the turn's total.
pub fn count(session: &str, turn: &str) -> u32 {
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    if turns.len() >= SESSIONS && !turns.contains_key(session) {
        turns.clear();
    }
    let entry = turns
        .entry(session.to_owned())
        .or_insert_with(|| (turn.to_owned(), 0));
    if entry.0 != turn {
        *entry = (turn.to_owned(), 0);
    }
    entry.1 += 1;
    entry.1
}

/// Add the note to a lookup's result once the turn has made more than [`NOTE_AFTER`]. The
/// lookup is answered in full either way: the note informs, it does not refuse.
pub fn noted(mut result: JsonValue, lookups: u32) -> JsonValue {
    if lookups > NOTE_AFTER
        && let Some(fields) = result.as_object_mut()
    {
        fields.insert(
            "note".into(),
            format!(
                "This is repository lookup {lookups} in this turn. If the request ends in a change to the code, call create_thread now and put what you still want to know in message: the thread investigates with the checkout. Continue only when the member wants the answer itself."
            )
            .into(),
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_long_run_of_lookups_in_one_turn_is_pointed_out_in_the_result() {
        let session = "session-lookups-test";
        let result = json!({"results": [{"path": "src/main.rs", "line": 1}]});
        for lookup in 1..=NOTE_AFTER {
            assert_eq!(count(session, "turn_0"), lookup);
            assert_eq!(noted(result.clone(), lookup), result, "lookup {lookup}");
        }
        let seventh = count(session, "turn_0");
        let noted_result = noted(result.clone(), seventh);
        // The lookup is still answered, with the note beside it.
        assert_eq!(noted_result["results"], result["results"]);
        let note = noted_result["note"].as_str().unwrap();
        assert!(
            note.contains("lookup 7") && note.contains("create_thread"),
            "{note}"
        );
        // The next turn starts its own count, and another session has its own.
        assert_eq!(count(session, "turn_1"), 1);
        assert_eq!(count("another-session-lookups-test", "turn_0"), 1);
        // A result that is not an object is returned as it is.
        assert_eq!(noted(json!("text"), 9), json!("text"));
        assert!(
            counted("research_search") && counted("research_read") && !counted("research_list")
        );
    }
}

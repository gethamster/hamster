//! What each notification level sends. The one definition behind the System MCP ontology,
//! `read notifications`, a refused level, and Settings > Agents.
use serde_json::{Value, json};

/// Each level as (value, the name Settings shows, what it sends), in the order Settings shows them.
pub const CONNECTION_LEVELS: &[(&str, &str, &str)] = &[
    (
        "all",
        "All",
        "Every update, including progress and results.",
    ),
    (
        "balanced",
        "Balanced",
        "Questions, direct messages, decisions, proposals, and reviews.",
    ),
    ("none", "None", "No updates."),
];

/// Each level as `{value, label, meaning}`, for `read notifications` and the Settings API.
pub fn connection_levels() -> Vec<Value> {
    CONNECTION_LEVELS
        .iter()
        .map(|(value, label, meaning)| json!({"value": value, "label": label, "meaning": meaning}))
        .collect()
}

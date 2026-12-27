//! The only actions available to an isolated knowledge review.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(crate) fn allowed(name: &str) -> bool {
    matches!(
        name,
        "knowledge_dream_read" | "knowledge_dream_publish" | "knowledge_dream_undo"
    )
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Read {
    /// Omit to read the review batch. Supply a document id to read its text.
    #[serde(skip_serializing_if = "Option::is_none")]
    document: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<usize>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
enum Action {
    Repair,
    Retire,
    Consolidate,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Change {
    action: Action,
    /// Document to repair, retire or keep as the consolidation destination.
    document: String,
    /// Supporting document, or the duplicate to absorb when consolidating.
    evidence: String,
    /// Required for repair, unless an explicit replacement is applied: the unique obsolete passage
    /// verbatim. Leave out for retire and consolidate.
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<String>,
    /// Required with before: the replacement verbatim from the evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    reason: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publish {
    /// One verified batch. An empty array records a review with no safe changes.
    changes: Vec<Change>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Undo {
    /// Receipt returned by this review's publication.
    receipt: String,
}

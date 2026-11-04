//! Tool inputs for project vocabulary: Chief's in-turn correction and a vocabulary
//! run's single proposal. Studio verifies both; nothing here grants authority.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AvoidName {
    pub name: String,
    #[serde(default)]
    pub reason: String,
}

/// A term's names and meaning.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TermDraft {
    /// The name to use.
    pub preferred: String,
    /// Other names it answers to, as people or the code use them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Names never to use, each with why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<AvoidName>,
    /// Business identity and population, in one or two sentences.
    pub definition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    /// Code anchors, such as table:briefs or code:src/brief.ts#Brief.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub represents: Vec<String>,
}

/// A person's correction of the project's vocabulary, recorded in the same turn.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Correction {
    /// A stable ID for this one correction; retry with the same ID.
    pub operation_id: String,
    /// The term being corrected; omit to name a new concept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub term_id: Option<String>,
    pub preferred: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub avoid: Vec<AvoidName>,
    /// The person's own words for what it means; may be empty when only names change.
    #[serde(default)]
    pub definition: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunRef {
    pub run_id: String,
}

/// Changes to an existing term.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Patch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_avoid: Vec<AvoidName>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub states: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_represents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Operation {
    #[serde(rename_all = "camelCase")]
    CreateTerm {
        term: TermDraft,
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    ReviseTerm {
        target: String,
        expected_sha: String,
        patch: Patch,
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    MergeTerms {
        keep: String,
        retire: String,
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    DropAnchor {
        target: String,
        expected_sha: String,
        anchor: String,
    },
    #[serde(rename_all = "camelCase")]
    RetireTerm {
        target: String,
        expected_sha: String,
        reason: String,
    },
    #[serde(rename_all = "camelCase")]
    ResolveClash {
        keep: String,
        other: String,
        phrase: String,
        evidence: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Reviewed { term: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoChange {
    pub reason: String,
}

/// The single proposal of a vocabulary run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Proposal {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<Operation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_change: Option<NoChange>,
}


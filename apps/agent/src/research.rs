//! Read-only Researcher request contracts; Foundry owns source configuration and authorization.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResearchList {}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResearchFetch {
    /// Operator-configured public source ID returned by research.list.
    pub source_id: String,
    /// Relative path within the approved HTTPS source; empty reads its index. No URL, query or traversal.
    pub path: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResearchRead {
    pub source_id: String,
    /// An exact approved repository path returned by research.list.
    pub path: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResearchSearch {
    pub source_id: String,
    /// Literal text, up to 256 bytes. Searches only operator-approved repository files.
    pub query: String,
    /// At most 20 results; defaults to 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

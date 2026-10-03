//! The actor and audience are issued by Foundry, never supplied as tool arguments.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionContext {
    pub organization_id: String,
    pub actor_id: String,
    pub initiating_actor_id: String,
    pub conversation_id: Option<String>,
    pub audience: Vec<String>,
    pub project_id: Option<String>,
    pub resource_id: Option<String>,
    pub policy_revision: i64,
    pub automation_grant_id: Option<String>,
    pub external_grant_id: Option<String>,
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkReference {
    pub kind: String,
    pub id: String,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationReceipt {
    pub operation_id: String,
    pub status: String,
    pub reference: Option<WorkReference>,
    pub result: serde_json::Value,
}

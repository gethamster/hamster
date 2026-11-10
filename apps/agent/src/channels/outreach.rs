//! Teammate route for an owning Studio question; never creates an agent session.
use crate::client::StudioClient;
use anyhow::{Context, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Prepare {
    pub operation_id: String,
    pub respondent_id: String,
}

pub async fn prepare(client: StudioClient, args: Value) -> anyhow::Result<Value> {
    let parsed: Prepare = serde_json::from_value(args)?;
    uuid::Uuid::parse_str(&parsed.respondent_id)?;
    let route = client
        .execute("outreach.prepare", serde_json::to_value(parsed)?)
        .await?;
    let route_id = route["routeId"]
        .as_str()
        .context("Missing owning outreach route")?;
    uuid::Uuid::parse_str(route_id)?;
    // From a private Chief conversation, Studio verifies the route itself: the teammate reads
    // the question from their own agent connection.
    ensure!(
        route["destination"] == "agent-connection" && route["verified"] == true,
        "Studio did not verify the owning teammate route"
    );
    Ok(route)
}

pub fn ask_question_definition() -> adam::ToolDefinition {
    let mut tool = adam::tools::ask_question();
    let properties = tool
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .expect("Native question properties");
    properties.insert("teammateRouteId".into(),json!({"type":"string","format":"uuid","description":"Optional verified route returned by teammate_prepare. The same native question waits for that authorized teammate; do not invent or reuse a route from another work/session."}));
    tool.description.push_str(" To ask the initiating member for outreach approval, omit teammateRouteId and explain the proposed recipient, issue and shared context. Before contacting a teammate, obtain that approval or use their existing explicit request to ask this person about this issue; then use teammate_prepare and include its verified teammateRouteId. The original session waits for the exact question, so do not suspend authorized delivery-now work to wait for outreach. Knowledge and Source approvals remain separate from permission to ask a question.");
    tool
}

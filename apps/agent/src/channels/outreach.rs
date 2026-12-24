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

/// The longest question line a person reads in their list: one line, a choice they can make.
pub const QUESTION_MAX_CHARS: u64 = 140;
/// Background for agents that read the question; Studio shows people only its line, links and options.
pub const CONTEXT_MAX_CHARS: u64 = 600;
pub const OPTION_LABEL_MAX_CHARS: u64 = 60;

pub fn ask_question_definition() -> adam::ToolDefinition {
    let mut tool = adam::tools::ask_question();
    let properties = tool
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .expect("Native question properties");
    properties.insert("teammateRouteId".into(),json!({"type":"string","format":"uuid","description":"Optional verified route returned by teammate_prepare. The same native question waits for that authorized teammate; do not invent or reuse a route from another work/session."}));
    // A person sees the question as one line in a list, with its options as buttons. The harness
    // refuses a call that breaks these limits and tells the model why, so it asks again, shorter.
    properties.insert(
        "prompt".into(),
        json!({
            "type": "string",
            "minLength": 1,
            "maxLength": QUESTION_MAX_CHARS,
            "pattern": "^[^\\r\\n]+$",
            "description": format!("The question itself, on one line of at most {QUESTION_MAX_CHARS} characters, naming the choice the person makes. Put background in context and links in links; never paste a report here."),
        }),
    );
    properties.insert(
        "context".into(),
        json!({
            "type": "string",
            "maxLength": CONTEXT_MAX_CHARS,
            "description": format!("Optional background for agents that read the question: at most 80 words ({CONTEXT_MAX_CHARS} characters). People in Studio see only the question, its links and its options, so put what they need to choose in those. Link to the thread or screenshots in links instead of describing them."),
        }),
    );
    properties.insert(
        "links".into(),
        json!({
            "type": "array",
            "maxItems": 3,
            "description": "Optional links the person opens to decide: the thread, a document or screenshots. Use only links a tool returned.",
            "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["label", "url"],
                "properties": {
                    "label": {"type": "string", "minLength": 1, "maxLength": OPTION_LABEL_MAX_CHARS},
                    "url": {"type": "string", "pattern": "^https?://\\S+$", "maxLength": 2000},
                },
            },
        }),
    );
    if let Some(options) = properties.get_mut("options").and_then(Value::as_object_mut) {
        options.insert("minItems".into(), json!(2));
        options.insert("maxItems".into(), json!(4));
        options.insert(
            "description".into(),
            json!("Two to four answers the person can choose, each a short label."),
        );
        if let Some(label) = options
            .get_mut("items")
            .and_then(|items| items.pointer_mut("/properties/label"))
            .and_then(Value::as_object_mut)
        {
            label.insert("maxLength".into(), json!(OPTION_LABEL_MAX_CHARS));
        }
    }
    tool.description.push_str(" To ask the initiating member for outreach approval, omit teammateRouteId and explain the proposed recipient, issue and shared context. Before contacting a teammate, obtain that approval or use their existing explicit request to ask this person about this issue; then use teammate_prepare and include its verified teammateRouteId. The original session waits for the exact question, so do not suspend authorized delivery-now work to wait for outreach. Knowledge and Source approvals remain separate from permission to ask a question.");
    tool.description.push_str(&format!(" The person sees prompt as one line of at most {QUESTION_MAX_CHARS} characters with the options as buttons: ask one clear choice, give two to four options, put background in context and the thread or screenshot links in links."));
    tool.description.push_str(" Never use ask_question to ask which coding agent (Claude Code, Codex, or Cursor) to use for a thread: omit codingAgent on create_thread unless the member explicitly named one.");
    tool
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The harness's own check of a tool call, which refuses the call and tells the model why.
    fn invalid(input: Value) -> bool {
        adam_harness::validate_tool_input_schema(
            "ask_question",
            &ask_question_definition().input_schema,
            &input,
        )
        .is_some()
    }

    #[test]
    fn a_question_is_one_short_line_with_two_to_four_options() {
        let options = json!([{"id": "yes", "label": "Yes"}, {"id": "no", "label": "No"}]);
        assert!(!invalid(
            json!({"prompt": "Ship the new Share button?", "options": options})
        ));
        assert!(!invalid(json!({
            "prompt": "Ship the new Share button?",
            "options": options,
            "context": "Screenshots are on the thread.",
            "links": [{"label": "Thread", "url": "https://example.test/#thread=1"}],
        })));
        // The wall of text from 24 November 2026: a report pasted into the question.
        let long = format!(
            "Before the change is raised: is this the look you want?\n\n{}",
            "- detail\n".repeat(40)
        );
        assert!(invalid(json!({"prompt": long, "options": options})));
        assert!(invalid(
            json!({"prompt": "x".repeat(141), "options": options})
        ));
        assert!(invalid(json!({"prompt": "Two\nlines", "options": options})));
        assert!(invalid(
            json!({"prompt": "Which?", "options": [{"id": "a", "label": "A"}]})
        ));
        assert!(invalid(
            json!({"prompt": "Which?", "options": options, "context": "x".repeat(601)})
        ));
        assert!(invalid(
            json!({"prompt": "Which?", "links": [{"label": "x", "url": "javascript:alert(1)"}]})
        ));
    }
}

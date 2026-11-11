//! Public server time for native Chief decisions; reading time grants no authority.
//! The time comes from the server clock, not from a model or a request.
use adam::workflow::clock::{Clock, SystemClock};
use adam::{ToolDefinition, ToolError, ToolOutcome};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ClockInput {}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ClockReading {
    utc: String,
    unix_seconds: i64,
}

pub(crate) fn definition() -> Arc<ToolDefinition> {
    let schema = serde_json::to_value(schemars::schema_for!(ClockInput))
        .expect("Static clock input schema is serializable");
    let mut definition = ToolDefinition::new(
        "Read the server's current UTC time as RFC3339 and Unix seconds. This public read grants no operation or approval authority.",
        schema
            .as_object()
            .cloned()
            .expect("Clock input is an object"),
        Arc::new(|input, _ctx| {
            Box::pin(async move {
                let _: ClockInput = serde_json::from_value(input)
                    .map_err(|_| ToolError::InvalidInput("Expected an empty object".into()))?;
                let now = SystemClock.now();
                let reading = ClockReading {
                    utc: now.to_rfc3339(),
                    unix_seconds: now.timestamp(),
                };
                serde_json::to_value(reading)
                    .map(ToolOutcome::from)
                    .map_err(ToolError::other)
            })
        }),
    );
    definition.available_in_subagents = Some(false);
    definition.output_schema = Some(
        serde_json::to_value(schemars::schema_for!(ClockReading))
            .expect("Static clock output schema is serializable")
            .as_object()
            .cloned()
            .expect("Clock output is an object"),
    );
    Arc::new(definition)
}

#[cfg(test)]
mod tests {
    use super::*;
    use adam::context::{BuildBaseToolContextInput, ContextContainer, SESSION_KEY, Session};
    use adam::tool::ToolExecution;
    use serde_json::json;

    #[tokio::test]
    async fn native_clock_exposes_current_time_with_closed_input_and_no_subagent_inheritance() {
        let definition = definition();
        assert_eq!(definition.available_in_subagents, Some(false));
        assert_eq!(definition.input_schema["type"], "object");
        assert_eq!(definition.input_schema["additionalProperties"], false);
        assert!(
            definition
                .input_schema
                .get("properties")
                .is_none_or(|fields| {
                    fields.as_object().is_some_and(|fields| fields.is_empty())
                })
        );
        let ToolExecution::Inline(execute) = &definition.execution else {
            panic!("Clock must use the native inline tool contract");
        };
        let mut container = ContextContainer::new();
        container.set_virtual_context(
            &SESSION_KEY,
            Session {
                auth: Default::default(),
                parent: None,
                session_id: "clock-smoke".into(),
                turn: adam_protocol::SessionTurn {
                    id: "turn".into(),
                    sequence: 1,
                },
            },
        );
        adam::context::scoped(adam::context::share(container), async {
            let context = Arc::new(
                adam::context::build_base_tool_context(BuildBaseToolContextInput {
                    abort: None,
                    tool_call_id: "clock-call".into(),
                    tool_name: "clock".into(),
                })
                .unwrap(),
            );
            assert!(
                execute(json!({"utc":"model-selected-time"}), context.clone())
                    .await
                    .is_err()
            );
            let before = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let ToolOutcome::Value(reading) = execute(json!({}), context).await.unwrap() else {
                panic!("Clock returns a native value");
            };
            let after = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let seconds = reading["unixSeconds"].as_u64().unwrap();
            assert!((before..=after).contains(&seconds));
            assert!(reading["utc"].as_str().unwrap().ends_with("+00:00"));
            assert_eq!(reading.as_object().unwrap().len(), 2);
        })
        .await;
    }
}

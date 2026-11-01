//! The Discovery agent (Chief) over System MCP. Each `discovery_ask` is one Chief conversation in the
//! team workspace sandbox, keyed by the caller's idempotency key; Studio's MCP server
//! never runs Chief itself. State is read from Studio's stored transcript (ADR 0008),
//! in the invocation shape MCP clients already understand.
use super::*;
use sha2::{Digest, Sha256};
use sqlx::Row;

const POLL_AFTER_MS: u64 = 2000;

/// Stable operation IDs derived from the client's key; retries reuse the same run.
fn operations(key: &str) -> AppResult<(String, String)> {
    if key.is_empty() || key.len() > 256 || key.chars().any(char::is_control) {
        return Err(AppError::Invalid(
            "Provide an idempotencyKey of at most 256 characters.".into(),
        ));
    }
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    let base = format!("mcp-invocation-{}", &digest[..32]);
    Ok((base.clone(), format!("{base}-start")))
}

fn message(args: &Value) -> AppResult<String> {
    let text = args["message"]
        .as_str()
        .filter(|m| !m.trim().is_empty())
        .ok_or_else(|| AppError::Invalid("message is required.".into()))?;
    Ok(match args.get("outputSchema").filter(|s| s.is_object()) {
        Some(schema) => format!(
            "{text}\n\nReturn your final answer as a single JSON value that matches this JSON Schema:\n{schema}"
        ),
        None => text.to_owned(),
    })
}

/// The caller's own invocation: a conversation it started through MCP.
async fn owned(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Uuid> {
    let id = args["invocationId"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or_else(|| AppError::Invalid("invocationId is required.".into()))?;
    let mine: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations WHERE id=$1 AND creator_id=$2 AND creation_operation LIKE 'mcp-invocation-%')")
        .bind(id)
        .bind(grant.actor_id)
        .fetch_one(&state.pool)
        .await?;
    if !mine {
        return Err(AppError::NotFound);
    }
    scoped(state, grant, id).await?;
    Ok(id)
}

/// Reduce a transcript (events after the first message) to an invocation status.
pub(super) fn status(events: &[Value], requests: &[Value]) -> (&'static str, Option<Value>) {
    let start = events
        .iter()
        .position(|e| e["type"] == "message.received")
        .unwrap_or(events.len());
    let turn = &events[start..];
    if let Some(failed) = turn.iter().rev().find(|e| e["type"] == "session.failed") {
        let text = failed["data"]["error"]["message"]
            .as_str()
            .or(failed["data"]["message"].as_str())
            .unwrap_or("The Discovery agent's turn failed.");
        return ("failed", Some(json!({"code":-32000,"message":text})));
    }
    if !requests.is_empty() {
        return ("input_required", None);
    }
    let answered = turn.iter().rev().find(|e| e["type"] == "message.completed");
    let waiting = turn.last().is_some_and(|e| {
        e["type"] == "session.waiting" && e["data"]["wait"] == "next-user-message"
    });
    match answered {
        Some(reply) if waiting => ("completed", Some(reply["data"]["message"].clone())),
        _ => ("working", None),
    }
}

/// The final reply as a result object; structured when the caller asked for a schema.
fn result(reply: Value, structured: bool) -> Value {
    let text = reply
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| reply.to_string());
    if structured
        && let Ok(parsed) = serde_json::from_str::<Value>(
            text.trim()
                .trim_start_matches("```json")
                .trim_start_matches("```")
                .trim_end_matches("```")
                .trim(),
        )
    {
        return parsed;
    }
    json!({ "text": text })
}

async fn invocation(state: &AppState, grant: &Grant, id: Uuid) -> AppResult<Value> {
    let history = super::super::conversations::history_as(state, grant.actor_id, id).await?;
    let events = history["events"].as_array().cloned().unwrap_or_default();
    let requests =
        crate::intelligence::presentation::channel_requests(state, grant.actor_id, id).await?;
    let row =
        sqlx::query("SELECT created_at,creation_operation FROM agent_conversations WHERE id=$1")
            .bind(id)
            .fetch_one(&state.pool)
            .await?;
    let created: chrono::DateTime<chrono::Utc> = row.get("created_at");
    let structured: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_operations WHERE resource_id=$1 AND action='agent_message' AND request->>'text' LIKE '%matches this JSON Schema:%')")
        .bind(id)
        .fetch_one(&state.pool)
        .await
        .unwrap_or(false);
    let mut value = json!({
        "invocationId": id,
        "createdAt": created.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    });
    match status(&events, &requests) {
        ("failed", error) => {
            value["status"] = json!("failed");
            value["error"] = error.unwrap_or_else(
                || json!({"code":-32000,"message":"The Discovery agent's turn failed."}),
            );
        }
        ("input_required", _) => {
            value["status"] = json!("input_required");
            value["inputRequests"] = json!(
                requests
                    .iter()
                    .filter_map(|r| Some((r["requestId"].as_str()?.to_owned(), r.clone())))
                    .collect::<serde_json::Map<String, Value>>()
            );
        }
        ("completed", reply) => {
            value["status"] = json!("completed");
            value["result"] = result(reply.unwrap_or(Value::Null), structured);
        }
        _ => {
            value["status"] = json!("working");
            value["pollAfterMs"] = json!(POLL_AFTER_MS);
        }
    }
    Ok(value)
}

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        "chief.start" => {
            let key = args["idempotencyKey"]
                .as_str()
                .ok_or_else(|| AppError::Invalid("idempotencyKey is required.".into()))?;
            let (create, send) = operations(key)?;
            let text = message(args)?;
            let conversation = super::super::conversations::ensure(
                state,
                grant.actor_id,
                grant.org_id,
                None,
                Some(grant.project_id),
                &create,
            )
            .await?;
            scoped(state, grant, conversation).await?;
            // Delivery goes through the team workspace route, as any Chief message does.
            super::super::conversations::send(state, grant.actor_id, conversation, &send, &text)
                .await?;
            invocation(state, grant, conversation).await
        }
        "chief.get" => {
            let id = owned(state, grant, args).await?;
            invocation(state, grant, id).await
        }
        "chief.update" => {
            let id = owned(state, grant, args).await?;
            let responses = args["responses"]
                .as_array()
                .filter(|r| !r.is_empty())
                .ok_or_else(|| AppError::Invalid("responses must be a non-empty array.".into()))?;
            for response in responses {
                let request = response["requestId"]
                    .as_str()
                    .ok_or_else(|| AppError::Invalid("Each response needs a requestId.".into()))?;
                let answer = response["optionId"]
                    .as_str()
                    .or(response["text"].as_str())
                    .ok_or_else(|| AppError::Invalid("Answer with optionId or text.".into()))?;
                let digest = format!(
                    "{:x}",
                    Sha256::digest(format!("{request}\n{answer}").as_bytes())
                );
                crate::intelligence::presentation::channel_reply(
                    state,
                    grant.actor_id,
                    id,
                    request,
                    &format!("mcp-answer-{}", &digest[..32]),
                    answer,
                )
                .await?;
            }
            invocation(state, grant, id).await
        }
        "chief.cancel" => {
            let id = owned(state, grant, args).await?;
            let current = invocation(state, grant, id).await?;
            if matches!(
                current["status"].as_str(),
                Some("completed" | "failed" | "cancelled")
            ) {
                return Ok(current);
            }
            Err(AppError::Conflict(
                "Cancelling a running Discovery agent turn is not supported yet; poll discovery_status until it finishes.".into(),
            ))
        }
        _ => Err(AppError::Invalid("Unsupported Chief operation.".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_reduces_to_invocation_status() {
        let working = vec![
            json!({"type":"message.received"}),
            json!({"type":"actions.requested"}),
        ];
        assert_eq!(status(&working, &[]).0, "working");
        let done = vec![
            json!({"type":"message.received"}),
            json!({"type":"message.completed","data":{"message":"Answer"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ];
        assert_eq!(status(&done, &[]), ("completed", Some(json!("Answer"))));
        let asking = vec![
            json!({"type":"message.received"}),
            json!({"type":"input.requested"}),
        ];
        assert_eq!(
            status(&asking, &[json!({"requestId":"q"})]).0,
            "input_required"
        );
        let failed = vec![
            json!({"type":"message.received"}),
            json!({"type":"session.failed","data":{"error":{"message":"boom"}}}),
        ];
        assert_eq!(status(&failed, &[]).1.unwrap()["message"], "boom");
    }

    #[test]
    fn keys_map_to_stable_bounded_operations() {
        let (a, b) = operations("task-123").unwrap();
        assert_eq!(operations("task-123").unwrap(), (a.clone(), b.clone()));
        assert!(a.starts_with("mcp-invocation-") && b.ends_with("-start"));
        assert!(operations("").is_err() && operations(&"x".repeat(300)).is_err());
    }

    #[test]
    fn structured_results_parse_json_and_fall_back_to_text() {
        assert_eq!(
            result(json!("```json\n{\"ok\":true}\n```"), true),
            json!({"ok":true})
        );
        assert_eq!(result(json!("plain"), true), json!({"text":"plain"}));
        assert_eq!(
            result(json!("{\"ok\":1}"), false),
            json!({"text":"{\"ok\":1}"})
        );
    }
}

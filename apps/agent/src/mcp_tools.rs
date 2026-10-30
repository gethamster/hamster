//! System's public MCP tools. Each tool is one Studio operation under the caller's
//! verified grant: Discovery agent asks run in the team workspace sandbox, knowledge
//! reads come from the published files, and thread tools steer delivery minions.
use crate::agent_access::FoundryAccess;
use adam::channels::mcp::{McpServerTool, define_mcp_tool};
use serde_json::{Value, json};

/// Tool name, Studio operation, description and input schema.
struct Spec {
    name: &'static str,
    operation: &'static str,
    description: &'static str,
    input: Value,
    read_only: bool,
}

fn uuid() -> Value {
    json!({"type":"string","format":"uuid"})
}

fn operation_id() -> Value {
    json!({"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9._:-]+$","description":"Stable ID for this change; retry an uncertain result with the same ID and arguments."})
}

fn revision() -> Value {
    json!({"type":"string","format":"uuid","description":"Exact published revision; omit for the current one."})
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn specs() -> Vec<Spec> {
    let standing = json!({"type":"string","enum":["accepted","proposed","historical","reference"],"description":"accepted is current guidance; proposed awaits a human decision; historical is rejected or superseded."});
    vec![
        Spec {
            name: "discovery_ask",
            operation: "chief.start",
            description: "Ask the Discovery agent. It runs in your team's persistent workspace with the team knowledge on disk, and can research, draft and publish knowledge and start delivery threads. Returns immediately with an invocationId; follow it with discovery_status. Reuse the same idempotencyKey to recover a lost response without starting twice.",
            input: object(
                json!({
                    "message":{"type":"string","minLength":1},
                    "idempotencyKey":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9._:-]+$"},
                    "outputSchema":{"type":"object","description":"Optional JSON Schema the final answer should match."}
                }),
                &["message", "idempotencyKey"],
            ),
            read_only: false,
        },
        Spec {
            name: "discovery_status",
            operation: "chief.get",
            description: "Read a Discovery agent ask: working (poll again after pollAfterMs), input_required (answer with discovery_reply), completed (result) or failed. Reads stored state.",
            input: object(json!({"invocationId":uuid()}), &["invocationId"]),
            read_only: true,
        },
        Spec {
            name: "discovery_reply",
            operation: "chief.update",
            description: "Answer the questions the Discovery agent asked during an ask (status input_required): one response per requestId, with optionId for a listed option or text. The same ask then continues.",
            input: object(
                json!({
                    "invocationId":uuid(),
                    "responses":{"type":"array","minItems":1,"maxItems":64,"items":object(
                        json!({"requestId":{"type":"string","minLength":1},"optionId":{"type":"string"},"text":{"type":"string"}}),
                        &["requestId"],
                    )}
                }),
                &["invocationId", "responses"],
            ),
            read_only: false,
        },
        Spec {
            name: "knowledge_search",
            operation: "knowledge.search",
            description: "Search the team's published knowledge (OKF Markdown) by words. Results give each document's stable id, path, type, standing and the exact revision.",
            input: object(
                json!({"query":{"type":"string","minLength":1},"standing":standing,"limit":{"type":"integer","minimum":1,"maximum":50},"revision":revision()}),
                &["query"],
            ),
            read_only: true,
        },
        Spec {
            name: "knowledge_list",
            operation: "knowledge.list",
            description: "List published knowledge, optionally by type (for example decision, scope, method, goal) and standing. Use standing accepted for current guidance.",
            input: object(
                json!({"types":{"type":"array","items":{"type":"string"}},"standing":standing,"limit":{"type":"integer","minimum":1,"maximum":500},"revision":revision()}),
                &[],
            ),
            read_only: true,
        },
        Spec {
            name: "knowledge_get",
            operation: "knowledge.get",
            description: "Read one published document by id or path: its Markdown content, standing, rationale, links and backlinks, at an exact revision.",
            input: object(
                json!({"id":uuid(),"path":{"type":"string"},"revision":revision()}),
                &[],
            ),
            read_only: true,
        },
        Spec {
            name: "knowledge_links",
            operation: "knowledge.neighbors",
            description: "Follow typed links from a document (constrained_by, supersedes, references, …) in, out or both directions, up to depth 4.",
            input: object(
                json!({"id":uuid(),"depth":{"type":"integer","minimum":1,"maximum":4},"rels":{"type":"array","items":{"type":"string"}},"direction":{"type":"string","enum":["in","out","both"]},"limit":{"type":"integer","minimum":1,"maximum":100},"revision":revision()}),
                &["id"],
            ),
            read_only: true,
        },
        Spec {
            name: "knowledge_context",
            operation: "knowledge.context",
            description: "Prepare context for a feature request: the accepted decisions that apply (with any pending replacements), the method, open proposals, relevant documents, open questions and related work, at one revision. No lookup key needed.",
            input: object(
                json!({"request":{"type":"string","minLength":1},"revision":revision()}),
                &["request"],
            ),
            read_only: true,
        },
        Spec {
            name: "threads_list",
            operation: "threads.list",
            description: "List the delivery threads in your project.",
            input: object(json!({}), &[]),
            read_only: true,
        },
        Spec {
            name: "thread_status",
            operation: "team.get",
            description: "Read a delivery thread's state, progress, its bound baseline, coding attempts and any questions waiting for an answer. Reads stored state.",
            input: object(json!({"threadId":uuid()}), &["threadId"]),
            read_only: true,
        },
        Spec {
            name: "thread_steer",
            operation: "team.message",
            description: "Send guidance to a delivery thread's agent; it continues the same work with your message.",
            input: object(
                json!({"threadId":uuid(),"operationId":operation_id(),"message":{"type":"string","minLength":1}}),
                &["threadId", "operationId", "message"],
            ),
            read_only: false,
        },
        Spec {
            name: "thread_answer",
            operation: "team.answer",
            description: "Answer a question a delivery thread's agent asked you (questionId from thread_status); the same work then continues.",
            input: object(
                json!({"threadId":uuid(),"questionId":uuid(),"operationId":operation_id(),"answer":{"type":"string","minLength":1}}),
                &["threadId", "questionId", "operationId", "answer"],
            ),
            read_only: false,
        },
        Spec {
            name: "thread_retry",
            operation: "team.retry",
            description: "Retry a message delivery to a thread that exhausted its attempts (deliveryId from thread_status).",
            input: object(
                json!({"threadId":uuid(),"deliveryId":uuid(),"operationId":operation_id()}),
                &["threadId", "deliveryId", "operationId"],
            ),
            read_only: false,
        },
    ]
}

/// Studio operations these tools may call; anything else is refused before Studio.
pub fn operations() -> Vec<&'static str> {
    specs().into_iter().map(|s| s.operation).collect()
}

/// Tool definitions as `tools/list` returns them.
pub fn definitions() -> Vec<Value> {
    specs()
        .into_iter()
        .map(|s| {
            json!({
                "name": s.name,
                "description": s.description,
                "inputSchema": s.input,
                "annotations": {"readOnlyHint": s.read_only, "destructiveHint": false, "openWorldHint": false},
            })
        })
        .collect()
}

/// A Studio answer as an MCP tool result: the body on success, an error otherwise.
pub fn result(status: u16, body: Value) -> Value {
    let ok = (200..300).contains(&status);
    let structured = if ok {
        body
    } else {
        json!({"error":{"status":status,"message":body["error"].as_str().unwrap_or("The operation was refused.")}})
    };
    json!({
        "content": [{"type":"text","text":structured.to_string()}],
        "structuredContent": structured,
        "isError": !ok,
    })
}

/// The tools, each calling its Studio operation with the caller's verified grant.
pub fn tools(client: Option<FoundryAccess>) -> Vec<McpServerTool> {
    specs()
        .into_iter()
        .zip(definitions())
        .map(|(spec, definition)| {
            let client = client.clone();
            let operation = spec.operation;
            define_mcp_tool(
                serde_json::from_value(definition).expect("static System MCP tool definition"),
                move |arguments, context| {
                    let configured = client.clone();
                    async move {
                        let client = match configured {
                            Some(client) => client,
                            None => FoundryAccess::configured()?,
                        };
                        let auth = context
                            .auth
                            .as_ref()
                            .ok_or("Verified agent authorization required")?;
                        let (status, body) = client
                            .operation(auth, operation, Value::Object(arguments))
                            .await?;
                        Ok(serde_json::from_value(result(status, body))?)
                    }
                },
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_are_named_unique_and_map_to_studio_operations() {
        let defs = definitions();
        let names: Vec<_> = defs.iter().map(|d| d["name"].as_str().unwrap()).collect();
        let unique: std::collections::BTreeSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len());
        for expected in [
            "discovery_ask",
            "discovery_status",
            "discovery_reply",
            "knowledge_list",
            "thread_steer",
        ] {
            assert!(names.contains(&expected), "{expected}");
        }
        assert!(
            !names
                .iter()
                .any(|n| n.starts_with("agent_") || *n == "system_workflow")
        );
        assert!(
            !operations().contains(&"knowledge.publish"),
            "knowledge changes go through the Discovery agent"
        );
        for def in &defs {
            assert_eq!(def["inputSchema"]["type"], "object");
            assert_eq!(def["inputSchema"]["additionalProperties"], false);
        }
    }

    #[test]
    fn studio_refusals_become_tool_errors() {
        assert_eq!(result(200, json!({"ok":1}))["isError"], false);
        let refused = result(403, json!({"error":"Forbidden"}));
        assert_eq!(refused["isError"], true);
        assert_eq!(
            refused["structuredContent"]["error"]["message"],
            "Forbidden"
        );
    }
}

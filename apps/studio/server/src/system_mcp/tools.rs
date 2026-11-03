//! System's MCP tools. Each tool is one Studio operation under the caller's verified
//! grant: Discovery agent asks run in the team workspace sandbox, knowledge reads come
//! from the published files, and thread tools steer delivery minions. Names, schemas and
//! descriptions are the public contract; keep them stable.
use crate::error::AppError;
use axum::response::IntoResponse;
use serde_json::{Value, json};
use std::sync::OnceLock;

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
            description: "Ask the Discovery agent. It runs in your team's persistent workspace with the team knowledge on disk, and can research, draft and publish proposed knowledge and start delivery threads; this is the way to start work. Waits for the answer and usually returns it in this call: completed (result), failed (error.recovery says what to do), or input_required (answer with discovery_reply). A long turn returns working with an invocationId after about 50 seconds; then follow it with discovery_status. Pass continueInvocationId to ask a follow-up in the same conversation, so Discovery keeps what it already knows. Reuse the same idempotencyKey to recover a lost response without asking twice; a new key is a new ask.",
            input: object(
                json!({
                    "message":{"type":"string","minLength":1},
                    "idempotencyKey":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9._:-]+$","description":"Stable ID for this ask; retry an uncertain result with the same key and message."},
                    "continueInvocationId":{"type":"string","format":"uuid","description":"Optional invocationId of an earlier ask to continue its conversation. That ask must have finished."},
                    "outputSchema":{"type":"object","description":"Optional JSON Schema the final answer should match."}
                }),
                &["message", "idempotencyKey"],
            ),
            read_only: false,
        },
        Spec {
            name: "discovery_status",
            operation: "chief.get",
            description: "Read a Discovery agent ask that discovery_ask returned as working: working (poll again after pollAfterMs; progress shows steps done, recent tools and lastActivityAt, and progress.stalled explains a long silence), input_required (answer with discovery_reply), completed (result) or failed (error.recovery says what to do, for example when the agent's session ended before answering). Reads stored state.",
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
            description: "Search the team's published knowledge (OKF Markdown) by words. Results give each document's stable id, path, type, standing, the exact revision and a studioUrl where a person can open it.",
            input: object(
                json!({"query":{"type":"string","minLength":1},"standing":standing,"limit":{"type":"integer","minimum":1,"maximum":50},"revision":revision()}),
                &["query"],
            ),
            read_only: true,
        },
        Spec {
            name: "knowledge_list",
            operation: "knowledge.list",
            description: "List published knowledge, optionally by type (for example decision, scope, method, goal) and standing. Use standing accepted for current guidance. An empty list with revision null means nothing has been published yet.",
            input: object(
                json!({"types":{"type":"array","items":{"type":"string"}},"standing":standing,"limit":{"type":"integer","minimum":1,"maximum":500},"revision":revision()}),
                &[],
            ),
            read_only: true,
        },
        Spec {
            name: "knowledge_get",
            operation: "knowledge.get",
            description: "Read one published document by id or path: its Markdown content, standing, rationale, links and backlinks, at an exact revision. A proposal is accepted or rejected only by a person in Studio, never through this connector or an agent: to move one forward, give the person its studioUrl. A decided record's decided_revision is the proposal revision the person reviewed; recording the decision published a newer revision.",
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
            description: "Prepare context for a feature request at one revision. applicableDecisions and method are the complete required guidance, each with why it applies: accepted records linked by constrained_by/depends_on from the matched or seeded feature/scope, records whose applies_to matches, and methods scoped to the work. selection reports completeness, unresolved gaps, dependencies, excluded methods and omitted supporting items. Also returns pending replacements, open proposals, relevant documents, open questions and related work. No lookup key needed; seeds optionally names the feature or scope documents.",
            input: object(
                json!({"request":{"type":"string","minLength":1},"seeds":{"type":"array","maxItems":20,"items":uuid()},"revision":revision()}),
                &["request"],
            ),
            read_only: true,
        },
        Spec {
            name: "threads_list",
            operation: "threads.list",
            description: "List the delivery threads in your project, each with a studioUrl. To start a thread, ask the Discovery agent with discovery_ask.",
            input: object(json!({}), &[]),
            read_only: true,
        },
        Spec {
            name: "thread_status",
            operation: "team.get",
            description: "Read a delivery thread's state, progress, its bound baseline, coding attempts and any questions waiting for an answer. attention.waitingFor says what the thread is waiting for and whether a person must act; studioUrl opens the thread for them. Reads stored state.",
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
            description: "Retry a thread whose message delivery exhausted its attempts or was blocked on authority, or whose execution failed (deliveryId from thread_status). A failed execution continues in a new session. The thread owner's grant must still be active.",
            input: object(
                json!({"threadId":uuid(),"deliveryId":uuid(),"operationId":operation_id()}),
                &["threadId", "deliveryId", "operationId"],
            ),
            read_only: false,
        },
    ]
}

/// Studio operations these tools may call; anything else is refused before Studio.
#[cfg(test)]
fn operations() -> Vec<&'static str> {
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

/// A structured content value as an MCP tool result.
fn result(structured: Value, error: bool) -> Value {
    json!({
        "content": [{"type":"text","text":structured.to_string()}],
        "structuredContent": structured,
        "isError": error,
    })
}

/// A refusal a client can act on: a stable code, whether retrying can help, and the next step
/// for this tool. `message` is Studio's own wording for the person.
fn refusal(tool: &Tool, status: u16, message: &str) -> Value {
    let code = match status {
        400 => "invalid_input",
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not_found",
        409 => "conflict",
        410 => "gone",
        503 => "unavailable",
        _ if status >= 500 => "internal",
        _ => "refused",
    };
    let retryable = status >= 500;
    let recovery: String = match (code, tool.retry) {
        ("unavailable" | "internal", Retry::Read) => {
            "Nothing changed. Retry this read shortly.".into()
        }
        ("unavailable" | "internal", Retry::Key("idempotencyKey")) => format!(
            "The ask may not have reached the Discovery agent. Retry {} with the same idempotencyKey and message: it is delivered at most once. A new key starts a separate ask.",
            tool.name
        ),
        ("unavailable" | "internal", Retry::Key(key)) => format!(
            "The change may or may not have applied. Retry {} with the same {key} and arguments: it applies at most once.",
            tool.name
        ),
        ("unavailable" | "internal", Retry::Replay) => format!(
            "Retry {} with the same arguments; repeating it has no further effect.",
            tool.name
        ),
        ("forbidden", _) => "This connector's sign-in does not allow this in its project. If your access just changed, reconnect the System connector; otherwise ask a project administrator.".into(),
        ("unauthorized", _) => "Reconnect the System connector to sign in again.".into(),
        ("not_found", _) => "Check the ID. Only items in this connector's project, that you can read, are visible.".into(),
        ("conflict", _) => "Read the current state (for example with thread_status, knowledge_get or discovery_status) and retry with up-to-date arguments, or a new key if this one named a different request.".into(),
        ("gone", _) => "That conversation has ended. Start a new ask with discovery_ask and a new idempotencyKey.".into(),
        _ => "Correct the arguments as the message describes and call again.".into(),
    };
    json!({"error":{"code":code,"status":status,"message":message,"retryable":retryable,"recovery":recovery}})
}

/// How a client safely retries a tool after an uncertain or failed call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Retry {
    /// A read changes nothing; it can simply run again.
    Read,
    /// A change keyed by this argument applies at most once per key.
    Key(&'static str),
    /// Repeating the same arguments has no further effect.
    Replay,
}

impl Retry {
    fn of(spec: &Spec) -> Self {
        if spec.read_only {
            Self::Read
        } else if spec.input["properties"].get("idempotencyKey").is_some() {
            Self::Key("idempotencyKey")
        } else if spec.input["properties"].get("operationId").is_some() {
            Self::Key("operationId")
        } else {
            Self::Replay
        }
    }
}

/// A tool as `tools/call` runs it: its Studio operation and compiled input schema.
pub struct Tool {
    pub name: &'static str,
    pub operation: &'static str,
    retry: Retry,
    validator: jsonschema::Validator,
}

impl Tool {
    /// The MCP arguments check: every schema issue, joined, with the argument path.
    pub fn validate(&self, arguments: &Value) -> Result<(), String> {
        let issues: Vec<String> = self
            .validator
            .iter_errors(arguments)
            .map(|error| {
                let path = error
                    .instance_path()
                    .as_str()
                    .trim_start_matches('/')
                    .replace('/', ".");
                if path.is_empty() {
                    error.to_string()
                } else {
                    format!("{path}: {error}")
                }
            })
            .collect();
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues.join("; "))
        }
    }
}

/// Only these tools exist; any other name is refused before Studio runs anything.
pub fn find(name: &str) -> Option<&'static Tool> {
    static TOOLS: OnceLock<Vec<Tool>> = OnceLock::new();
    TOOLS
        .get_or_init(|| {
            specs()
                .into_iter()
                .map(|spec| Tool {
                    name: spec.name,
                    operation: spec.operation,
                    retry: Retry::of(&spec),
                    validator: jsonschema::validator_for(&spec.input)
                        .expect("static System MCP tool schema"),
                })
                .collect()
        })
        .iter()
        .find(|tool| tool.name == name)
}

/// Studio's answer as a tool result. Internal failures never reach the client; Studio's
/// availability messages are written for people and pass through.
pub fn outcome(tool: &Tool, outcome: Result<Value, AppError>) -> Value {
    match outcome {
        Ok(body) => result(body, false),
        Err(error) => {
            let message = error.to_string();
            // Converting logs internal failures and gives the same status as the endpoint.
            let status = error.into_response().status().as_u16();
            let message = match status {
                503 => message,
                500.. => "Studio could not complete this request.".into(),
                _ => message,
            };
            result(refusal(tool, status, &message), true)
        }
    }
}

/// Connection-era clients (before 2026-07-28) require structured content to be an object,
/// so a list result is wrapped as `{"result": [...]}` for them.
pub fn for_era(mut result: Value, modern: bool) -> Value {
    if !modern
        && let Some(content) = result.get("structuredContent")
        && !content.is_object()
    {
        result["structuredContent"] = json!({"result": content});
    }
    result
}

/// Arguments that do not match the tool's schema, as a structured tool error.
pub fn invalid_arguments(tool: &Tool, issues: &str) -> Value {
    let message = format!("Invalid arguments for tool {}: {issues}", tool.name);
    result(refusal(tool, 400, &message), true)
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
    fn arguments_are_checked_against_the_schema() {
        let tool = find("thread_steer").unwrap();
        assert_eq!(tool.operation, "team.message");
        let issues = tool
            .validate(&json!({"threadId":"x","extra":1}))
            .unwrap_err();
        assert!(
            issues.contains("operationId") && issues.contains("extra"),
            "{issues}"
        );
        let invalid = invalid_arguments(tool, &issues);
        assert_eq!(invalid["isError"], true);
        assert_eq!(
            invalid["structuredContent"]["error"]["code"],
            "invalid_input"
        );
        assert!(find("threads_list").unwrap().validate(&json!({})).is_ok());
        assert!(find("agent_start").is_none() && find("system_workflow").is_none());
    }

    #[test]
    fn studio_refusals_become_tool_errors() {
        let (read, ask, steer, reply) = (
            find("knowledge_list").unwrap(),
            find("discovery_ask").unwrap(),
            find("thread_steer").unwrap(),
            find("discovery_reply").unwrap(),
        );
        let unavailable = || AppError::Unavailable("The knowledge store is restarting.".into());
        let busy = outcome(read, Err(unavailable()));
        let error = &busy["structuredContent"]["error"];
        assert_eq!(
            (error["status"].as_u64(), error["code"].as_str()),
            (Some(503), Some("unavailable"))
        );
        assert_eq!(
            error["message"], "The knowledge store is restarting.",
            "Studio's own wording passes through"
        );
        assert_eq!(error["retryable"], true);
        let recovery = |tool, error| {
            outcome(tool, Err(error))["structuredContent"]["error"]["recovery"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert!(
            recovery(read, unavailable()).starts_with("Nothing changed"),
            "a read names no operationId"
        );
        assert!(recovery(ask, unavailable()).contains("same idempotencyKey"));
        assert!(recovery(steer, unavailable()).contains("same operationId"));
        assert!(recovery(reply, unavailable()).contains("same arguments"));
        assert!(recovery(ask, AppError::Forbidden).contains("reconnect"));
        let internal = outcome(
            read,
            Err(AppError::Internal(anyhow::anyhow!(
                "pool timed out at 10.0.0.4"
            ))),
        );
        assert_eq!(
            internal["structuredContent"]["error"]["message"],
            "Studio could not complete this request."
        );
        let missing = outcome(read, Err(AppError::NotFound));
        assert_eq!(missing["isError"], true);
        assert_eq!(missing["structuredContent"]["error"]["status"], 404);
        assert_eq!(missing["structuredContent"]["error"]["retryable"], false);
        let listed = outcome(read, Ok(json!([1, 2])));
        assert_eq!(listed["isError"], false);
        assert_eq!(
            for_era(listed.clone(), true)["structuredContent"],
            json!([1, 2])
        );
        assert_eq!(
            for_era(listed, false)["structuredContent"],
            json!({"result": [1, 2]})
        );
        let refused = outcome(steer, Err(AppError::Forbidden));
        assert_eq!(refused["isError"], true);
        assert_eq!(refused["structuredContent"]["error"]["code"], "forbidden");
    }
}

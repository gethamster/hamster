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
            description: "Ask the Discovery agent. It runs in your team's persistent workspace with the team knowledge on disk, and can research, draft and publish knowledge and start delivery threads. Waits for the answer and usually returns it in this call: completed (result), failed, or input_required (answer with discovery_reply). A long turn returns working with an invocationId after about 50 seconds; then follow it with discovery_status. Reuse the same idempotencyKey to recover a lost response without starting twice.",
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
            description: "Read a Discovery agent ask that discovery_ask returned as working: working (poll again after pollAfterMs), input_required (answer with discovery_reply), completed (result) or failed. Reads stored state.",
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
            description: "Prepare context for a feature request at one revision. applicableDecisions and method are the complete required guidance, each with why it applies: accepted records linked by constrained_by/depends_on from the matched or seeded feature/scope, records whose applies_to matches, and methods scoped to the work. selection reports completeness, unresolved gaps, dependencies, excluded methods and omitted supporting items. Also returns pending replacements, open proposals, relevant documents, open questions and related work. No lookup key needed; seeds optionally names the feature or scope documents.",
            input: object(
                json!({"request":{"type":"string","minLength":1},"seeds":{"type":"array","maxItems":20,"items":uuid()},"revision":revision()}),
                &["request"],
            ),
            read_only: true,
        },
        Spec {
            name: "memory_remember",
            operation: "memory.remember",
            description: "Remember a private fact or preference for you alone, immediately and durably. Use origin explicit only for something you were directly asked to remember. Omit factId to add a fact; pass factId and expectedVersion to correct one. The receipt names the fact, version, private scope and outcome (created, updated, confirmed, unchanged or restored). Retry an uncertain result with the same operationId.",
            input: object(
                json!({"operationId":operation_id(),"body":{"type":"string","minLength":1,"maxLength":4000},"title":{"type":"string","minLength":1,"maxLength":200},"origin":{"type":"string","enum":["explicit"]},"factId":uuid(),"expectedVersion":{"type":"integer","minimum":1},"validUntil":{"type":"string","format":"date","description":"Optional date after which this is past context."}}),
                &["operationId", "body", "origin"],
            ),
            read_only: false,
        },
        Spec {
            name: "memory_forget",
            operation: "memory.forget",
            description: "Forget one of your private facts by its exact factId and current version. It leaves recall, search and new context, and dreaming cannot re-learn it from evidence it already saw; remembering it again deliberately restores it. Earlier stored versions and transcripts already delivered are retained history, not erased.",
            input: object(
                json!({"operationId":operation_id(),"factId":uuid(),"expectedVersion":{"type":"integer","minimum":1}}),
                &["operationId", "factId", "expectedVersion"],
            ),
            read_only: false,
        },
        Spec {
            name: "memory_search",
            operation: "memory.search",
            description: "Search your private memory by words. Results are ordered deterministically (protected first, then relevance) with citations, and report total, complete and nextOffset; a partial page is never the whole set.",
            input: object(
                json!({"query":{"type":"string","minLength":1,"maxLength":2000},"limit":{"type":"integer","minimum":1,"maximum":50},"offset":{"type":"integer","minimum":0,"maximum":10000}}),
                &["query"],
            ),
            read_only: true,
        },
        Spec {
            name: "memory_recall",
            operation: "memory.recall",
            description: "List your private memory within the recall budget, protected facts first, with total, complete and nextOffset for the rest.",
            input: object(
                json!({"limit":{"type":"integer","minimum":1,"maximum":50},"offset":{"type":"integer","minimum":0,"maximum":10000}}),
                &[],
            ),
            read_only: true,
        },
        Spec {
            name: "memory_dreaming",
            operation: "memory.dreaming",
            description: "Read or change background consolidation of your private memory: status, enable (consent to capturing your private conversation messages as bounded evidence), disable (discard unprocessed evidence) or run (consolidate now). Explicit remember and forget work the same either way.",
            input: object(
                json!({"action":{"type":"string","enum":["status","enable","disable","run"]}}),
                &["action"],
            ),
            read_only: false,
        },
        Spec {
            name: "memory_lesson_share",
            operation: "memory.lesson_share",
            description: "Decide a private lesson offer from dreaming: share it into this project as a proposed lesson (it gains no authority until the team accepts its exact revision), or decline it.",
            input: object(
                json!({"operationId":operation_id(),"offerId":uuid(),"decision":{"type":"string","enum":["share","decline"]},"projectId":uuid()}),
                &["operationId", "offerId", "decision"],
            ),
            read_only: false,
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
            description: "Read a delivery thread's state, progress, its bound baseline, coding attempts and any questions waiting for an answer. attention.waitingFor says what the thread is waiting for and whether a person must act. Reads stored state.",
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
            description: "Retry a message delivery to a thread that exhausted its attempts or was blocked on authority (deliveryId from thread_status). The thread owner's grant must still be active.",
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

/// A Studio answer as an MCP tool result: the body on success, an error otherwise.
fn result(status: u16, body: Value) -> Value {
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

/// A tool as `tools/call` runs it: its Studio operation and compiled input schema.
pub struct Tool {
    pub name: &'static str,
    pub operation: &'static str,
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
                    validator: jsonschema::validator_for(&spec.input)
                        .expect("static System MCP tool schema"),
                })
                .collect()
        })
        .iter()
        .find(|tool| tool.name == name)
}

/// Studio's answer as a tool result. Infrastructure failures never reach the agent.
pub fn outcome(outcome: Result<Value, AppError>) -> Value {
    match outcome {
        Ok(body) => result(200, body),
        Err(error) => {
            let message = error.to_string();
            // Converting logs internal failures and gives the same status as the endpoint.
            let status = error.into_response().status().as_u16();
            let message = if status >= 500 {
                "Studio unavailable; reconcile with the original operationId before retrying".into()
            } else {
                message
            };
            result(status, json!({"error": message}))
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
pub fn invalid_arguments(name: &str, issues: &str) -> Value {
    let message = format!("Invalid arguments for tool {name}: {issues}");
    json!({
        "content": [{"type":"text","text":message}],
        "structuredContent": {"error":{"code":"invalid_input","message":message,"retryable":false}},
        "isError": true,
    })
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
            "memory_remember",
            "memory_forget",
            "memory_search",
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
        let invalid = invalid_arguments("thread_steer", &issues);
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
        let busy = outcome(Err(AppError::Unavailable("busy".into())));
        assert_eq!(busy["structuredContent"]["error"]["status"], 503);
        assert!(
            busy["structuredContent"]["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("Studio unavailable")
        );
        let missing = outcome(Err(AppError::NotFound));
        assert_eq!(missing["isError"], true);
        assert_eq!(missing["structuredContent"]["error"]["status"], 404);
        let listed = outcome(Ok(json!([1, 2])));
        assert_eq!(listed["isError"], false);
        assert_eq!(
            for_era(listed.clone(), true)["structuredContent"],
            json!([1, 2])
        );
        assert_eq!(
            for_era(listed, false)["structuredContent"],
            json!({"result": [1, 2]})
        );
        assert_eq!(result(200, json!({"ok":1}))["isError"], false);
        let refused = result(403, json!({"error":"Forbidden"}));
        assert_eq!(refused["isError"], true);
        assert_eq!(
            refused["structuredContent"]["error"]["message"],
            "Forbidden"
        );
    }
}

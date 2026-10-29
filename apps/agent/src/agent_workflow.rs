//! Direct MCP capabilities reuse Foundry's existing workspace API and authorization.
use crate::agent_access::{FoundryAccess, OPERATIONS};
use adam::channels::mcp::{McpServerTool, define_mcp_tool};
use serde_json::json;

/// `client` is injected by owner-boundary tests; production resolves configuration per call.
pub fn workflow_tool(client: Option<FoundryAccess>) -> McpServerTool {
    let definition = serde_json::from_value(json!({
        "name":"system_workflow",
        "description":"Work directly with your authorized System project through Foundry. Team knowledge is OKF Markdown files at exact revisions: search, look up and traverse it, and publish file snapshots against a base revision. There is no document editor. Mutations require a stable operationId; retry uncertain results with the identical arguments. Read current state before changing it. threads.command takes threadId, operationId, action, payload, expectedVersion; Foundry enforces allowed actions and current policy. Approval/release and decision acceptance require an explicit human decision on the exact revision. No model invocation is needed for these operations.",
        "inputSchema":{"type":"object","properties":{
            "operation":{"type":"string","enum":OPERATIONS},
            "arguments":{"type":"object","description":"team.start: {threadId,operationId,message} admits asynchronous Chief work and returns stored status. team.message: {threadId,operationId,message} queues an authorized follow-up to the same continuing session. team.get: {threadId} reads progress/questions without inference. team.answer: {threadId,questionId,operationId,answer} records the assigned member answer and queues the same work. knowledge.accepted: {applicability?} returns exact accepted source files; publication does not accept them. knowledge.read: {revision?}, returns exact published files for the authorized project. knowledge.publish: {operationId,expectedRevision,files:[{id,path,content}]}, replaces the full project knowledge snapshot with UTF-8 OKF files; expectedRevision is null only for an empty project. Knowledge files are filesystem/S3 based; frontmatter supabuild.links and Markdown links form the graph. knowledge.search: {query,standing?,limit?,revision?} lexical search returning stable IDs, paths, exact revision and standing (accepted, proposed, historical, reference). knowledge.list: {types?,standing?,limit?,revision?}. knowledge.get: {id|path,revision?} returns content, links and backlinks. knowledge.neighbors: {id,depth?,rels?,direction?,limit?,revision?} traverses typed OKF links. projects.list, threads.list: {}. threads.get: {threadId}. threads.create: {operationId,idea,threadKind?,parentThreadIds?}. threads.command: {threadId,operationId,action,payload,expectedVersion?}. conversations.get: {conversationId}. conversations.create: {operationId,threadId?}. conversations.message: {conversationId,operationId,text}. Use authoritative IDs and current versions from prior results. threads.command actions and their payloads follow the Foundry workspace contract; build and release return durable command receipts."}
        },"required":["operation","arguments"],"additionalProperties":false},
        "annotations":{"title":"System workspace","readOnlyHint":false,"destructiveHint":true,"idempotentHint":false,"openWorldHint":true}
    })).expect("static System workflow tool schema");
    define_mcp_tool(definition, move |arguments, context| {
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
            let operation = arguments
                .get("operation")
                .and_then(serde_json::Value::as_str)
                .ok_or("Missing operation")?;
            let input = arguments
                .get("arguments")
                .cloned()
                .ok_or("Missing arguments")?;
            let (status, body) = client.operation(auth, operation, input).await?;
            // Keep the owner's exact JSON and IDs. HTTP status adds an unambiguous retry class
            // without changing the typed domain payload; rejection is never a successful tool.
            let envelope = json!({"httpStatus":status,"data":body});
            Ok(serde_json::from_value(json!({
                "content":[{"type":"text","text":serde_json::to_string(&envelope)?}],
                "structuredContent":envelope,
                "isError":!(200..300).contains(&status)
            }))?)
        }
    })
}

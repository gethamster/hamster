//! Studio owns memory. Adam recalls fresh, audience-filtered facts on every turn.
use crate::client::StudioClient;
use adam::{
    BoxError, BoxFuture, MemoryCompactionCompletedContext, MemoryProvider, MemoryRecallMessage,
    MemoryRecallResult, MemoryTurnStartedContext,
};
use adam_protocol::{ModelMessage, UserMessageContent};
use serde_json::json;

pub struct StudioMemory;

fn finish_only(context: &crate::contracts::ExecutionContext) -> bool {
    context.automation_grant_id.is_some()
        && context
            .capabilities
            .iter()
            .any(|capability| capability == "invocation.finish")
        && context
            .capabilities
            .iter()
            .all(|capability| matches!(capability.as_str(), "invocation.finish" | "invocation.get"))
}

async fn recall(
    operation: &adam::MemoryOperationContext,
    query: &str,
) -> Result<MemoryRecallResult, BoxError> {
    let session = operation.session.session();
    crate::external_native::admit(session).await?;
    let client = StudioClient::from_callback_session(session, None)?;
    // Only a fresh owning context can close recall. Revocation and admission errors propagate.
    let authority = client.context().await?;
    if finish_only(&authority)
        || !authority
            .capabilities
            .iter()
            .any(|capability| capability == "memory.recall")
    {
        return Ok(None);
    }
    // Automation receives explicitly scoped evidence in the invocation.
    let search = authority.automation_grant_id.is_none()
        && !query.trim().is_empty()
        && authority
            .capabilities
            .iter()
            .any(|capability| capability == "knowledge.search");
    // Both endpoints independently revalidate their audience. Fetch concurrently,
    // then retain the original memory-first output and context budget.
    let (memory, knowledge) = tokio::join!(
        client.execute("memory.recall", json!({"limit":20})),
        async {
            if search {
                client
                    .execute("knowledge.search", json!({"query":query,"limit":5}))
                    .await
                    .map(Some)
            } else {
                Ok(None)
            }
        },
    );
    let memory = memory?;
    let mut messages = Vec::new();
    let mut budget = 12000usize;
    for record in memory["items"].as_array().into_iter().flatten() {
        let body = record["body"].as_str().unwrap_or("");
        let content = format!(
            "Remembered fact [{}; version {}; {}]: {}",
            record["id"], record["version"], record["origin"], body
        );
        if content.len() > budget {
            continue;
        }
        budget -= content.len();
        messages.push(MemoryRecallMessage {
            id: record["id"].as_str().map(String::from),
            content,
        });
    }
    if budget > 1000
        && let Some(result) = knowledge?
    {
        for record in result["items"].as_array().into_iter().flatten() {
            let body = record["body"].as_str().unwrap_or("");
            let excerpt: String = body.chars().take(1800).collect();
            let content = format!(
                "Knowledge citation [{}; version {}; source {} version {}]: {}\n{}",
                record["id"],
                record["version"],
                record["sourceResourceId"],
                record["sourceVersion"],
                record["title"].as_str().unwrap_or(""),
                excerpt
            );
            if content.len() > budget {
                continue;
            }
            budget -= content.len();
            messages.push(MemoryRecallMessage {
                id: record["id"].as_str().map(String::from),
                content,
            });
        }
    }
    Ok(if messages.is_empty() {
        None
    } else {
        Some(messages)
    })
}
impl MemoryProvider for StudioMemory {
    fn recall_turn_started(
        &self,
        context: MemoryTurnStartedContext,
    ) -> BoxFuture<'_, Result<MemoryRecallResult, BoxError>> {
        Box::pin(async move {
            let query = context
                .turn
                .input
                .iter()
                .rev()
                .find_map(|message| match message {
                    ModelMessage::User {
                        content: UserMessageContent::Text(text),
                        ..
                    } => Some(text.chars().take(1500).collect::<String>()),
                    _ => None,
                })
                .unwrap_or_default();
            recall(&context.operation, &query).await
        })
    }
    fn recall_compaction_completed(
        &self,
        context: MemoryCompactionCompletedContext,
    ) -> BoxFuture<'_, Result<MemoryRecallResult, BoxError>> {
        Box::pin(async move { recall(&context.operation, "").await })
    }
    fn has_compaction_recall(&self) -> bool {
        true
    }
    // Capture is deliberately absent: turns aren't facts, and model inference must cite evidence
    // through the durable memory.remember capability, preserving explicit human instructions.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_trusted_grant_bound_finish_phase_skips_recall() {
        let original = json!({"organizationId":"org","actorId":"actor","initiatingActorId":"human",
            "conversationId":"conversation","audience":["actor"],"projectId":null,
            "resourceId":"work","policyRevision":7,"automationGrantId":"grant",
            "externalGrantId":null,"capabilities":[]});
        for (grant, capabilities, expected) in [
            (None, vec!["invocation.finish"], false),
            (Some("grant"), vec![], false),
            (Some("grant"), vec!["invocation.get"], false),
            (Some("grant"), vec!["invocation.finish"], true),
            (
                Some("grant"),
                vec!["invocation.finish", "invocation.get"],
                true,
            ),
            (
                Some("grant"),
                vec!["invocation.finish", "memory.recall"],
                false,
            ),
            (
                Some("grant"),
                vec!["invocation.finish", "knowledge.search"],
                false,
            ),
            (
                Some("grant"),
                vec!["invocation.finish", "workspace.command"],
                false,
            ),
            (
                Some("grant"),
                vec!["invocation.finish", "execution.signal_finish_only"],
                false,
            ),
        ] {
            let context = crate::contracts::ExecutionContext {
                automation_grant_id: grant.map(String::from),
                capabilities: capabilities.into_iter().map(String::from).collect(),
                ..serde_json::from_value(original.clone()).unwrap()
            };
            assert_eq!(finish_only(&context), expected);
        }
    }
}

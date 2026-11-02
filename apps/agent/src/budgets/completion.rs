//! An accepted work report closes the native turn without buying another model call.
use super::{Policy, error, now_ms, policy};
use crate::{client::StudioClient, contracts::ExecutionContext, workflows::InvocationFinish};
use adam::model::{
    FinishReason, ModelError, ModelRequest, ModelResult, ModelStream, ModelStreamPart,
};
use adam_protocol::{
    AssistantContentPart, AssistantMessageContent, ModelMessage, ToolContentPart, ToolResultOutput,
};
use serde_json::{Value, json};

fn candidate(request: &ModelRequest) -> Option<InvocationFinish> {
    let (last, previous) = request.messages.split_last()?;
    let ModelMessage::Tool { content, .. } = last else {
        return None;
    };
    let ToolContentPart::ToolResult {
        tool_call_id,
        tool_name,
        output: ToolResultOutput::Json { value },
        ..
    } = content.last()?
    else {
        return None;
    };
    if tool_name != "system_invocation_finish"
        || tool_call_id.is_empty()
        || value["state"] != "completion_pending"
        || !value["error"].is_null()
        || value["isError"] == true
    {
        return None;
    }
    let called = previous
        .iter()
        .rev()
        .find(|message| !matches!(message, ModelMessage::Tool { .. }))?;
    let ModelMessage::Assistant {
        content: AssistantMessageContent::Parts(parts),
        ..
    } = called
    else {
        return None;
    };
    parts.iter().find_map(|part| {
        let AssistantContentPart::ToolCall {
            tool_call_id: called_id,
            tool_name: called_name,
            input,
            provider_executed,
            ..
        } = part
        else {
            return None;
        };
        if called_id != tool_call_id || called_name != tool_name || *provider_executed == Some(true)
        {
            return None;
        }
        let finish: InvocationFinish = serde_json::from_value(input.clone()).ok()?;
        (value["invocationId"] == finish.invocation_id
            && value["operationId"] == finish.operation_id
            && !finish.operation_id.is_empty()
            && !finish.summary.trim().is_empty()
            && !finish.source_refs.is_empty())
        .then_some(finish)
    })
}

fn confirmed(
    finish: &InvocationFinish,
    policy: &Policy,
    scope: &Value,
    context: &ExecutionContext,
    record: &Value,
) -> bool {
    let request = &record["workRef"]["completionRequest"];
    let Some(mut stored) = request.as_object().cloned() else {
        return false;
    };
    stored.remove("policyRevision");
    stored.remove("audience");
    let Ok(stored) = serde_json::from_value::<InvocationFinish>(Value::Object(stored)) else {
        return false;
    };
    let session = scope["rootSessionId"]
        .as_str()
        .or_else(|| scope["sessionId"].as_str());
    context.automation_grant_id.is_some()
        && context
            .capabilities
            .iter()
            .any(|cap| cap == "invocation.finish")
        && context
            .capabilities
            .iter()
            .any(|cap| cap == "invocation.get")
        && record["id"] == finish.invocation_id
        && policy.invocation_id.as_deref() == Some(finish.invocation_id.as_str())
        && matches!(policy.kind.as_str(), "bounded_calls" | "strict_tokens")
        && policy.deadline_unix_ms > now_ms()
        && record["state"] == "running"
        && matches!(
            record["action"].as_str(),
            Some("agent.invoke" | "agent.continue")
        )
        && record["orgId"] == context.organization_id
        && record["grantId"] == json!(context.automation_grant_id)
        && context.conversation_id.as_deref() == scope["conversationId"].as_str()
        && record["workRef"]["conversationId"] == scope["conversationId"]
        && session.is_some()
        && record["workRef"]["sessionId"].as_str() == session
        && record["workRef"]["cancelConfirmed"] != true
        && record["workRef"]["nativeRuntimeTerminal"].is_null()
        && request["policyRevision"] == context.policy_revision
        && request["audience"] == json!(context.audience)
        && serde_json::to_value(stored).ok() == serde_json::to_value(finish).ok()
}

pub(super) async fn accepted(
    client: &StudioClient,
    request: &ModelRequest,
    provider: &str,
    model: &str,
) -> ModelResult<Option<ModelStream>> {
    let Some(finish) = candidate(request) else {
        return Ok(None);
    };
    if request.is_aborted() {
        return Err(ModelError::Aborted);
    }
    let scope = client.broker_scope();
    let current = policy(client, &scope, provider, model).await?;
    if current.invocation_id.as_deref() != Some(finish.invocation_id.as_str()) {
        return Ok(None);
    }
    let context = client.context().await.map_err(error)?;
    let record = client
        .execute("invocation.get", json!({"id":finish.invocation_id}))
        .await
        .map_err(error)?;
    if !confirmed(&finish, &current, &scope, &context, &record) {
        return Err(error(
            "The accepted completion no longer has current owning authority",
        ));
    }
    if request.is_aborted() {
        return Err(ModelError::Aborted);
    }
    // The report is already accepted; use Adam's intentional no-delivery control.
    // A finish-only or empty-text stream triggers empty-response recovery and another call.
    // Studio still verifies normal closure and settled usage before publishing the report.
    Ok(Some(Box::pin(futures::stream::iter([
        Ok(ModelStreamPart::TextStart {
            id: "accepted-completion".into(),
            provider_metadata: None,
        }),
        Ok(ModelStreamPart::TextDelta {
            id: "accepted-completion".into(),
            delta: adam_tasks::EMPTY_DELIVERY_SENTINEL.into(),
        }),
        Ok(ModelStreamPart::TextEnd {
            id: "accepted-completion".into(),
            provider_metadata: None,
        }),
        Ok(ModelStreamPart::Finish {
            finish_reason: FinishReason::Stop,
            usage: Default::default(),
            provider_metadata: None,
        }),
    ]))))
}

//! Human transports keep authority and delivery receipts in Studio.
pub mod backend;
pub mod deliveries;
pub mod email;
pub mod email_transport;
pub mod ingress;
pub mod observations;
pub mod outreach;
pub mod prewarm;
pub mod slack;
mod slack_audience;
pub mod work_continuation;

use adam::HookContext;
use adam_protocol::StreamEvent;
use adam_protocol::UserContent;
use serde_json::json;

/// Text a person wrote, arriving on a channel the Eve parser does not see (Slack, email, work
/// continuations). Like Eve input, it cannot carry the reserved tag that marks Studio's context.
pub(crate) fn member_text(text: &str) -> String {
    let UserContent::Text(text) =
        adam::channels::eve::neutralize_host_context_prefix(UserContent::Text(text.to_owned()))
    else {
        unreachable!("text content stays text");
    };
    text
}

pub async fn committed_event(event: StreamEvent, ctx: HookContext) -> anyhow::Result<()> {
    if let Err(error) = observe(event, ctx).await {
        tracing::error!(failure=%error,"Committed observation requires reconciliation; runtime source event retained");
    }
    Ok(())
}

async fn observe(event: StreamEvent, ctx: HookContext) -> anyhow::Result<()> {
    let Some(event_id) = event.id().filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    let session = ctx.session.session();
    crate::external_native::admit(session).await?;
    if session.auth.current.is_none() {
        return Ok(());
    }
    let specialist = match ctx.agent.node_id.as_deref() {
        None | Some("__root__") => None,
        Some("subagents/researcher") => Some("researcher"),
        Some("subagents/signals-investigator") => Some("signals-investigator"),
        Some("subagents/product-author") => Some("product-author"),
        Some("subagents/architect") => Some("architect"),
        Some("subagents/planner") => Some("planner"),
        Some("subagents/delivery-steward") => Some("delivery-steward"),
        Some("subagents/knowledge-curator") => Some("knowledge-curator"),
        _ => anyhow::bail!("Unknown committed observation node"),
    };
    // HookContext owns this immutable admitted-step snapshot; it is not the original turn author.
    let client = crate::client::StudioClient::from_callback_session(session, specialist)?;
    if event.event_type() == "turn.started" {
        client.context().await?;
        crate::guidance::register_client(&session.id, client.clone());
    }
    let mut scope = client.broker_scope();
    if !session.turn.id.is_empty() {
        let turn = &session.turn;
        scope["turnId"] = json!(turn.id);
        scope["turnSequence"] = json!(turn.sequence);
        scope["authority"] = json!("emitting-step");
    }
    let input_request_ids: Vec<_> = match &event.body {
        adam_protocol::StreamEventBody::InputRequested(data) => data
            .requests
            .iter()
            .take(100)
            .map(|request| request.request_id.as_str())
            .collect(),
        _ => vec![],
    };
    let result = observations::enqueue(&json!({
        "scope":scope,"resourceId":scope["conversationId"],
        "producer":"system-agent:committed-runtime", "operationId":event_id,
        "direction":"observe", "kind":event.event_type(),
                "payload":{"sessionId":session.id,"eventId":event_id,"eventType":event.event_type(),"inputRequestIds":input_request_ids}
    })).await?;
    // Hooks observe committed events; they cannot authorize or veto the operation.
    // Private journal survives restart; minute dispatcher retries the same event ID.
    if result.is_err() {
        tracing::warn!(
            event_id,
            "Studio observation enqueue unavailable; metadata persisted for retry"
        );
    }
    Ok(())
}

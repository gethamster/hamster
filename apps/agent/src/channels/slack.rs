use super::backend;
use adam_channel_slack::{
    inbound::SlackMessage,
    slack_channel::{
        SlackChannelConfig, SlackChannelEvents, SlackEventContext, SlackInboundMessageContext,
        SlackMentionResult,
    },
};
use anyhow::{Context, ensure};
use serde_json::{Value, json};
use std::sync::Arc;

pub fn channel() -> adam::Export {
    let handler: adam_channel_slack::slack_channel::SlackMessageHandler =
        Arc::new(|ctx, message| Box::pin(inbound(ctx, message)));
    let mut events = SlackChannelEvents::default();
    // Replace every provider side effect; only the outbox below may post a human message.
    macro_rules! quiet { ($($field:ident),*) => { $(events.$field = Some(Arc::new(|_,_,_| Box::pin(async { Ok(()) })));)* }; }
    quiet!(
        approval_candidate,
        approval_settled,
        turn_started,
        actions_requested,
        action_partial,
        action_result,
        message_appended,
        reasoning_appended,
        reasoning_completed,
        turn_failed,
        turn_cancelled,
        session_waiting,
        authorization_completed,
        turn_completed,
        session_completed
    );
    events.session_failed = Some(Arc::new(|_, _| Box::pin(async { Ok(()) })));
    events.authorization_required = Some(Arc::new(|_, _, _| Box::pin(async { Ok(()) })));
    // Native pending inputs remain in Adam's committed stream. The global hook enqueues
    // their source IDs; only authenticated Studio UI may settle a protected decision.
    events.input_requested = Some(Arc::new(|data, channel, _, _| {
        Box::pin(async move {
            for request in data.requests {
                if request.kind == adam_protocol::InputRequestKind::Question
                    && request.action.tool_name == "ask_question"
                {
                    let options = request
                        .options
                        .as_ref()
                        .map(|options| {
                            options
                                .iter()
                                .map(|option| format!("{}: {}", option.id, option.label))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .unwrap_or_default();
                    let text = format!(
                        "{}\n{}\nReply with `answer {}: your answer or option ID`.",
                        request.prompt, options, request.request_id
                    );
                    deliver(&channel, &format!("question:{}", request.request_id), &text).await?;
                }
            }
            Ok(())
        })
    }));
    events.message_completed = Some(Arc::new(|data, channel, _| {
        Box::pin(async move {
            if data.finish_reason != adam_protocol::AssistantStepFinishReason::Stop {
                return Ok(());
            }
            if let Some(text) = data.message.filter(|text| !text.trim().is_empty()) {
                deliver(
                    &channel,
                    &format!(
                        "reply:{}:{}:{}",
                        data.turn_id, data.step_index, data.sequence
                    ),
                    &text,
                )
                .await?;
            }
            Ok(())
        })
    }));
    let base = adam_channel_slack::slack_channel::slack_channel(SlackChannelConfig {
        on_message: Some(handler.clone()),
        on_app_mention: Some(handler.clone()),
        on_direct_message: Some(handler),
        on_event: Some(Arc::new(|_, _| Box::pin(async { Ok(()) }))),
        on_input_response: Some(Arc::new(|_, _| Box::pin(async { Ok(None) }))),
        events,
        turn_policy: Some(adam_protocol::TurnPolicy::Queue),
        ..Default::default()
    });
    super::prewarm::attach_route(base, "slack").into_export()
}

async fn inbound(
    ctx: SlackInboundMessageContext,
    message: SlackMessage,
) -> Result<SlackMentionResult, adam_channel_slack::BoxError> {
    let Some(author) = message
        .author
        .as_ref()
        .filter(|author| !author.is_bot && !author.is_me)
    else {
        return Ok(None);
    };
    let is_dm = message.raw.get("channel_type").and_then(Value::as_str) == Some("im");
    let is_reply = message.thread_ts != message.ts;
    if !(ctx.is_bot_mentioned() || is_dm || is_reply) {
        return Ok(None);
    }
    let connection =
        std::env::var("SYSTEM_SLACK_CONNECTION_ID").context("Slack connection not configured")?;
    let workspace = message
        .team_id
        .as_ref()
        .context("Slack workspace identity required")?;
    if super::outreach::reply(&message, &ctx.slack.requester()).await? {
        return Ok(None);
    }
    let audience =
        super::slack_audience::verify(&ctx.slack.requester(), workspace, &message.channel_id)
            .await?;
    let admission = backend::admit(backend::Inbound {
        connection_id:connection.clone(), provider:"slack".into(), provider_workspace:workspace.clone(),
        external_member_id:author.user_id.clone(), thread_key:format!("{workspace}:{}:{}",message.channel_id,message.thread_ts),
        provider_message_id:format!("{workspace}:{}:{}",message.channel_id,message.ts),
        body_digest:backend::digest(&message.text), text:message.text.clone(),
        authentication_evidence:json!({"verifiedSlackSignature":true,"workspaceId":workspace,"channelId":message.channel_id,"threadTs":message.thread_ts,"explicitMention":ctx.is_bot_mentioned(),"isDirectMessage":is_dm,"isThreadReply":is_reply,"audienceProof":audience}),
    }).await?;
    if !admission.accepted {
        return Ok(None);
    }
    if let Some((request, answer)) = super::slack_audience::parse_reply(&message.text) {
        let receipt = crate::client::StudioClient::broker_execute("channel.reply",json!({"eventId":admission.event_id,"leaseId":admission.lease_id,"connectionId":connection,"threadKey":format!("{workspace}:{}:{}",message.channel_id,message.thread_ts),"conversationId":admission.conversation_id,"inputRequestId":request,"answer":answer,"audienceProof":audience})).await?;
        backend::finish_inbound(
            &admission,
            receipt["sessionId"]
                .as_str()
                .context("Reply session unavailable")?,
        )
        .await?;
        return Ok(None);
    }
    if admission.reconcile_only {
        super::ingress::reconcile(json!({"eventId":admission.event_id,"leaseId":admission.lease_id,"connectionId":connection,"threadKey":format!("{workspace}:{}:{}",message.channel_id,message.thread_ts),"conversationId":admission.conversation_id,"audienceProof":audience})).await?;
        return Ok(None);
    }
    if is_reply {
        let pending = crate::client::StudioClient::broker_execute("channel.pending",json!({"eventId":admission.event_id,"leaseId":admission.lease_id,"connectionId":connection,"threadKey":format!("{workspace}:{}:{}",message.channel_id,message.thread_ts),"conversationId":admission.conversation_id,"audienceProof":audience})).await?;
        if pending["pending"] == true {
            backend::finish_inbound(
                &admission,
                pending["sessionId"]
                    .as_str()
                    .context("Pending input session unavailable")?,
            )
            .await?;
            return Err("Pending input requires its exact question reference; protected decisions remain in Studio".into());
        }
    }
    // Bypass Slack's default auth. Mentioning the bot never supplies a grant.
    let attributed =
        json!({"senderId":author.user_id,"text":super::member_text(&message.text),"providerMessageId":message.ts})
            .to_string();
    let address = admission
        .conversation_id
        .as_deref()
        .context("Studio conversation unavailable")?;
    let operation = admission
        .event_id
        .as_deref()
        .context("Studio dispatch identity unavailable")?;
    let auth = admission
        .auth
        .as_ref()
        .context("Studio scoped identity unavailable")?;
    let thread_key = format!("{workspace}:{}:{}", message.channel_id, message.thread_ts);
    let binding = json!({"id":operation,"leaseId":admission.lease_id,"connectionId":connection,"threadKey":thread_key,"conversationId":address,"audienceProof":audience});
    let scope = crate::client::StudioClient::from_session(auth, "slack-admission")?.broker_scope();
    crate::client::StudioClient::broker_execute("channel.context",json!({"connectionId":connection,"threadKey":thread_key,"conversationId":address,"actorId":scope["actorId"]})).await?;
    let state=json!({"channelId":message.channel_id,"threadTs":message.thread_ts,"teamId":workspace,"installationTeamId":workspace,"triggeringUserId":author.user_id,"triggeringMessageTs":message.ts,"audience":"private"}).as_object().context("Slack state unavailable")?.clone();
    let id = super::prewarm::ensure_session(
        "slack",
        address,
        operation,
        auth,
        state,
        "channel.bind",
        binding.clone(),
    )
    .await?;
    super::prewarm::dispatch_session(
        "slack",
        address,
        &id,
        operation,
        auth,
        adam_protocol::UserContent::Text(attributed),
        vec![admission.context.to_string()],
        "channel.bind",
        binding,
    )
    .await?;
    backend::finish_inbound(&admission, &id).await?;
    Ok(None)
}

fn session_client(channel: &SlackEventContext) -> anyhow::Result<crate::client::StudioClient> {
    let auth = channel.session.auth();
    crate::client::StudioClient::from_session(
        auth.current
            .as_ref()
            .or(auth.initiator.as_ref())
            .context("Slack session scope unavailable")?,
        &channel.session.id(),
    )
}

async fn deliver(channel: &SlackEventContext, operation: &str, text: &str) -> anyhow::Result<()> {
    ensure!(
        text.len() <= 32 * 1024,
        "Slack message exceeds outbound bound"
    );
    let state = channel.channel.state();
    let connection = std::env::var("SYSTEM_SLACK_CONNECTION_ID")?;
    let channel_id = state
        .channel_id
        .context("Slack channel correlation unavailable")?;
    let thread_ts = state
        .thread_ts
        .context("Slack thread correlation unavailable")?;
    let thread = format!(
        "{}:{channel_id}:{thread_ts}",
        state
            .team_id
            .context("Slack workspace correlation unavailable")?
    );
    let audience = super::slack_audience::verify(
        &channel.channel.slack.requester(),
        thread.split(':').next().context("Workspace unavailable")?,
        &channel_id,
    )
    .await?;
    crate::client::StudioClient::broker_execute("channel.authorize",json!({"scope":session_client(channel)?.broker_scope(),"connectionId":connection,"threadKey":thread,"audienceProof":audience})).await?;
    let Some(lease) = backend::reserve(
        session_client(channel)?,
        operation,
        &connection,
        &thread,
        json!({"provider":"slack","channelId":channel_id,"threadTs":thread_ts,"text":text}),
    )
    .await?
    else {
        return Ok(());
    };
    deliver_lease(
        &lease,
        &channel.channel.slack.requester(),
        &json!({"channelId":channel_id,"threadTs":thread_ts,"text":text}),
    )
    .await
}

pub async fn deliver_lease(
    lease: &backend::OutboundLease,
    requester: &adam_channel_slack::api::SlackRequestFn,
    payload: &Value,
) -> anyhow::Result<()> {
    let channel = payload["channelId"]
        .as_str()
        .context("Slack channel unavailable")?;
    let workspace = lease
        .thread_key
        .split(':')
        .next()
        .context("Slack workspace unavailable")?;
    let audience = super::slack_audience::verify(requester, workspace, channel).await?;
    crate::client::StudioClient::broker_execute(
        "channel.authorize",
        json!({"scope":lease.scope,"threadKey":lease.thread_key,"audienceProof":audience}),
    )
    .await?;
    let (state, receipt) = provider_outcome(lease, requester, payload).await?;
    lease.complete(state, receipt).await
}

async fn provider_outcome(
    lease: &backend::OutboundLease,
    requester: &adam_channel_slack::api::SlackRequestFn,
    payload: &Value,
) -> anyhow::Result<(&'static str, Value)> {
    let channel_id = payload
        .get("channelId")
        .and_then(Value::as_str)
        .context("Slack target channel missing")?;
    let thread_ts = payload
        .get("threadTs")
        .and_then(Value::as_str)
        .context("Slack target thread missing")?;
    let text = payload
        .get("text")
        .and_then(Value::as_str)
        .context("Slack body missing")?;
    ensure!(
        text.len() <= 32 * 1024,
        "Slack message exceeds outbound bound"
    );
    let expected_workspace = lease
        .thread_key
        .split(':')
        .next()
        .context("Slack workspace correlation missing")?;
    let installation = (requester)("auth.test", json!({}))
        .await
        .map_err(|_| anyhow::anyhow!("Slack installation identity unavailable"))?;
    ensure!(
        installation.is_ok() && installation.string("team_id") == Some(expected_workspace),
        "Slack installation workspace mismatch"
    );
    let installed_bot = installation
        .string("user_id")
        .context("Slack installation bot identity unavailable")?;
    if lease.reconcile_only {
        let response = (requester)(
            "conversations.replies",
            json!({"channel":channel_id,"ts":thread_ts,"limit":100,"include_all_metadata":true}),
        )
        .await;
        let receipt = response
            .ok()
            .filter(|response| response.is_ok())
            .and_then(|response| {
                response
                    .get("messages")
                    .and_then(Value::as_array)
                    .and_then(|messages| {
                        messages
                            .iter()
                            .filter(|message| {
                                message.get("client_msg_id").and_then(Value::as_str)
                                    == Some(&lease.client_message_id)
                            })
                            .collect::<Vec<_>>()
                            .as_slice()
                            .first()
                            .filter(|_| {
                                messages
                                    .iter()
                                    .filter(|m| {
                                        m.get("client_msg_id").and_then(Value::as_str)
                                            == Some(&lease.client_message_id)
                                    })
                                    .count()
                                    == 1
                            })
                            .filter(|message| {
                                message.get("user").and_then(Value::as_str) == Some(installed_bot)
                                    && message.get("text").and_then(Value::as_str) == Some(text)
                                    && message
                                        .get("thread_ts")
                                        .is_none_or(|value| value.as_str() == Some(thread_ts))
                            })
                            .and_then(|message| message.get("ts").and_then(Value::as_str))
                            .map(str::to_string)
                    })
            });
        return Ok((
            if receipt.is_some() {
                "complete"
            } else {
                "unknown"
            },
            json!({"providerMessageId":receipt,"clientMessageId":lease.client_message_id,"reconciled":true}),
        ));
    }
    let result = (requester)("chat.postMessage",json!({"channel":channel_id,"thread_ts":thread_ts,"text":text,"client_msg_id":lease.client_message_id,"unfurl_links":false,"unfurl_media":false})).await;
    Ok(match result {
        Ok(response) if response.is_ok() && response.ts().is_some() => {
            ("complete", json!({"providerMessageId":response.ts()}))
        }
        _ => ("unknown", json!({"reason":"provider-outcome-unproven"})),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn lost_response_reconciliation_never_posts_again_and_only_accepts_exact_message_identity()
     {
        let id = uuid::Uuid::new_v4().to_string();
        let lease = backend::OutboundLease {
            scope: json!({}),
            id: id.clone(),
            lease_id: "fixture-lease".into(),
            reconcile_only: true,
            client_message_id: id.clone(),
            thread_key: "T1:C1:1.0".into(),
        };
        let payload = json!({"channelId":"C1","threadTs":"1.0","text":"fixture"});
        for case in [
            "valid",
            "other-id",
            "other-author",
            "other-text",
            "other-thread",
            "ambiguous",
        ] {
            let message_id = id.clone();
            let requester: adam_channel_slack::api::SlackRequestFn = Arc::new(
                move |operation, _| {
                    let response = match operation {
                        "auth.test" => json!({"ok":true,"team_id":"T1","user_id":"U-bot"}),
                        "conversations.replies" => {
                            let message = json!({"client_msg_id":if case=="other-id" {"another-operation"} else {&message_id},"ts":"2.0","user":if case=="other-author" {"U-other"} else {"U-bot"},"text":if case=="other-text" {"changed"} else {"fixture"},"thread_ts":if case=="other-thread" {"99.0"} else {"1.0"}});
                            json!({"ok":true,"messages":if case=="ambiguous" {vec![message.clone(),message]} else {vec![message]}})
                        }
                        _ => panic!("Unknown outcome recovery must not issue a provider write"),
                    };
                    Box::pin(async move {
                        Ok(adam_channel_slack::api::SlackApiResponseEnvelope(
                            response.as_object().unwrap().clone(),
                        ))
                    })
                },
            );
            let (state, receipt) = provider_outcome(&lease, &requester, &payload)
                .await
                .unwrap();
            assert_eq!(
                state,
                if case == "valid" {
                    "complete"
                } else {
                    "unknown"
                }
            );
            assert_eq!(receipt["reconciled"], true);
        }
    }
}

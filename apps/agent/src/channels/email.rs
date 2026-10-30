use super::{backend, email_transport};
use adam::channel::{
    compiled_channel::Channel,
    define_channel::{ChannelDefinition, ChannelEvents, define_channel},
};
use anyhow::Context;
use serde_json::{Value, json};
use std::sync::OnceLock;

pub fn channel() -> Channel {
    static CHANNEL: OnceLock<Channel> = OnceLock::new();
    CHANNEL.get_or_init(|| {
        let events = ChannelEvents::<()>::default().message_completed(|data, channel, _| async move {
            if data.finish_reason != adam_protocol::AssistantStepFinishReason::Stop { return Ok::<(), adam::channel::BoxError>(()) }
            let Some(text) = data.message.filter(|text| !text.trim().is_empty()) else { return Ok(()) };
            let state = channel.state_snapshot();
            let config = email_transport::EmailConfig::from_env()?.context("Email connection unavailable")?;
            if state.get("connectionId").and_then(Value::as_str) != Some(&config.connection_id) { return Err("Email connection correlation mismatch".into()); }
            let auth = channel.session.auth();
            let client = crate::client::FoundryClient::from_session(auth.current.as_ref().or(auth.initiator.as_ref()).context("Email session identity unavailable")?, &channel.session.id())?;
            let target = state.get("recipient").and_then(Value::as_str).context("Email recipient correlation unavailable")?;
            let subject = state.get("subject").and_then(Value::as_str).unwrap_or("System");
            let reply = state.get("replyTo").and_then(Value::as_str);
            let thread = state.get("threadKey").and_then(Value::as_str).context("Email thread correlation unavailable")?;
            let Some(lease) = backend::reserve(client, &format!("email-reply:{}:{}:{}",data.turn_id,data.step_index,data.sequence), &config.connection_id, thread, json!({"provider":"email","recipient":target,"subject":subject,"replyTo":reply,"text":text,"messageDomain":config.message_domain})).await? else { return Ok(()) };
            if lease.reconcile_only {
                let receipt = email_transport::reconcile(config, lease.id.clone()).await?;
                lease.complete(if receipt.is_some() {"complete"} else {"unknown"},json!({"messageId":receipt,"reconciled":true})).await?;
            } else {
                match email_transport::send(&config, target, subject, &text, &lease.id, reply).await {
                    Ok(id) => lease.complete("complete",json!({"messageId":id})).await?,
                    Err(_) => lease.complete("unknown",json!({"reason":"smtp-outcome-unproven"})).await?,
                }
            }
            Ok(())
        });
        // Native compiler identifies exported channels through a declared route.
        // This route never admits callers; receive() is the signed, programmatic entry.
        let base=define_channel(ChannelDefinition::<()>::new(vec![adam::channel::routes::post("/internal/channels/email", |_,_| async {
            Ok(adam::channel::http::ChannelResponse::new(http::StatusCode::NOT_FOUND))
        })])
            .state(json!({})).audience(|_| Ok(adam_protocol::ChannelAudience::Private))
            .events(events).receive(|input, ctx| async move { backend::native_receive("email",input,ctx,"channel.bind").await }));
        super::prewarm::attach_route(base,"email")
    }).clone()
}

pub async fn poll(args: &dyn adam::ScheduleHandlerArgs) -> anyhow::Result<()> {
    let Some(config) = email_transport::EmailConfig::from_env()? else {
        return Ok(());
    };
    drain_confirmed(args, &config).await?;
    let cursor = crate::client::FoundryClient::broker_execute(
        "channel.cursor",
        json!({"connectionId":config.connection_id,"provider":"email"}),
    )
    .await?;
    let validity = cursor
        .get("uidValidity")
        .and_then(Value::as_u64)
        .map(u32::try_from)
        .transpose()?;
    let mut after_uid = cursor
        .get("afterUid")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .try_into()?;
    for outcome in email_transport::poll(config.clone(), validity, after_uid).await? {
        let mail =
            match outcome {
                email_transport::PolledEmail::Message(mail) => mail,
                email_transport::PolledEmail::Rejected {
                    uid_validity,
                    uid,
                    reason,
                } => {
                    crate::client::FoundryClient::broker_execute("channel.reject", json!({
                    "connectionId":config.connection_id,"provider":"email",
                    "providerWorkspace":config.from,"threadKey":"email-rejection",
                    "uidValidity":uid_validity,"uid":uid,"afterUid":after_uid,"reason":reason,
                })).await?;
                    after_uid = uid;
                    continue;
                }
            };
        let thread = mail
            .in_reply_to
            .as_deref()
            .unwrap_or(&mail.message_id)
            .to_string();
        let input = serde_json::to_value(backend::Inbound {
            connection_id: config.connection_id.clone(),
            provider: "email".into(),
            provider_workspace: config.from.clone(),
            external_member_id: mail.from.clone(),
            thread_key: thread.clone(),
            provider_message_id: format!("{}:{}", mail.uid_validity, mail.uid),
            body_digest: backend::digest(&mail.body),
            text: mail.body.clone(),
            authentication_evidence: json!({"trustedMta":config.trusted_mta,"dmarcAlignedPass":true,"messageId":mail.message_id,"uidValidity":mail.uid_validity,"uid":mail.uid}),
        })?;
        let staged = crate::client::FoundryClient::broker_execute("channel.email.stage", json!({
            "connectionId":config.connection_id,"providerWorkspace":config.from,"threadKey":thread,
            "input":input,"afterUid":after_uid,"subject":mail.subject,"replyTo":mail.message_id,
        })).await?;
        if let Some(reason @ ("sender-authorization" | "channel-context" | "confirmation-limit")) =
            staged["rejection"].as_str()
        {
            crate::client::FoundryClient::broker_execute("channel.reject", json!({
                "connectionId":config.connection_id,"provider":"email",
                "providerWorkspace":config.from,"threadKey":"email-rejection",
                "uidValidity":mail.uid_validity,"uid":mail.uid,"afterUid":after_uid,"reason":reason,
            })).await?;
            after_uid = mail.uid;
            continue;
        }
        after_uid = staged["afterUid"]
            .as_u64()
            .context("Missing staged email cursor")?
            .try_into()?;
    }
    drain_confirmed(args, &config).await
}

async fn drain_confirmed(
    args: &dyn adam::ScheduleHandlerArgs,
    config: &email_transport::EmailConfig,
) -> anyhow::Result<()> {
    // This drain does not depend on IMAP's cursor or availability: confirmation is durable work.
    let pending=crate::client::FoundryClient::broker_execute("channel.email.ready",json!({
        "connectionId":config.connection_id,"providerWorkspace":config.from,"threadKey":"email-confirmations",
    })).await?;
    for envelope in pending["emails"]
        .as_array()
        .context("Invalid confirmed email queue")?
    {
        let input = &envelope["input"];
        let thread = input["threadKey"]
            .as_str()
            .context("Missing confirmed thread")?;
        let admission = backend::admit_stored(input.clone()).await?;
        if !admission.accepted || admission.reconcile_only {
            continue;
        }
        let binding = json!({"id":admission.event_id,"leaseId":admission.lease_id,"connectionId":config.connection_id,"threadKey":thread,"conversationId":admission.conversation_id});
        let subject = format!("Re: {}", envelope["subject"].as_str().unwrap_or(""));
        let target=args.to(&*channel(),json!({"operationId":admission.event_id,"binding":binding,"context":admission.context,"conversationId":admission.conversation_id,"connectionId":config.connection_id,"recipient":input["externalMemberId"],"subject":subject,"replyTo":envelope["replyTo"],"threadKey":thread}));
        let session = target
            .send(
                adam_protocol::UserContent::Text(
                    input["text"]
                        .as_str()
                        .context("Missing confirmed message")?
                        .to_owned(),
                ),
                adam::ProactiveSendOptions {
                    auth: admission.auth.clone(),
                    context: Some(vec![admission.context.to_string()]),
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "Email session outcome unknown; preserve ingress lease for reconciliation"
                )
            })?;
        crate::client::FoundryClient::broker_execute("event.complete",json!({"id":admission.event_id,"leaseId":admission.lease_id,"state":"complete","receipt":{"sessionId":session.session_id,"uidValidity":input["authenticationEvidence"]["uidValidity"],"uid":input["authenticationEvidence"]["uid"],"connectionId":config.connection_id,"threadKey":thread}})).await?;
    }
    Ok(())
}

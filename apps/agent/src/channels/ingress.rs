//! Slack ingress recovery observes the original SDK delivery; it never resends input.
use crate::client::FoundryClient;
use adam::channel::{
    delivery_metadata::{ChannelDeliverySource, create_channel_delivery_metadata},
    runtime::RuntimeExt,
    session::Session,
};
use adam_protocol::{
    DeliverPayload, SendCommand, SessionAuthContext, SessionSendCommandResult, UserContent,
};
use anyhow::{Context, ensure};
use serde_json::{Value, json};

pub(super) async fn dispatch(
    session: &Session,
    operation: &str,
    auth: SessionAuthContext,
    message: UserContent,
    context: Vec<String>,
    mut binding: Value,
) -> anyhow::Result<Value> {
    // resolve_channel_definition stamps this exact kind for the host-verified Slack route.
    let metadata = create_channel_delivery_metadata(&ChannelDeliverySource {
        channel_kind: "channel:slack".into(),
        channel_name: "slack".into(),
        ..Default::default()
    });
    // Stable lexical order across serde_json builds with and without preserve_order.
    let input = json!({"context":context,"message":message});
    let hash = super::backend::digest(&input.to_string());
    let object = binding
        .as_object_mut()
        .context("Slack ingress binding unavailable")?;
    object.insert("commandId".into(), json!(operation));
    object.insert("inputHash".into(), json!(hash));
    object.insert("input".into(), input);
    object.insert("delivery".into(), serde_json::to_value(&metadata)?);
    let fence = FoundryClient::broker_execute("channel.dispatching", binding).await?;
    ensure!(
        fence["sendAllowed"] == true
            && fence["sessionId"] == session.id
            && fence["commandId"] == operation
            && fence["inputHash"] == hash
            && fence["delivery"] == serde_json::to_value(&metadata)?,
        "Original Slack ingress requires read-only reconciliation"
    );
    let result = session
        .runtime()
        .send_to_session(
            &session.id,
            SendCommand {
                delivery_id: Some(operation.into()),
                auth: Some(Some(auth)),
                delivery: Some(metadata.clone()),
                payload: DeliverPayload {
                    message: Some(message),
                    context: (!context.is_empty()).then_some(context),
                    ..Default::default()
                },
                turn_policy: Some(adam_protocol::TurnPolicy::Queue),
                ..Default::default()
            },
        )
        .await
        .map_err(anyhow::Error::from_boxed)?;
    ensure!(
        matches!(result, SessionSendCommandResult::Accepted { ref session_id, ref delivery_id }
        if session_id == &session.id && delivery_id.as_deref() == Some(&metadata.delivery_id)),
        "Original Slack ingress acceptance is uncertain"
    );
    Ok(json!({"sessionId":session.id,"deliveryId":metadata.delivery_id}))
}

pub(super) async fn reconcile(arguments: Value) -> anyhow::Result<()> {
    FoundryClient::broker_execute("channel.reconcile", arguments).await?;
    Ok(())
}

pub async fn flush() -> anyhow::Result<()> {
    let Ok(connection) = std::env::var("SYSTEM_SLACK_CONNECTION_ID") else {
        return Ok(());
    };
    uuid::Uuid::parse_str(&connection)?;
    let claims = FoundryClient::broker_execute(
        "channel.ingress",
        json!({"connectionId":connection,"limit":20}),
    )
    .await?;
    let rows = claims["ingress"]
        .as_array()
        .context("Slack ingress scan unavailable")?;
    ensure!(rows.len() <= 20, "Slack ingress recovery bound exceeded");
    for row in rows {
        let result = async {
            ensure!(
                row["connectionId"] == connection,
                "Slack ingress connection changed"
            );
            let key = row["threadKey"]
                .as_str()
                .context("Slack ingress thread missing")?;
            let parts: Vec<_> = key.split(':').collect();
            ensure!(parts.len() == 3, "Invalid Slack ingress thread");
            let requester = adam_channel_slack::api::create_slack_requester(
                None,
                adam_channel_slack::api::SlackBotTokenContext::new(Some(parts[0].into())),
                Default::default(),
            );
            let proof = super::slack_audience::verify(&requester, parts[0], parts[1]).await?;
            let mut args = row.clone();
            args["audienceProof"] = proof;
            reconcile(args).await
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(event_id=?row["eventId"],error=%error,"Original Slack ingress remains uncertain");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "ingress_tests.rs"]
mod tests;

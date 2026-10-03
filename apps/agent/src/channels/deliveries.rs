//! Minute recovery for persisted provider outbox rows; unknown outcomes are read-only probes.
use super::{backend::OutboundLease, email_transport};
use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Delivery {
    id: String,
    lease_id: String,
    client_message_id: String,
    scope: Value,
    payload: Value,
    thread_key: String,
    #[serde(default)]
    reconcile_only: bool,
    #[serde(default)]
    suppressed: bool,
}

pub async fn flush() -> anyhow::Result<()> {
    if let Ok(connection) = std::env::var("SYSTEM_SLACK_CONNECTION_ID") {
        recover(&connection, "slack", None).await?;
    }
    if let Some(config) = email_transport::EmailConfig::from_env()? {
        recover(&config.connection_id.clone(), "email", Some(config)).await?;
    }
    Ok(())
}

async fn recover(
    connection: &str,
    provider: &str,
    email: Option<email_transport::EmailConfig>,
) -> anyhow::Result<()> {
    uuid::Uuid::parse_str(connection)?;
    let response = crate::client::FoundryClient::broker_execute(
        "channel.deliveries",
        json!({"connectionId":connection,"limit":20}),
    )
    .await?;
    let rows: Vec<Delivery> = serde_json::from_value(
        response
            .get("deliveries")
            .cloned()
            .context("Missing delivery recovery result")?,
    )?;
    ensure!(rows.len() <= 20, "Delivery recovery bound exceeded");
    for row in rows {
        uuid::Uuid::parse_str(&row.id)?;
        ensure!(
            row.payload.get("provider").and_then(Value::as_str) == Some(provider),
            "Delivery provider correlation mismatch"
        );
        let lease = OutboundLease {
            scope: row.scope,
            id: row.id,
            lease_id: row.lease_id,
            reconcile_only: row.reconcile_only,
            client_message_id: row.client_message_id,
            thread_key: row.thread_key,
        };
        if row.suppressed {
            lease
                .complete("suppressed", json!({"reason":"quiet-or-audience-policy"}))
                .await?;
            continue;
        }
        if provider == "slack" {
            let workspace = lease
                .thread_key
                .split(':')
                .next()
                .context("Slack workspace correlation unavailable")?;
            let requester = adam_channel_slack::api::create_slack_requester(
                None,
                adam_channel_slack::api::SlackBotTokenContext::new(Some(workspace.into())),
                Default::default(),
            );
            super::slack::deliver_lease(&lease, &requester, &row.payload).await?;
        } else {
            let config = email
                .as_ref()
                .context("Email delivery configuration unavailable")?;
            ensure!(
                row.payload.get("messageDomain").and_then(Value::as_str)
                    == Some(&config.message_domain),
                "Email correlation domain changed; operator reconciliation required"
            );
            if lease.reconcile_only {
                let receipt = email_transport::reconcile(config.clone(), lease.id.clone()).await?;
                lease
                    .complete(
                        if receipt.is_some() {
                            "complete"
                        } else {
                            "unknown"
                        },
                        json!({"messageId":receipt,"reconciled":true}),
                    )
                    .await?;
            } else {
                let recipient = row
                    .payload
                    .get("recipient")
                    .and_then(Value::as_str)
                    .context("Email recipient correlation missing")?;
                let text = row
                    .payload
                    .get("text")
                    .and_then(Value::as_str)
                    .context("Email body missing")?;
                let subject = row
                    .payload
                    .get("subject")
                    .and_then(Value::as_str)
                    .unwrap_or("System");
                let reply = row.payload.get("replyTo").and_then(Value::as_str);
                match email_transport::send(config, recipient, subject, text, &lease.id, reply)
                    .await
                {
                    Ok(id) => lease.complete("complete", json!({"messageId":id})).await?,
                    Err(_) => {
                        lease
                            .complete("unknown", json!({"reason":"smtp-outcome-unproven"}))
                            .await?
                    }
                }
            }
        }
    }
    Ok(())
}

//! Provider transport for an owning Studio question; never creates an agent session.
use crate::client::StudioClient;
use adam_channel_slack::api::{SlackBotTokenContext, SlackRequestFn, create_slack_requester};
use anyhow::{Context, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Prepare {
    pub operation_id: String,
    pub respondent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Notification {
    route_id: String,
    event_id: String,
    lease_id: String,
    connection_id: String,
    workspace_id: String,
    external_member_id: String,
    channel_id: String,
    client_message_id: String,
    #[serde(default)]
    reconcile_only: bool,
}

fn requester(workspace: &str) -> SlackRequestFn {
    create_slack_requester(
        None,
        SlackBotTokenContext::new(Some(workspace.into())),
        Default::default(),
    )
}
fn configured_connection(connection: &str) -> anyhow::Result<()> {
    uuid::Uuid::parse_str(connection)?;
    ensure!(
        std::env::var("SYSTEM_SLACK_CONNECTION_ID")?.as_str() == connection,
        "Notification connection is not installed in this runtime"
    );
    Ok(())
}

pub async fn verify_dm(
    requester: &SlackRequestFn,
    workspace: &str,
    channel: &str,
    member: &str,
) -> anyhow::Result<Value> {
    let mut proof = super::slack_audience::verify(requester, workspace, channel).await?;
    ensure!(
        proof["members"] == json!([member]),
        "Outreach requires the exact assigned human as its singleton recipient"
    );
    let info = requester("conversations.info", json!({"channel":channel}))
        .await
        .map_err(|_| anyhow::anyhow!("Slack direct message verification unavailable"))?;
    ensure!(
        info.is_ok()
            && info
                .get("channel")
                .is_some_and(|c| c["id"] == channel && c["is_im"] == true),
        "Outreach requires a verified direct message"
    );
    proof["isDirectMessage"] = json!(true);
    proof["observedAt"] = json!(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs()
    );
    Ok(proof)
}

pub async fn prepare(client: StudioClient, args: Value) -> anyhow::Result<Value> {
    let parsed: Prepare = serde_json::from_value(args)?;
    uuid::Uuid::parse_str(&parsed.respondent_id)?;
    let route = client
        .execute("outreach.prepare", serde_json::to_value(parsed)?)
        .await?;
    let route_id = route["routeId"]
        .as_str()
        .context("Missing owning outreach route")?;
    uuid::Uuid::parse_str(route_id)?;
    // From a private Chief conversation, Studio verifies the route itself: the teammate reads
    // the question from their own agent connection, so there is no Slack DM to prove.
    if route["destination"] == "agent-connection" {
        ensure!(
            route["verified"] == true,
            "Studio did not verify the owning teammate route"
        );
        return Ok(route);
    }
    let connection = route["connectionId"]
        .as_str()
        .context("Missing outreach connection")?;
    configured_connection(connection)?;
    let workspace = route["workspaceId"]
        .as_str()
        .context("Missing Slack workspace")?;
    let member = route["externalMemberId"]
        .as_str()
        .context("Missing mapped teammate")?;
    let provider = requester(workspace);
    let installation = provider("auth.test", json!({}))
        .await
        .map_err(|_| anyhow::anyhow!("Slack installation unavailable"))?;
    ensure!(
        installation.is_ok() && installation.string("team_id") == Some(workspace),
        "Slack installation workspace mismatch"
    );
    let opened = provider(
        "conversations.open",
        json!({"users":member,"return_im":true}),
    )
    .await
    .map_err(|_| anyhow::anyhow!("Teammate direct message could not be resolved"))?;
    ensure!(
        opened.is_ok(),
        "Teammate direct message could not be resolved"
    );
    let channel = opened
        .get("channel")
        .and_then(|c| c["id"].as_str())
        .context("Missing Slack direct message identity")?;
    let proof = verify_dm(&provider, workspace, channel, member).await?;
    let receipt = StudioClient::broker_execute(
        "notification.bind",
        json!({"scope":client.broker_scope(),"routeId":route_id,"audienceProof":proof}),
    )
    .await?;
    ensure!(
        receipt["routeId"] == route_id && receipt["verified"] == true,
        "Studio did not verify the owning teammate route"
    );
    Ok(receipt)
}

pub fn ask_question_definition() -> adam::ToolDefinition {
    let mut tool = adam::tools::ask_question();
    let properties = tool
        .input_schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .expect("Native question properties");
    properties.insert("teammateRouteId".into(),json!({"type":"string","format":"uuid","description":"Optional verified route returned by system_teammate_prepare. The same native question waits for that authorized teammate; do not invent or reuse a route from another work/session."}));
    tool.description.push_str(" For an existing teammate, first use system_teammate_prepare, then include its verified teammateRouteId. The original session waits for the exact question; approvals stay on authenticated Studio surfaces.");
    tool
}

pub async fn flush() -> anyhow::Result<()> {
    let Ok(connection) = std::env::var("SYSTEM_SLACK_CONNECTION_ID") else {
        return Ok(());
    };
    configured_connection(&connection)?;
    let result = StudioClient::broker_execute(
        "notification.claim",
        json!({"connectionId":connection,"limit":20}),
    )
    .await?;
    let claims: Vec<Notification> = serde_json::from_value(result["notifications"].clone())?;
    ensure!(claims.len() <= 20, "Notification batch exceeds bound");
    for claim in claims {
        if let Err(error) = deliver(&claim).await {
            tracing::warn!(route_id=%claim.route_id,error=%error,"Owning teammate notification requires reconciliation");
        }
    }
    Ok(())
}

async fn deliver(claim: &Notification) -> anyhow::Result<()> {
    for id in [&claim.route_id, &claim.event_id, &claim.lease_id] {
        uuid::Uuid::parse_str(id)?;
    }
    configured_connection(&claim.connection_id)?;
    let provider = requester(&claim.workspace_id);
    let proof = verify_dm(
        &provider,
        &claim.workspace_id,
        &claim.channel_id,
        &claim.external_member_id,
    )
    .await?;
    let authorized=StudioClient::broker_execute("notification.authorize",json!({"routeId":claim.route_id,"eventId":claim.event_id,"leaseId":claim.lease_id,"audienceProof":proof})).await?;
    ensure!(
        authorized["clientMessageId"] == claim.client_message_id
            && authorized["workspaceId"] == claim.workspace_id
            && authorized["payload"]["channelId"] == claim.channel_id
            && authorized["payload"]["threadTs"].is_null()
            && authorized["reconcileOnly"] == claim.reconcile_only,
        "Notification authorization changed the owning envelope"
    );
    let text = authorized["payload"]["text"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 32 * 1024)
        .context("Missing bounded authorized notification")?;
    let (state, receipt) = provider_outcome(
        &provider,
        &claim.workspace_id,
        &claim.channel_id,
        &claim.client_message_id,
        text,
        claim.reconcile_only,
    )
    .await?;
    StudioClient::broker_execute("notification.complete",json!({"routeId":claim.route_id,"eventId":claim.event_id,"leaseId":claim.lease_id,"state":state,"receipt":receipt})).await?;
    Ok(())
}

async fn provider_outcome(
    provider: &SlackRequestFn,
    workspace: &str,
    channel: &str,
    client_id: &str,
    text: &str,
    reconcile: bool,
) -> anyhow::Result<(&'static str, Value)> {
    let installed = provider("auth.test", json!({}))
        .await
        .map_err(|_| anyhow::anyhow!("Slack notification installation unavailable"))?;
    ensure!(
        installed.is_ok() && installed.string("team_id") == Some(workspace),
        "Slack notification workspace mismatch"
    );
    let bot = installed
        .string("user_id")
        .context("Slack bot identity unavailable")?;
    if reconcile {
        let history = provider(
            "conversations.history",
            json!({"channel":channel,"limit":100,"include_all_metadata":true}),
        )
        .await;
        let ts = history.ok().filter(|r| r.is_ok()).and_then(|r| {
            r.get("messages")
                .and_then(Value::as_array)
                .and_then(|messages| {
                    let candidates: Vec<_> = messages
                        .iter()
                        .filter(|m| m["client_msg_id"] == client_id)
                        .collect();
                    if candidates.len() != 1 {
                        return None;
                    }
                    let message = candidates[0];
                    let ts = message["ts"]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 100)?;
                    if message["user"] != bot
                        || message["text"] != text
                        || message
                            .get("thread_ts")
                            .is_some_and(|t| t.as_str() != Some(ts))
                    {
                        return None;
                    }
                    Some(ts.to_owned())
                })
        });
        return Ok((
            if ts.is_some() { "complete" } else { "unknown" },
            json!({"providerMessageId":ts,"clientMessageId":client_id,"channelId":channel,"reconciled":true}),
        ));
    }
    let result=provider("chat.postMessage",json!({"channel":channel,"text":text,"client_msg_id":client_id,"unfurl_links":false,"unfurl_media":false})).await;
    Ok(match result {
        Ok(r) if r.is_ok() && r.ts().is_some() => (
            "complete",
            json!({"providerMessageId":r.ts(),"clientMessageId":client_id,"channelId":channel}),
        ),
        _ => (
            "unknown",
            json!({"clientMessageId":client_id,"channelId":channel,"reason":"provider-outcome-unproven"}),
        ),
    })
}

/// Called only from Adam's signature-verified inbound handler, before ordinary channel admission.
pub async fn reply(
    message: &adam_channel_slack::inbound::SlackMessage,
    provider: &SlackRequestFn,
) -> anyhow::Result<bool> {
    let Some(author) = message.author.as_ref().filter(|a| !a.is_bot && !a.is_me) else {
        return Ok(false);
    };
    let workspace = message
        .team_id
        .as_deref()
        .context("Slack reply workspace missing")?;
    let connection = std::env::var("SYSTEM_SLACK_CONNECTION_ID")?;
    let correlated = StudioClient::broker_execute("notification.lookup", json!({
        "connectionId":connection,"workspaceId":workspace,"channelId":message.channel_id,"threadTs":message.thread_ts
    })).await?;
    if correlated["matched"] == false {
        return Ok(false);
    }
    ensure!(
        correlated["matched"] == true,
        "Missing owning notification correlation"
    );
    ensure!(
        correlated["externalMemberId"] == author.user_id,
        "Reply author is not the assigned teammate"
    );
    let (request, answer) = super::slack_audience::parse_reply(&message.text)
        .context("Pending teammate input requires its exact answer reference; protected decisions remain in Studio")?;
    ensure!(
        correlated["inputRequestId"] == request,
        "Reply does not identify the original pending question"
    );
    let proof = verify_dm(provider, workspace, &message.channel_id, &author.user_id).await?;
    let result=StudioClient::broker_execute("notification.reply",json!({"connectionId":connection,"workspaceId":workspace,"providerMessageId":format!("{workspace}:{}:{}",message.channel_id,message.ts),"channelId":message.channel_id,"threadTs":message.thread_ts,"inputRequestId":request,"externalMemberId":author.user_id,"answer":answer,"text":message.text,"textDigest":super::backend::digest(&message.text),"audienceProof":proof,"verifiedSlackSignature":true})).await?;
    result["matched"]
        .as_bool()
        .context("Missing notification correlation result")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    #[tokio::test]
    async fn teammate_proof_requires_current_singleton_im() {
        for case in ["valid", "mpim", "changed-audience", "inactive"] {
            let provider: SlackRequestFn = Arc::new(move |method, args| {
                let value = match method {
                    "auth.test" => json!({"ok":true,"team_id":"T1","user_id":"U-bot"}),
                    "conversations.info" => {
                        json!({"ok":true,"channel":{"id":"D1","is_im":case!="mpim","is_mpim":case=="mpim","is_private":true}})
                    }
                    "conversations.members" => {
                        json!({"ok":true,"members":if case=="changed-audience"{vec!["U-bot","U1","U2"]}else{vec!["U-bot","U1"]},"response_metadata":{"next_cursor":""}})
                    }
                    "users.info" => {
                        json!({"ok":true,"user":{"id":args["user"],"is_bot":false,"deleted":case=="inactive"}})
                    }
                    _ => panic!("Verification must not write to the provider"),
                };
                Box::pin(async move {
                    Ok(adam_channel_slack::api::SlackApiResponseEnvelope(
                        value.as_object().unwrap().clone(),
                    ))
                })
            });
            let result = verify_dm(&provider, "T1", "D1", "U1").await;
            assert_eq!(result.is_ok(), case == "valid", "{case}");
            if let Ok(proof) = result {
                assert_eq!(proof["isDirectMessage"], true);
                assert_eq!(proof["members"], json!(["U1"]));
                assert!(proof["observedAt"].as_u64().is_some());
            }
        }
    }
    #[tokio::test]
    async fn uncertain_notification_checks_exact_bot_body_root_and_never_posts() {
        for case in ["valid", "actor", "text", "thread", "ambiguous"] {
            let provider: SlackRequestFn = Arc::new(move |method, _| {
                let value = match method {
                    "auth.test" => json!({"ok":true,"team_id":"T1","user_id":"U-bot"}),
                    "conversations.history" => {
                        let m = json!({"client_msg_id":"same-client-id","ts":"1.2","user":if case=="actor"{"U-person"}else{"U-bot"},"text":if case=="text"{"wrong"}else{"exact"},"thread_ts":if case=="thread"{"99.1"}else{"1.2"}});
                        json!({"ok":true,"messages":if case=="ambiguous"{vec![m.clone(),m]}else{vec![m]}})
                    }
                    _ => panic!("Uncertain notification must never issue a provider write"),
                };
                Box::pin(async move {
                    Ok(adam_channel_slack::api::SlackApiResponseEnvelope(
                        value.as_object().unwrap().clone(),
                    ))
                })
            });
            let (state, receipt) =
                provider_outcome(&provider, "T1", "D1", "same-client-id", "exact", true)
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

//! Where a member's Supabuild updates reach them (decision "Where should updates reach you?").
//!
//! A destination is any live receiver of the member's teammate messages in the organization: a
//! connection's webhook (a Claude routine, an Orca automation, a Cursor or other receiver), a
//! client's own events subscription (ChatGPT), or direct messages from the instance's Slack app.
//! `member_update_choices` holds what no connection holds: the member chose Slack, or declined
//! the step, so no client offers it again.
//!
//! - `read updates`: where updates go, when the last one arrived, and the step's state.
//! - `update updates?to=slack`: Slack direct messages, the member's own opt-in.
//! - `update updates/declination`: never offer the step again.
//! - `create updates/tests?key=`: a visible test to every destination that can take one.
//!
//! Settings > Agents shows the same row and its Send test (`router`).
use super::{MESSAGE_UPDATED, settings};
use crate::{
    AppState,
    agent_access::Grant,
    auth::CurrentUser,
    error::{AppError, AppResult},
    webhooks::Sender,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/organizations/{org}/updates", get(show))
        .route("/api/v1/organizations/{org}/updates/tests", post(test_all))
}

/// The member's own choice: `slack`, `declined`, or none.
pub(crate) async fn choice(
    pool: &sqlx::PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT choice FROM member_update_choices WHERE org_id=$1 AND member_id=$2",
    )
    .bind(org)
    .bind(member)
    .fetch_optional(pool)
    .await?)
}

/// Records the member's choice; a destination replaces a decline.
pub(crate) async fn choose(
    pool: &sqlx::PgPool,
    org: Uuid,
    member: Uuid,
    choice: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO member_update_choices(org_id,member_id,choice) VALUES($1,$2,$3) \
         ON CONFLICT (org_id,member_id) DO UPDATE SET choice=EXCLUDED.choice,updated_at=now()",
    )
    .bind(org)
    .bind(member)
    .bind(choice)
    .execute(pool)
    .await?;
    Ok(())
}

/// One live receiver of the member's teammate messages.
struct Destination {
    origin: String,
    url: String,
    last_delivery_at: Option<DateTime<Utc>>,
    last_delivery_error: Option<String>,
}

/// A receiver row: origin, URL, last delivery and its error.
type DestinationRow = (String, String, Option<DateTime<Utc>>, Option<String>);

async fn destinations(pool: &sqlx::PgPool, org: Uuid, member: Uuid) -> AppResult<Vec<Destination>> {
    let rows: Vec<DestinationRow> = sqlx::query_as(
        "SELECT s.origin,s.url,s.last_delivery_at,s.last_delivery_error FROM mcp_event_subscriptions s \
         JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.org_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL \
         AND c.client_id<>$4 AND s.event=$3 AND (s.expires_at IS NULL OR s.expires_at>now()) \
         ORDER BY s.last_delivery_at DESC NULLS LAST,s.created_at",
    )
    .bind(member)
    .bind(org)
    .bind(MESSAGE_UPDATED)
    .bind(crate::signal_discovery::HANDOFF_CLIENT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(origin, url, last_delivery_at, last_delivery_error)| Destination {
                origin,
                url,
                last_delivery_at,
                last_delivery_error,
            },
        )
        .collect())
}

/// The organization's Slack app, when it can send direct messages: (workspace name, whether this
/// member is linked to it).
async fn slack(pool: &sqlx::PgPool, org: Uuid, member: Uuid) -> AppResult<Option<(String, bool)>> {
    let row: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT i.workspace_name,EXISTS(SELECT 1 FROM chat_links l WHERE l.install_id=i.id AND l.actor_id=$2 AND l.revoked_at IS NULL) \
         FROM chat_installs i WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL AND i.project_id IS NOT NULL \
         ORDER BY i.created_at DESC LIMIT 1",
    )
    .bind(org)
    .bind(member)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(name, linked)| (name.unwrap_or_else(|| "Slack".into()), linked)))
}

/// Whether the organization's Slack app can send direct messages, for the offer.
pub(crate) async fn slack_available(pool: &sqlx::PgPool, org: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_installs WHERE org_id=$1 AND provider='slack' AND revoked_at IS NULL AND project_id IS NOT NULL)",
    )
    .bind(org)
    .fetch_one(pool)
    .await?)
}

fn host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

/// What a destination is, for a person: never the receiver's address beyond its host.
fn describe(destination: &Destination) -> Value {
    let mut value = match destination.origin.as_str() {
        "studio" => json!({"kind": "webhook", "host": host(&destination.url)}),
        "chat" => json!({"kind": "slack"}),
        _ => {
            json!({"kind": "agent", "detail": "The agent's own events subscription, such as ChatGPT's."})
        }
    };
    value["lastDeliveryAt"] = json!(destination.last_delivery_at);
    if destination.last_delivery_error.is_some() {
        value["failing"] = json!(true);
    }
    value
}

/// The member's updates as `read updates` and Settings > Agents show them.
pub(crate) async fn state(pool: &sqlx::PgPool, org: Uuid, member: Uuid) -> AppResult<Value> {
    let destinations = destinations(pool, org, member).await?;
    let choice = choice(pool, org, member).await?;
    let slack = slack(pool, org, member).await?;
    let mut shown: Vec<Value> = Vec::new();
    for destination in &destinations {
        let value = describe(destination);
        // One row per receiver: a webhook holds one subscription per event, but this reads one.
        if !shown.contains(&value) {
            shown.push(value);
        }
    }
    // Chosen, but the link or the first sweep is still to come.
    let slack_chosen = choice.as_deref() == Some("slack");
    if slack_chosen && !shown.iter().any(|d| d["kind"] == "slack") {
        let linked = slack.as_ref().is_some_and(|(_, linked)| *linked);
        shown.push(json!({
            "kind": "slack",
            "pending": if linked { "starting" } else { "link" },
            "lastDeliveryAt": null,
        }));
    }
    let last = destinations.iter().filter_map(|d| d.last_delivery_at).max();
    let set_up = !shown.is_empty();
    Ok(json!({
        "setUp": set_up,
        "declined": !set_up && choice.as_deref() == Some("declined"),
        "destinations": shown,
        "lastDeliveredAt": last,
        "slack": slack.map(|(workspace, linked)| json!({
            "workspace": workspace,
            "linked": linked,
            "chosen": slack_chosen,
        })),
    }))
}

/// Whether the step is still to offer: no destination and no decline.
pub(crate) async fn open(pool: &sqlx::PgPool, org: Uuid, member: Uuid) -> AppResult<bool> {
    let state = state(pool, org, member).await?;
    Ok(state["setUp"] == false && state["declined"] == false)
}

/// The steps that link Slack and choose it, for the offer.
pub(crate) fn slack_steps() -> Vec<String> {
    vec![
        "Call update with path updates?to=slack. It records the person's choice.".into(),
        concat!("If the result says linked is false, tell the person one thing to do: in Slack, send `/hamster updates` to the ", studio_core::product_name!(), " app (in a direct message with it, or in any channel it is in), open the link it sends while signed in to ", studio_core::product_name!(), ", and confirm. Then read updates until destinations shows slack.").into(),
        "Then follow afterSetup.".into(),
    ]
}

/// What every setup ends with.
pub(crate) const AFTER_SETUP: &str = "Always end with a test round trip: call create with path updates/tests?key=<new key>. Tell the person where the test went and ask them to confirm it arrived (a Claude routine run, an Orca automation run, a Slack direct message). If a destination failed, or they did not get it, say so plainly in one sentence, without quoting errors or addresses, and offer to try again.";

/// What a no records: the step is never offered again, in any client.
pub(crate) const ON_NO: &str = "Call update with path updates/declination, so no client offers this again. Then tell the person in one sentence that teammates' messages wait until the next time they use this bot, and that they can ask for updates any time.";

async fn send_tests(
    state: &AppState,
    org: Uuid,
    member: Uuid,
    sender: &Sender,
) -> AppResult<Value> {
    let webhooks: Vec<(Uuid, String, Option<String>, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (s.grant_id) s.grant_id,s.url,s.auth_header,s.secret FROM mcp_event_subscriptions s \
         JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.org_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL \
         AND s.origin='studio' AND s.event=$3 ORDER BY s.grant_id,s.updated_at DESC",
    )
    .bind(member)
    .bind(org)
    .bind(MESSAGE_UPDATED)
    .fetch_all(&state.pool)
    .await?;
    let mut results = Vec::new();
    for (connection, url, authorization, secret) in webhooks {
        let outcome = settings::send_test(
            sender,
            connection,
            &url,
            authorization.as_deref(),
            &secret,
            true,
        )
        .await;
        results.push(json!({
            "kind": "webhook",
            "host": host(&url),
            "delivered": outcome.is_ok(),
            "error": outcome.err().map(|error| error.to_string()),
        }));
    }
    if let Some(sent) = Box::pin(crate::chat::prompts::send_test(state, org, member)).await? {
        if let Err(error) = &sent {
            tracing::warn!(%error, "Slack test direct message not sent");
        }
        results.push(json!({
            "kind": "slack",
            "delivered": sent.is_ok(),
            "error": sent.err().map(|_| "Slack did not take the direct message.".to_owned()),
        }));
    }
    let delivered = results.iter().any(|result| result["delivered"] == true);
    let summary = if results.is_empty() {
        "Nothing to test: this member has no destination that takes a test. A ChatGPT events subscription shows updates in its own chat. Offer the setup step instead."
    } else if delivered {
        concat!(
            studio_core::product_name!(),
            " sent the test. Ask the person to confirm it arrived where each result says. A receiver that answered is not proof the person saw it."
        )
    } else {
        "No destination took the test. Tell the person plainly, without quoting errors or addresses, and offer to try again or to set up another destination."
    };
    Ok(json!({"tests": results, "summary": summary}))
}

/// `read updates`, `update updates?to=slack`, `update updates/declination` and
/// `create updates/tests` for the connection's member.
pub async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let (org, member) = (grant.org_id, grant.actor_id);
    match operation {
        "updates.get" => {
            let mut result = self::state(&state.pool, org, member).await?;
            if result["setUp"] == false && result["declined"] == false {
                let help = settings::help(state, grant).await?;
                result["suggestion"] = help["suggestion"].clone();
            }
            Ok(result)
        }
        "updates.choose" => {
            if args["to"] != "slack" {
                return Err(AppError::Invalid(
                    "Choose to=slack. A webhook is set with update webhook?url=.".into(),
                ));
            }
            let Some((_, linked)) = slack(&state.pool, org, member).await? else {
                return Err(AppError::NotConfigured(
                    "This instance has no Slack app that can send direct messages. An admin connects one in Settings > Integrations. Offer another destination.".into(),
                ));
            };
            choose(&state.pool, org, member, "slack").await?;
            let mut result = self::state(&state.pool, org, member).await?;
            result["linked"] = json!(linked);
            result["summary"] = json!(if linked {
                "Updates now go to the person as Slack direct messages. Run the test round trip next."
            } else {
                concat!(
                    "The choice is saved, but the person's Slack account is not linked yet. Ask them to send /hamster updates to the ",
                    studio_core::product_name!(),
                    " app in Slack and open the link it sends. Updates start once they confirm it."
                )
            });
            Ok(result)
        }
        "updates.decline" => {
            if open(&state.pool, org, member).await? {
                choose(&state.pool, org, member, "declined").await?;
            }
            Ok(json!({
                "declined": true,
                "summary": "Saved: no client offers the updates step again. The person can still ask for updates any time.",
            }))
        }
        "updates.test" => send_tests(state, org, member, &Sender::for_config(&state.config)).await,
        _ => Err(AppError::Invalid("Unsupported updates operation.".into())),
    }
}

/// The signed-in member's own row in the organization.
pub(crate) async fn member(state: &AppState, user: &CurrentUser, org: Uuid) -> AppResult<Uuid> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM memberships WHERE org_id=$1 AND user_id=$2 AND active)",
    )
    .bind(org)
    .bind(user.user_id)
    .fetch_one(&state.pool)
    .await?;
    if !active {
        return Err(AppError::NotFound);
    }
    Ok(user.user_id)
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    Ok(Json(self::state(&state.pool, org, member).await?))
}

async fn test_all(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    Ok(Json(
        send_tests(&state, org, member, &Sender::for_config(&state.config)).await?,
    ))
}

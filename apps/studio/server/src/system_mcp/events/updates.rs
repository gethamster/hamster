//! Where a member's Supabuild updates reach them (decision "Where should updates reach you?").
//!
//! A destination is any live receiver of the member's teammate messages in the organization: a
//! connection's webhook (a Claude routine, a Cursor or other webhook receiver), a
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
    routing::{get, post, put},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/organizations/{org}/updates", get(show))
        .route("/api/v1/organizations/{org}/updates/tests", post(test_all))
        .route(
            "/api/v1/organizations/{org}/updates/profiles",
            put(put_profile),
        )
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

/// Records the member's choice; a destination replaces a decline. Choosing Slack is the member's
/// own yes to direct messages, so it also turns them on: a saved All stays, anything else is
/// Balanced. An account linked later starts with that profile.
pub(crate) async fn choose(
    pool: &sqlx::PgPool,
    org: Uuid,
    member: Uuid,
    choice: &str,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO member_update_choices(org_id,member_id,choice) VALUES($1,$2,$3) \
         ON CONFLICT (org_id,member_id) DO UPDATE SET choice=EXCLUDED.choice,updated_at=now()",
    )
    .bind(org)
    .bind(member)
    .bind(choice)
    .execute(&mut *tx)
    .await?;
    if choice == "slack" {
        sqlx::query(
            "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) VALUES($1,$2,'slack','balanced') \
             ON CONFLICT (org_id,member_id,target) DO UPDATE SET profile=EXCLUDED.profile,updated_at=now() \
             WHERE member_notification_profiles.profile='none'",
        )
        .bind(org)
        .bind(member)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE chat_links l SET dm_prompts=true FROM chat_installs i \
             WHERE i.id=l.install_id AND i.org_id=$1 AND l.actor_id=$2 AND l.revoked_at IS NULL AND NOT l.dm_prompts",
        )
        .bind(org)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The stored profile for one destination, when the member has chosen one.
pub(crate) async fn saved_profile(
    pool: &sqlx::PgPool,
    org: Uuid,
    member: Uuid,
    target: &str,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT profile FROM member_notification_profiles WHERE org_id=$1 AND member_id=$2 AND target=$3",
    )
    .bind(org)
    .bind(member)
    .bind(target)
    .fetch_optional(pool)
    .await?)
}

/// Writes one destination's profile. `target` is `slack` or a connection id.
pub(crate) async fn save_profile(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    member: Uuid,
    target: &str,
    profile: &str,
) -> AppResult<()> {
    if !matches!(profile, "all" | "balanced" | "none") {
        return Err(AppError::Invalid("Choose all, balanced, or none.".into()));
    }
    sqlx::query(
        "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) VALUES($1,$2,$3,$4) \
         ON CONFLICT (org_id,member_id,target) DO UPDATE SET profile=EXCLUDED.profile,updated_at=now()",
    )
    .bind(org)
    .bind(member)
    .bind(target)
    .bind(profile)
    .execute(conn)
    .await?;
    Ok(())
}

/// Slack with no saved profile: Balanced. Home only (`none`) is the member's own choice; a
/// Slack where-choice does not raise this to All.
pub(crate) const DEFAULT_SLACK_PROFILE: &str = "balanced";

/// Slack's effective profile. A saved row wins. With none, a link with prompts off (saved before
/// profiles) is `none`, and anything else is [`DEFAULT_SLACK_PROFILE`].
pub(crate) async fn effective_slack(
    pool: &sqlx::PgPool,
    org: Uuid,
    member: Uuid,
) -> AppResult<String> {
    if let Some(profile) = saved_profile(pool, org, member, "slack").await? {
        return Ok(profile);
    }
    let prompts_off: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
         WHERE i.org_id=$1 AND l.actor_id=$2 AND i.provider='slack' AND i.revoked_at IS NULL AND l.revoked_at IS NULL AND NOT l.dm_prompts)",
    )
    .bind(org)
    .bind(member)
    .fetch_one(pool)
    .await?;
    Ok(if prompts_off {
        "none"
    } else {
        DEFAULT_SLACK_PROFILE
    }
    .into())
}

/// A connection whose member never chose a profile keeps the reach it had before profiles:
/// every event its subscriptions match. Defaulting to `balanced` silently stopped every
/// existing webhook's progress events on 26 Nov 2026.
pub(crate) const DEFAULT_CONNECTION_PROFILE: &str = "all";

/// What each connection profile sends, in the order Settings shows them. Defined in
/// `studio-core` so the Settings API in `studio-identity` returns the same lines.
/// `allows_event` is the filter: `all` sends every event, `none` sends none, and
/// `balanced` sends only what [`crate::chat::prompts::aimed_at`] keeps.
pub(crate) use studio_core::notification_levels::{CONNECTION_LEVELS, connection_levels};

/// The ontology's level table. The same lines as [`connection_levels`] and [`refuse_profile`].
pub(crate) fn connection_level_table() -> String {
    let mut table = String::from("| Level | What it sends |\n|---|---|\n");
    for (_, label, meaning) in CONNECTION_LEVELS {
        table.push_str(&format!("| {label} | {meaning} |\n"));
    }
    table
}

/// A profile value this connection does not have. Names the three levels and what each sends.
pub(crate) fn refuse_profile(given: &str) -> String {
    let choices = CONNECTION_LEVELS
        .iter()
        .map(|(value, label, meaning)| format!("{label} (`{value}`): {meaning}"))
        .collect::<Vec<_>>()
        .join(" ");
    format!("{given} is not a notification level. Choose one. {choices}")
}

/// Rejects a value outside [`CONNECTION_LEVELS`] with each level's meaning.
pub(crate) fn require_level(profile: &str) -> AppResult<()> {
    if CONNECTION_LEVELS
        .iter()
        .any(|(value, _, _)| *value == profile)
    {
        Ok(())
    } else {
        Err(AppError::Invalid(refuse_profile(profile)))
    }
}

/// Saves this connection's profile. `webhook` and `notifications` both use this.
pub(crate) async fn save_connection_profile(
    pool: &sqlx::PgPool,
    org: Uuid,
    member: Uuid,
    connection: Uuid,
    profile: &str,
) -> AppResult<()> {
    require_level(profile)?;
    let mut tx = pool.begin().await?;
    save_profile(&mut tx, org, member, &connection.to_string(), profile).await?;
    tx.commit().await?;
    Ok(())
}

/// The profile `read notifications` and `read webhook` show. No saved row is All.
pub(crate) async fn shown_profile(pool: &sqlx::PgPool, connection: Uuid) -> AppResult<String> {
    Ok(connection_profile(pool, connection)
        .await?
        .unwrap_or_else(|| DEFAULT_CONNECTION_PROFILE.into()))
}

/// This connection's profile. A missing row is `DEFAULT_CONNECTION_PROFILE`. `None` when the
/// connection is gone.
pub(crate) async fn connection_profile(
    pool: &sqlx::PgPool,
    connection: Uuid,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(p.profile,$2) FROM agent_connections c \
         LEFT JOIN member_notification_profiles p ON p.org_id=c.org_id AND p.member_id=c.actor_id AND p.target=c.id::text \
         WHERE c.id=$1",
    )
    .bind(connection)
    .bind(DEFAULT_CONNECTION_PROFILE)
    .fetch_optional(pool)
    .await?)
}

/// Whether a non-chat delivery may send this event under the connection's profile.
pub(crate) fn allows_event(profile: &str, event: &serde_json::Value, viewer: Option<&str>) -> bool {
    match profile {
        "all" => true,
        "none" => false,
        _ if event["name"] == "thread.activity"
            && event["data"]["yours"] == true
            && matches!(
                event["data"]["data"]["via"].as_str(),
                Some("decision" | "prototype_handoff" | "local_handoff")
            ) =>
        {
            true
        }
        _ => crate::chat::prompts::aimed_at(event, viewer),
    }
}

/// The connection's profile applied to one swept event body. The sweep has already decided
/// who may read the event, so a grant with no connection row is not filtered.
pub(crate) async fn allows(pool: &sqlx::PgPool, connection: Uuid, body: &str) -> AppResult<bool> {
    let profile = connection_profile(pool, connection)
        .await?
        .unwrap_or_else(|| DEFAULT_CONNECTION_PROFILE.into());
    let event = serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
    let viewer: Option<String> =
        sqlx::query_scalar("SELECT actor_id::text FROM agent_connections WHERE id=$1")
            .bind(connection)
            .fetch_optional(pool)
            .await?;
    Ok(allows_event(&profile, &event, viewer.as_deref()))
}

/// One live receiver of the member's teammate messages.
struct Destination {
    grant_id: Uuid,
    label: String,
    client_id: String,
    origin: String,
    url: String,
    last_delivery_at: Option<DateTime<Utc>>,
    last_delivery_error: Option<String>,
}

/// A receiver row: connection, label, client, origin, URL, last delivery and its error.
type DestinationRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Option<DateTime<Utc>>,
    Option<String>,
);

async fn destinations(pool: &sqlx::PgPool, org: Uuid, member: Uuid) -> AppResult<Vec<Destination>> {
    let rows: Vec<DestinationRow> = sqlx::query_as(&format!(
        "SELECT s.grant_id,c.label,c.client_id,s.origin,s.url,s.last_delivery_at,s.last_delivery_error FROM mcp_event_subscriptions s \
         JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.org_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND EXISTS(SELECT 1 FROM projects home WHERE home.id=c.project_id AND home.archived_at IS NULL) \
         AND c.client_id NOT IN ($4,$5) AND s.event=$3 AND {} AND (s.expires_at IS NULL OR s.expires_at>now()) \
         ORDER BY s.last_delivery_at DESC NULLS LAST,s.created_at",
        super::chat::DELIVERS.as_str()
    ))
    .bind(member)
    .bind(org)
    .bind(MESSAGE_UPDATED)
    .bind(crate::signal_discovery::HANDOFF_CLIENT)
    .bind(crate::agent_access::WEB_CLIENT)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(grant_id, label, client_id, origin, url, last_delivery_at, last_delivery_error)| {
                Destination {
                    grant_id,
                    label,
                    client_id,
                    origin,
                    url,
                    last_delivery_at,
                    last_delivery_error,
                }
            },
        )
        .collect())
}

/// The organization's Slack app, when it can send direct messages: (workspace name, whether this
/// member is linked to it).
async fn slack(pool: &sqlx::PgPool, org: Uuid, member: Uuid) -> AppResult<Option<(String, bool)>> {
    let row: Option<(Option<String>, bool)> = sqlx::query_as(
        "SELECT i.workspace_name,EXISTS(SELECT 1 FROM chat_links l WHERE l.install_id=i.id AND l.actor_id=$2 AND l.revoked_at IS NULL) \
         FROM chat_installs i WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL \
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
        "SELECT EXISTS(SELECT 1 FROM chat_installs WHERE org_id=$1 AND provider='slack' AND revoked_at IS NULL)",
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
fn describe(destination: &Destination, profile: &str, events: &[String]) -> Value {
    let mut value = match destination.origin.as_str() {
        "studio" => json!({
            "kind": "webhook",
            "connectionId": destination.grant_id,
            "label": destination.label,
            "standalone": destination.client_id == crate::agent_access::WEBHOOK_CLIENT,
            "host": host(&destination.url),
            "events": events,
        }),
        "chat" => json!({"kind": "slack"}),
        _ => json!({
            "kind": "agent",
            "connectionId": destination.grant_id,
            "label": destination.label,
            "detail": "The agent's own events subscription, such as ChatGPT's.",
        }),
    };
    value["profile"] = json!(profile);
    value["lastDeliveryAt"] = json!(destination.last_delivery_at);
    value["lastDeliveryError"] = json!(destination.last_delivery_error);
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
    let slack_profile = effective_slack(pool, org, member).await?;
    let stored: Vec<(String, String)> = sqlx::query_as(
        "SELECT target,profile FROM member_notification_profiles WHERE org_id=$1 AND member_id=$2",
    )
    .bind(org)
    .bind(member)
    .fetch_all(pool)
    .await?;
    let webhook_grants: Vec<Uuid> = destinations
        .iter()
        .filter(|d| d.origin == "studio")
        .map(|d| d.grant_id)
        .collect();
    let studio_events: Vec<(Uuid, String)> = if webhook_grants.is_empty() {
        Vec::new()
    } else {
        sqlx::query_as(
            "SELECT grant_id, event FROM mcp_event_subscriptions \
             WHERE grant_id = ANY($1) AND origin = 'studio' \
             ORDER BY grant_id, event",
        )
        .bind(&webhook_grants)
        .fetch_all(pool)
        .await?
    };
    let mut shown: Vec<Value> = Vec::new();
    let mut seen_connections: std::collections::HashSet<(String, Uuid)> =
        std::collections::HashSet::new();
    let mut seen_slack = false;
    for destination in &destinations {
        let profile = if destination.origin == "chat" {
            slack_profile.clone()
        } else {
            stored
                .iter()
                .find(|(target, _)| target == &destination.grant_id.to_string())
                .map(|(_, profile)| profile.clone())
                .unwrap_or_else(|| DEFAULT_CONNECTION_PROFILE.into())
        };
        if destination.origin == "chat" {
            if seen_slack {
                continue;
            }
            seen_slack = true;
            shown.push(describe(destination, &profile, &[]));
        } else {
            // One row per connection (grant_id), never collapsing distinct webhooks on the same host.
            let key = (destination.origin.clone(), destination.grant_id);
            if !seen_connections.insert(key) {
                continue;
            }
            let events: Vec<String> = if destination.origin == "studio" {
                studio_events
                    .iter()
                    .filter(|(grant_id, _)| *grant_id == destination.grant_id)
                    .map(|(_, event)| event.clone())
                    .collect()
            } else {
                Vec::new()
            };
            shown.push(describe(destination, &profile, &events));
        }
    }
    // Chosen, but the link or the first sweep is still to come.
    let slack_chosen = choice.as_deref() == Some("slack");
    let linked = slack.as_ref().is_some_and(|(_, linked)| *linked);
    // A linked member on Home only has no direct messages to wait for.
    if slack_chosen
        && !(linked && slack_profile == "none")
        && !shown.iter().any(|d| d["kind"] == "slack")
    {
        shown.push(json!({
            "kind": "slack",
            "profile": slack_profile,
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
pub(crate) const AFTER_SETUP: &str = "Always end with a test round trip: call create with path updates/tests?key=<new key>. Tell the person where the test went and ask them to confirm it arrived (a Claude routine run, a webhook automation run, a Slack direct message). If a destination failed, or they did not get it, say so plainly in one sentence, without quoting errors or addresses, and offer to try again.";

/// What a no records: the step is never offered again, in any client.
pub(crate) const ON_NO: &str = "Call update with path updates/declination, so no client offers this again. Then tell the person in one sentence that teammates' messages wait until the next time they use this bot, and that they can ask for updates any time.";

async fn send_tests(
    state: &AppState,
    org: Uuid,
    member: Uuid,
    sender: &Sender,
) -> AppResult<Value> {
    type WebhookRow = (
        String,
        Uuid,
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    );
    let webhooks: Vec<WebhookRow> = sqlx::query_as(
        "SELECT DISTINCT ON (s.grant_id) s.id,s.grant_id,s.url,s.auth_header,s.auth_header_sealed,s.secret,s.secret_sealed FROM mcp_event_subscriptions s \
         JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.org_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND EXISTS(SELECT 1 FROM projects home WHERE home.id=c.project_id AND home.archived_at IS NULL) \
         AND s.origin='studio' AND s.event=$3 ORDER BY s.grant_id,s.updated_at DESC",
    )
    .bind(member)
    .bind(org)
    .bind(MESSAGE_UPDATED)
    .fetch_all(&state.pool)
    .await?;
    let configured_secret = state.config.harness_service_secret.as_deref();
    let mut results = Vec::new();
    for (sub_id, connection, url, auth_legacy, auth_sealed, secret_legacy, secret_sealed) in
        webhooks
    {
        let owner = connection.to_string();
        let secret = studio_core::column_seal::open_required_sealed(
            configured_secret,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_SECRET,
            &sub_id,
            &owner,
            secret_legacy,
            secret_sealed,
        )?;
        let authorization = studio_core::column_seal::open_optional_sealed(
            configured_secret,
            studio_core::column_seal::MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
            &sub_id,
            &owner,
            auth_legacy,
            auth_sealed,
        )?;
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

fn attach_settings_url(mut result: Value, origin: &str) -> Value {
    result["settingsUrl"] =
        json!(crate::system_mcp::links::SettingsPage::PersonalAgents.url(origin));
    if result["slack"].is_null() {
        result["slackSetupUrl"] =
            json!(crate::system_mcp::links::SettingsPage::OrganizationAgents.url(origin));
    }
    result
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
            let mut result = attach_settings_url(
                self::state(&state.pool, org, member).await?,
                state.config.origin(),
            );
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
                return Err(AppError::NotConfigured(format!(
                    "This instance has no Slack app that can send direct messages. An admin connects one in {}. Offer another destination.",
                    crate::system_mcp::links::SettingsPage::OrganizationAgents.label(),
                )));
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

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProfileBody {
    target: String,
    profile: String,
}

/// Stores the signed-in member's profile for one destination. Slack goes through `set_dm`.
async fn put_profile(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Json(body): Json<ProfileBody>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    if !matches!(body.profile.as_str(), "all" | "balanced" | "none") {
        return Err(AppError::Invalid("Choose all, balanced, or none.".into()));
    }
    if body.target == "slack" {
        let link: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT i.id,l.external_user_id FROM chat_installs i \
             JOIN chat_links l ON l.install_id=i.id AND l.actor_id=$2 AND l.revoked_at IS NULL \
             WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL \
             ORDER BY l.created_at DESC LIMIT 1",
        )
        .bind(org)
        .bind(member)
        .fetch_optional(&state.pool)
        .await?;
        let Some((install, chat_user)) = link else {
            return Err(AppError::Invalid(
                "Your Slack account is not linked.".into(),
            ));
        };
        crate::chat::prompts::set_slack_profile(&state.pool, install, &chat_user, &body.profile)
            .await?;
    } else {
        let connection = Uuid::parse_str(&body.target).map_err(|_| {
            AppError::Invalid("Choose Slack or one of your agent connections.".into())
        })?;
        let owns: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_connections WHERE id=$1 AND org_id=$2 AND actor_id=$3 AND revoked_at IS NULL)",
        )
        .bind(connection)
        .bind(org)
        .bind(member)
        .fetch_one(&state.pool)
        .await?;
        if !owns {
            return Err(AppError::NotFound);
        }
        let mut tx = state.pool.begin().await?;
        save_profile(&mut tx, org, member, &connection.to_string(), &body.profile).await?;
        tx.commit().await?;
    }
    Ok(Json(self::state(&state.pool, org, member).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_updates_attaches_personal_agents_settings_url() {
        let base = json!({
            "setUp": false,
            "declined": false,
            "destinations": [],
            "lastDeliveredAt": null,
            "slack": null,
        });
        let enriched = attach_settings_url(base, "https://studio.example/");
        assert_eq!(
            enriched["settingsUrl"],
            "https://studio.example/#settings/agents"
        );
        assert_eq!(
            enriched["slackSetupUrl"],
            "https://studio.example/#settings/organization-agents"
        );
        let with_slack = attach_settings_url(
            json!({"slack": {"workspace": "Acme", "linked": false, "chosen": false}}),
            "https://studio.example/",
        );
        assert!(with_slack.get("slackSetupUrl").is_none(), "{with_slack}");
    }
}

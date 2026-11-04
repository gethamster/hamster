//! Webhooks a member sets on one of their agent connections in Studio settings, for clients
//! that receive webhooks but never call `events/subscribe` (a Grok routine, a Cursor
//! automation). The receiver proves nothing beyond answering a signed test event with 2xx;
//! an optional `Authorization` value is sent with every event, as the receiver expects.
//! Also serves `read help`: what this connection's client needs to receive events.
use super::{DISCOVERY_UPDATED, THREAD_UPDATED, store};
use crate::{
    AppState,
    agent_access::{self, Grant},
    auth::CurrentUser,
    error::{AppError, AppResult},
    webhooks::{Outcome, Secret, Sender},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderValue, StatusCode},
    routing::put,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

const MAX_HEADER: usize = 4096;
const MAX_URL: usize = 2048;

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/agent-connections/{id}/webhook",
        put(save).get(show).delete(remove),
    )
}

/// The caller's own live connection.
async fn owned(state: &AppState, user: &CurrentUser, id: Uuid) -> AppResult<Grant> {
    let grant = agent_access::active_grant(state, id)
        .await
        .map_err(|_| AppError::NotFound)?;
    if grant.actor_id != user.user_id {
        return Err(AppError::NotFound);
    }
    Ok(grant)
}

fn host(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let grant = owned(&state, &user, id).await?;
    let webhook = store::studio(&state.pool, grant.id).await?.map(|view| {
        // The URL can itself be the receiver's credential: show only where it goes.
        json!({
            "host": host(&view.url),
            "authorization": view.authorization,
            "events": view.events,
            "lastDeliveryAt": view.last_delivery_at,
            "lastDeliveryError": view.last_delivery_error,
        })
    });
    Ok(Json(json!({ "webhook": webhook })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Webhook {
    pub url: String,
    pub authorization: Option<String>,
    pub events: Vec<String>,
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Webhook>,
) -> AppResult<Json<Value>> {
    let grant = owned(&state, &user, id).await?;
    configure(&state, &grant, input, &Sender::default()).await?;
    agent_access::audit_operation(&state, &grant, "events.webhook.save", &json!({}), true).await?;
    show(State(state), user, Path(id)).await
}

async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let grant = owned(&state, &user, id).await?;
    store::replace_studio(&state.pool, grant.id, None).await?;
    agent_access::audit_operation(&state, &grant, "events.webhook.remove", &json!({}), true)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Validate, send a signed test event that must be answered with 2xx, then store.
pub(super) async fn configure(
    state: &AppState,
    grant: &Grant,
    input: Webhook,
    sender: &Sender,
) -> AppResult<()> {
    let invalid = |message: &str| AppError::Invalid(message.into());
    let url = input.url.trim();
    if url.len() > MAX_URL {
        return Err(invalid("The webhook URL is too long."));
    }
    sender
        .check_url(url)
        .map_err(|error| AppError::Invalid(format!("Webhook URL: {error}.")))?;
    let authorization = input
        .authorization
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(value) = authorization
        && (value.len() > MAX_HEADER || HeaderValue::from_str(value).is_err())
    {
        return Err(invalid(
            "The Authorization value must be one line of at most 4096 characters.",
        ));
    }
    let mut events: Vec<&str> = Vec::new();
    for event in &input.events {
        match event.as_str() {
            name @ (THREAD_UPDATED | DISCOVERY_UPDATED) if !events.contains(&name) => {
                events.push(name)
            }
            _ => return Err(invalid("Choose thread.updated, discovery.updated or both.")),
        }
    }
    if events.is_empty() {
        return Err(invalid("Choose at least one kind of event."));
    }
    let secret = new_secret()?;
    test(sender, grant, url, authorization, &secret).await?;
    let stored = store::replace_studio(
        &state.pool,
        grant.id,
        Some(store::StudioWebhook {
            url,
            auth_header: authorization,
            secret: &secret,
            events: &events,
        }),
    )
    .await?;
    if !stored {
        return Err(invalid(
            "This connection holds too many event subscriptions. Remove some first.",
        ));
    }
    Ok(())
}

fn new_secret() -> AppResult<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("random: {error}"))?;
    Ok(format!("whsec_{}", STANDARD.encode(bytes)))
}

async fn test(
    sender: &Sender,
    grant: &Grant,
    url: &str,
    authorization: Option<&str>,
    secret: &str,
) -> AppResult<()> {
    let secret = Secret::parse(secret)?;
    let id = format!("msg_test_{}", Uuid::new_v4().simple());
    let body = json!({
        "eventId": id,
        "name": "webhook.test",
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "data": {
            "connectionId": grant.id,
            "summary": "Studio will send System events for this agent connection here.",
            "next": "read help",
        },
    })
    .to_string();
    let mut headers = Vec::new();
    if let Some(value) = authorization {
        headers.push(("authorization", value));
    }
    match sender
        .post(url, &id, &secret, &headers, body.as_bytes())
        .await
    {
        Ok(Outcome::Delivered(_)) => Ok(()),
        Ok(Outcome::Rejected(status)) => Err(AppError::Invalid(format!(
            "The webhook refused the test event (status {status})."
        ))),
        Err(error) => Err(AppError::Invalid(format!(
            "The webhook did not accept the test event: {error}."
        ))),
    }
}

/// Which client a connection belongs to, for `read help`'s steps only: a configured client's
/// provider, a manual token's choice, or for a self-registered (`dcr_`) client a guess from
/// the name it registered with. That name is unverified, so it chooses help text, nothing else.
async fn client_kind(state: &AppState, grant: &Grant) -> AppResult<String> {
    if let Some(client) = state
        .config
        .agent_oauth_clients
        .iter()
        .find(|client| client.client_id == grant.client_id)
    {
        return Ok(client.provider.clone());
    }
    if !grant.client_id.starts_with("dcr_") {
        return Ok(grant.client_id.clone());
    }
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM agent_oauth_registrations WHERE client_id=$1")
            .bind(&grant.client_id)
            .fetch_optional(&state.pool)
            .await?;
    Ok(registered_kind(name.as_deref().unwrap_or_default()).to_owned())
}

/// The client a self-chosen registration name points to.
fn registered_kind(name: &str) -> &'static str {
    let name = name.to_lowercase();
    let has = |word: &str| {
        name.split(|c: char| !c.is_alphanumeric())
            .any(|part| part == word)
    };
    if has("grok") || has("xai") {
        "grok"
    } else if has("chatgpt") || has("openai") || has("codex") {
        "openai"
    } else if has("claude") || has("anthropic") {
        "claude"
    } else if has("cursor") {
        // Cursor agents, Grok Bot among them, register as Cursor.
        "cursor"
    } else {
        "other"
    }
}

/// `read help`: this connection's client, the webhooks it holds, and what to do next.
pub async fn help(state: &AppState, grant: &Grant) -> AppResult<Value> {
    let provider = client_kind(state, grant).await?;
    let provider = provider.as_str();
    let webhooks: Vec<Value> = store::held(&state.pool, grant.id)
        .await?
        .into_iter()
        .map(|(event, origin, url)| json!({"event": event, "setIn": origin, "host": host(&url)}))
        .collect();
    let studio = "In Studio, open Settings > Agents, choose this connection's Webhook, paste the receiver's URL (and its Authorization value, if it needs one), choose events, and save. Studio sends a test event first, so the receiver must answer it with 2xx.";
    let steps: Vec<&str> = match provider {
        "openai" => vec![
            "Nothing to set up: this client subscribes to System events itself (events/subscribe).",
        ],
        "grok" => vec![
            "Grok does not subscribe to events itself. In Grok, create a routine with a webhook trigger and copy its URL and token.",
            studio,
            "Tell the routine what to do with each event: tell the person data.summary, then make the System call in data.next once they answer.",
        ],
        "cursor" => vec![
            "This client (Cursor agents, Grok Bot among them) does not subscribe to events itself. Create a Cursor automation with a webhook trigger and copy its URL (https://api2.cursor.sh/automations/webhook/...) and its secret.",
            "In Studio, open Settings > Agents, choose this connection's Webhook, paste the automation URL and the Authorization value it expects (usually Bearer <secret>), choose events, and save. Studio sends a test event first, so the automation must answer it with 2xx.",
            "Tell the automation what to do with each event: tell the person data.summary, then make the System call in data.next once they answer.",
        ],
        _ => vec![
            "If this client supports MCP Events, it can subscribe itself (events/list, events/subscribe).",
            "Otherwise, use any HTTPS endpoint that runs an agent on a webhook (a Grok routine, a Cursor automation, your own server).",
            studio,
        ],
    };
    Ok(json!({
        "connectionId": grant.id,
        "client": provider,
        "webhooks": webhooks,
        "events": {
            "thread.updated": "A delivery thread started, reported progress, asked someone a question, is ready, blocked, completed or failed.",
            "discovery.updated": "A Discovery agent ask you started needs your input, reported progress, answered or failed.",
        },
        "steps": steps,
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn registration_names_choose_the_client_help() {
        for (name, kind) in [
            ("Grok", "grok"),
            ("Grok Bot (xAI)", "grok"),
            ("ChatGPT", "openai"),
            ("Claude Desktop", "claude"),
            ("Grokky Tools", "other"),
            ("Cursor", "cursor"),
            ("", "other"),
        ] {
            assert_eq!(super::registered_kind(name), kind, "{name}");
        }
    }
}

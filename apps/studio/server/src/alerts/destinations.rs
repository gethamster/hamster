//! Member-owned bot API destinations. Credentials are accepted on writes only.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    webhooks::{Delivery, Secret, Sender},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderName, HeaderValue, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use studio_core::restored::Restore;
use uuid::Uuid;

#[cfg(test)]
#[path = "destinations_tests.rs"]
mod tests;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    id: Uuid,
    name: String,
    url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body_template: Option<Value>,
    signing_secret: Option<String>,
}

pub(crate) struct Target {
    pub url: String,
    pub revision: i64,
    pub secret: Secret,
    pub headers: Vec<(String, String)>,
    pub body_template: Option<Value>,
}

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/alert-destinations", get(list).post(create))
        .route(
            "/api/v1/alert-destinations/{id}",
            put(update).delete(remove),
        )
        .route("/api/v1/alert-destinations/{id}/test", post(test))
}

fn private(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn invalid(message: &str) -> AppError {
    AppError::Invalid(message.into())
}

fn validate(input: &Input, sender: &Sender) -> AppResult<()> {
    if input.id.is_nil() || input.name.trim().is_empty() || input.name.chars().count() > 100 {
        return Err(invalid(
            "Give the destination a name of up to 100 characters.",
        ));
    }
    if input.url.len() > 2048 || sender.check_destination(&input.url).is_err() {
        return Err(invalid("Use a public HTTPS URL for the bot endpoint."));
    }
    let url = url::Url::parse(&input.url)
        .map_err(|_| invalid("Use a public HTTPS URL for the bot endpoint."))?;
    if url.fragment().is_some() {
        return Err(invalid("Remove the fragment from the endpoint URL."));
    }
    let mut size = 0usize;
    let mut names = std::collections::BTreeSet::new();
    for (name, value) in &input.headers {
        let lower = name.to_ascii_lowercase();
        size += name.len() + value.len();
        if HeaderName::from_bytes(name.as_bytes()).is_err()
            || HeaderValue::from_str(value).is_err()
            || !names.insert(lower.clone())
            || blocked_header(&lower)
        {
            return Err(invalid(
                "Use API authentication headers without connection or forwarding headers.",
            ));
        }
    }
    if size > 8192 || input.headers.len() > 16 {
        return Err(invalid("Use at most 16 headers totaling 8192 bytes."));
    }
    if let Some(secret) = &input.signing_secret {
        Secret::parse(secret).map_err(|_| invalid("Use the complete whsec_ signing secret."))?;
    }
    if let Some(template) = &input.body_template {
        if serde_json::to_vec(template).map_or(true, |v| v.len() > 32768) {
            return Err(invalid("Use a JSON body template of up to 32768 bytes."));
        }
        render(
            template,
            &json!({"summary":"test","event":"alert.test","alert":{},"value":0,"status":"test"}),
            0,
        )?;
    }
    Ok(())
}

fn blocked_header(name: &str) -> bool {
    matches!(
        name,
        "host"
            | "cookie"
            | "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "te"
            | "trailer"
            | "upgrade"
            | "accept-encoding"
            | "content-length"
            | "content-type"
            | "forwarded"
    ) || name.starts_with("proxy-")
        || name.starts_with("x-forwarded-")
        || name.starts_with("webhook-")
}

fn render(template: &Value, payload: &Value, depth: usize) -> AppResult<Value> {
    let mut budget = crate::webhooks::MAX_BODY;
    render_bounded(template, payload, depth, &mut budget)
}

fn render_bounded(
    template: &Value,
    payload: &Value,
    depth: usize,
    budget: &mut usize,
) -> AppResult<Value> {
    if depth > 24 {
        return Err(invalid("Use a body template with fewer nested values."));
    }
    Ok(match template {
        Value::String(text) => {
            let tokens = ["summary", "event", "alert", "value", "status"];
            if let Some(key) = tokens.iter().find(|key| text == &format!("{{{{{key}}}}}")) {
                let value = payload
                    .get(*key)
                    .or_else(|| (*key == "event").then(|| payload.get("name")).flatten())
                    .cloned()
                    .unwrap_or(Value::Null);
                let size = serde_json::to_vec(&value)
                    .map_err(|_| invalid("The alert body could not be encoded."))?
                    .len();
                *budget = budget
                    .checked_sub(size)
                    .ok_or_else(|| invalid("The alert body is too large."))?;
                return Ok(value);
            }
            let mut result = String::new();
            let mut remaining = text.as_str();
            while let Some((before, after)) = remaining.split_once("{{") {
                result.push_str(before);
                let Some((key, tail)) = after.split_once("}}") else {
                    return Err(invalid(
                        "Close each body template variable with two braces.",
                    ));
                };
                if !tokens.contains(&key) {
                    return Err(invalid(
                        "Use summary, event, alert, value, or status as template variables.",
                    ));
                }
                let value = payload
                    .get(key)
                    .or_else(|| (key == "event").then(|| payload.get("name")).flatten())
                    .unwrap_or(&Value::Null);
                result.push_str(
                    &value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string()),
                );
                if result.len() > *budget {
                    return Err(invalid("The alert body is too large."));
                }
                remaining = tail;
            }
            if remaining.contains("}}") {
                return Err(invalid("Open each body template variable with two braces."));
            }
            result.push_str(remaining);
            *budget = budget
                .checked_sub(result.len())
                .ok_or_else(|| invalid("The alert body is too large."))?;
            Value::String(result)
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|v| render_bounded(v, payload, depth + 1, budget))
                .collect::<AppResult<_>>()?,
        ),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .map(|(key, value)| {
                    Ok((
                        key.clone(),
                        render_bounded(value, payload, depth + 1, budget)?,
                    ))
                })
                .collect::<AppResult<_>>()?,
        ),
        value => value.clone(),
    })
}

pub(super) fn body(target: &Target, payload: &Value) -> AppResult<Vec<u8>> {
    let rendered = target
        .body_template
        .as_ref()
        .map(|v| render(v, payload, 0))
        .transpose()?
        .unwrap_or_else(|| payload.clone());
    let bytes = serde_json::to_vec(&rendered)
        .map_err(|_| invalid("The alert body could not be encoded."))?;
    if bytes.len() > crate::webhooks::MAX_BODY {
        return Err(invalid("The alert body is too large."));
    }
    Ok(bytes)
}

fn seal_headers(
    secret: &str,
    id: Uuid,
    actor: Uuid,
    headers: &BTreeMap<String, String>,
) -> AppResult<Value> {
    let encoded = serde_json::to_string(headers)
        .map_err(|_| invalid("The destination headers could not be encoded."))?;
    let sealed = studio_core::column_seal::seal_with(
        secret,
        studio_core::column_seal::ALERT_DESTINATION_HEADERS,
        &id.to_string(),
        &actor.to_string(),
        &encoded,
    )?;
    Ok(Value::String(sealed))
}

/// Whether the row's columns do not open, whatever the reason. Logged once.
fn unreadable(restore: &Restore, error: &AppError, row: &sqlx::postgres::PgRow) -> bool {
    lost(restore, error, row);
    matches!(error, AppError::Internal(_))
}

/// Whether the row's columns were sealed with a key that the restore of this workspace lost.
fn lost(restore: &Restore, error: &AppError, row: &sqlx::postgres::PgRow) -> bool {
    let updated_at: chrono::DateTime<chrono::Utc> = row.get("updated_at");
    matches!(error, AppError::Internal(_))
        && restore.lost("alert_destinations", updated_at.timestamp_millis())
}

fn open_headers(
    configured_secret: Option<&str>,
    id: Uuid,
    actor: Uuid,
    stored: Value,
) -> AppResult<BTreeMap<String, String>> {
    let Value::String(sealed) = stored else {
        return Err(invalid("The saved destination headers could not be read."));
    };
    let plain = studio_core::column_seal::open(
        configured_secret,
        studio_core::column_seal::ALERT_DESTINATION_HEADERS,
        &id.to_string(),
        &actor.to_string(),
        &sealed,
    )?;
    serde_json::from_str(&plain)
        .map_err(|_| invalid("The saved destination headers could not be read."))
}

#[cfg(test)]
pub(super) async fn list_for(pool: &PgPool, actor: Uuid) -> AppResult<Vec<Value>> {
    list_for_with_secret(pool, None, actor).await
}

pub(super) async fn list_for_with_secret(
    pool: &PgPool,
    configured_secret: Option<&str>,
    actor: Uuid,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query("SELECT id,name,url,headers,body_template IS NOT NULL AS custom_body,updated_at FROM alert_destinations WHERE actor_id=$1 ORDER BY name,id")
        .bind(actor).fetch_all(pool).await?;
    let restore = Restore::read_from(pool, configured_secret).await?;
    rows.iter()
        .map(|row| {
            let id: Uuid = row.get("id");
            let url: String = row.get("url");
            // One whose headers do not open is still listed, so that it can be replaced.
            let headers = match open_headers(configured_secret, id, actor, row.get("headers")) {
                Err(error) if unreadable(&restore, &error, row) => BTreeMap::new(),
                opened => opened?,
            };
            let names: Vec<String> = headers.keys().cloned().collect();
            Ok(json!({
                "id": id,
                "name": row.get::<String, _>("name"),
                "host": url::Url::parse(&url).ok().and_then(|v| v.host_str().map(str::to_owned)),
                "authConfigured": !names.is_empty(),
                "headerNames": names,
                "hasBodyTemplate": row.get::<bool, _>("custom_body"),
            }))
        })
        .collect()
}

async fn list(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    Ok(private(
        json!({"items": list_for_with_secret(&state.pool, state.config.harness_service_secret.as_deref(), user.user_id).await?}),
    ))
}

pub(super) async fn authorize(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<()> {
    if current(&state.pool, actor, id, 0).await? {
        Ok(())
    } else {
        Err(AppError::NotFound)
    }
}

pub(super) async fn current(
    pool: &PgPool,
    actor: Uuid,
    id: Uuid,
    revision: i64,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM alert_destinations WHERE id=$1 AND actor_id=$2 AND ($3=0 OR revision=$3))")
        .bind(id).bind(actor).bind(revision).fetch_one(pool).await?)
}

#[cfg(test)]
pub(crate) async fn save_for_test(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    name: &str,
    url: &str,
    headers: BTreeMap<String, String>,
    signing_secret: Option<String>,
    replace: bool,
) -> AppResult<Response> {
    save(
        state,
        actor,
        Input {
            id,
            name: name.to_owned(),
            url: url.to_owned(),
            headers,
            body_template: None,
            signing_secret,
        },
        replace,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn load_for_test(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Target> {
    load(state, actor, id).await?.ok_or(AppError::NotFound)
}

#[cfg(test)]
pub(crate) async fn list_for_test(state: &AppState, actor: Uuid) -> AppResult<Vec<Value>> {
    list_for_with_secret(
        &state.pool,
        state.config.harness_service_secret.as_deref(),
        actor,
    )
    .await
}

pub(super) async fn load(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Option<Target>> {
    let row = sqlx::query("SELECT url,headers,signing_secret,body_template,revision,updated_at FROM alert_destinations WHERE id=$1 AND actor_id=$2")
        .bind(id).bind(actor).fetch_optional(&state.pool).await?;
    let configured_secret = state.config.harness_service_secret.as_deref();
    let Some(row) = row else { return Ok(None) };
    let restore = Restore::read_from(&state.pool, configured_secret).await?;
    let target = || -> AppResult<Target> {
        let headers = open_headers(configured_secret, id, actor, row.get("headers"))?;
        let stored_secret: String = row.get("signing_secret");
        let secret = studio_core::column_seal::open(
            configured_secret,
            studio_core::column_seal::ALERT_DESTINATION_SIGNING_SECRET,
            &id.to_string(),
            &actor.to_string(),
            &stored_secret,
        )?;
        Ok(Target {
            url: row.get("url"),
            revision: row.get("revision"),
            secret: Secret::parse(&secret)
                .map_err(|_| invalid("The saved signing secret could not be read."))?,
            headers: headers.into_iter().collect(),
            body_template: row.get("body_template"),
        })
    };
    match target() {
        Ok(target) => Ok(Some(target)),
        // Nothing can be sent there until its owner saves it again.
        Err(error) if lost(&restore, &error, &row) => Ok(None),
        Err(error) => Err(error),
    }
}

async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Input>,
) -> AppResult<Response> {
    save(&state, user.user_id, input, false).await
}

async fn update(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Input>,
) -> AppResult<Response> {
    if id != input.id {
        return Err(invalid("Use the destination ID from the URL."));
    }
    save(&state, user.user_id, input, true).await
}

async fn save(state: &AppState, actor: Uuid, input: Input, replace: bool) -> AppResult<Response> {
    validate(&input, &Sender::for_config(&state.config))?;
    let seal_secret =
        studio_core::column_seal::resolve_secret(state.config.harness_service_secret.as_deref())?;
    let encoded_input =
        serde_json::to_vec(&input).map_err(|_| invalid("The destination could not be encoded."))?;
    let hash = studio_core::column_seal::keyed_digest_with(
        &seal_secret,
        studio_core::column_seal::ALERT_DESTINATION_REQUEST_HASH,
        &encoded_input,
    );
    let legacy_hash = hex::encode(Sha256::digest(&encoded_input));
    let keyed_legacy_hash = studio_core::column_seal::keyed_legacy_digest_with(
        &seal_secret,
        studio_core::column_seal::ALERT_DESTINATION_REQUEST_HASH,
        &legacy_hash,
    );
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("alert-destination:{}", input.id))
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("alert-destinations:{actor}"))
        .execute(&mut *tx)
        .await?;
    let previous = sqlx::query("SELECT actor_id,url,signing_secret,request_hash,updated_at FROM alert_destinations WHERE id=$1 FOR UPDATE").bind(input.id).fetch_optional(&mut *tx).await?;
    if previous
        .as_ref()
        .is_some_and(|v| v.get::<Uuid, _>("actor_id") != actor)
    {
        return Err(AppError::NotFound);
    }
    if let Some(row) = &previous {
        let stored_hash: String = row.get("request_hash");
        if studio_core::column_seal::digest_matches(&stored_hash, &hash, &keyed_legacy_hash) {
            tx.commit().await?;
            return projection(state, actor, input.id).await;
        }
        if !replace {
            return Err(AppError::Conflict(
                "This destination ID already has different settings.".into(),
            ));
        }
    }
    if replace && previous.is_none() {
        return Err(AppError::NotFound);
    }
    if previous.is_none() {
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM alert_destinations WHERE actor_id=$1")
                .bind(actor)
                .fetch_one(&mut *tx)
                .await?;
        if count >= 64 {
            return Err(invalid("Remove a destination before adding another."));
        }
    }
    let retained = match previous
        .as_ref()
        .filter(|v| v.get::<String, _>("url") == input.url)
    {
        Some(row) => {
            let stored: String = row.get("signing_secret");
            let restore = Restore::read(&mut tx, Some(&seal_secret)).await?;
            match studio_core::column_seal::open_with(
                &seal_secret,
                studio_core::column_seal::ALERT_DESTINATION_SIGNING_SECRET,
                &input.id.to_string(),
                &actor.to_string(),
                &stored,
            ) {
                Err(error) if lost(&restore, &error, row) => None,
                opened => Some(opened?),
            }
        }
        None => None,
    };
    let secret = match input.signing_secret {
        Some(value) => value,
        None => match retained {
            Some(value) => value,
            None => {
                let mut bytes = [0; 32];
                getrandom::fill(&mut bytes)
                    .map_err(|_| invalid("The destination could not be saved. Try again."))?;
                format!("whsec_{}", STANDARD.encode(bytes))
            }
        },
    };
    let sealed_headers = seal_headers(&seal_secret, input.id, actor, &input.headers)?;
    let sealed_secret = studio_core::column_seal::seal_with(
        &seal_secret,
        studio_core::column_seal::ALERT_DESTINATION_SIGNING_SECRET,
        &input.id.to_string(),
        &actor.to_string(),
        &secret,
    )?;
    sqlx::query("INSERT INTO alert_destinations(id,actor_id,name,url,headers,body_template,signing_secret,request_hash) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(id) DO UPDATE SET name=EXCLUDED.name,url=EXCLUDED.url,headers=EXCLUDED.headers,body_template=EXCLUDED.body_template,signing_secret=EXCLUDED.signing_secret,request_hash=EXCLUDED.request_hash,revision=alert_destinations.revision+1,updated_at=now()")
        .bind(input.id).bind(actor).bind(input.name.trim()).bind(input.url).bind(sealed_headers).bind(input.body_template).bind(sealed_secret).bind(hash).execute(&mut *tx).await?;
    if replace {
        sqlx::query("UPDATE telemetry_alerts SET revision=revision+1,lease_id=NULL,lease_until=NULL,updated_at=now() WHERE actor_id=$1 AND definition->>'destinationId'=$2")
            .bind(actor).bind(input.id.to_string()).execute(&mut *tx).await?;
        sqlx::query("UPDATE telemetry_alert_deliveries d SET state='cancelled' FROM telemetry_alerts a WHERE d.alert_id=a.id AND a.actor_id=$1 AND a.definition->>'destinationId'=$2 AND d.state='pending'")
            .bind(actor).bind(input.id.to_string()).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    projection(state, actor, input.id).await
}

async fn projection(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Response> {
    let item = list_for_with_secret(
        &state.pool,
        state.config.harness_service_secret.as_deref(),
        actor,
    )
    .await?
    .into_iter()
    .find(|v| v["id"] == id.to_string())
    .ok_or(AppError::NotFound)?;
    Ok(private(item))
}

async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let mut tx = state.pool.begin().await?;
    let owned: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM alert_destinations WHERE id=$1 AND actor_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(user.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    if owned.is_none() {
        return Err(AppError::NotFound);
    }
    let used: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM telemetry_alerts WHERE actor_id=$1 AND definition->>'destinationId'=$2)")
        .bind(user.user_id).bind(id.to_string()).fetch_one(&mut *tx).await?;
    if used {
        return Err(AppError::Conflict(
            "Change the alerts using this destination before removing it.".into(),
        ));
    }
    sqlx::query("DELETE FROM alert_destinations WHERE id=$1 AND actor_id=$2")
        .bind(id)
        .bind(user.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(private(json!({"deleted":true})))
}

async fn test(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let target = load(&state, user.user_id, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let event_id = Uuid::new_v4().to_string();
    let payload = json!({"id":event_id,"event":"alert.test","summary":"This is a test alert from Studio.","status":"test","value":1,"alert":{"name":"Test alert"}});
    let bytes = body(&target, &payload)?;
    let headers: Vec<(&str, &str)> = target
        .headers
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let result = Sender::for_config(&state.config)
        .raw_deliver_if(
            &target.url,
            &event_id,
            &target.secret,
            &headers,
            &bytes,
            &|| current(&state.pool, user.user_id, id, target.revision),
        )
        .await;
    match result {
        Some(Delivery::Delivered) => Ok(private(json!({"delivered":true}))),
        Some(Delivery::Failed(error)) => Err(AppError::Unavailable(error.describe().into())),
        Some(Delivery::Gone | Delivery::TooLarge) => Err(invalid(
            "The bot endpoint rejected the test alert. Check its settings.",
        )),
        None => Err(AppError::Conflict(
            "The destination changed during the test. Test its current settings.".into(),
        )),
    }
}

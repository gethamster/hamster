//! Applications added from Slack's Set it up dialog, and the one-time key page for them.
//! The key is sealed in `app_secrets` with the creating admin as owner the moment Signals
//! returns it, so it is never in Slack, a queued chat event, a log or a model's context.
use super::{application, host::Host, private, revoke_credential};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    variables::sealed,
};
use axum::{
    Router,
    extract::{Path, State},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// How long the sealed key waits for its admin to store it.
pub(crate) const KEY_HOURS: i32 = 24;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/keys",
            get(keys),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/keys/{setup}/stored",
            post(stored),
        )
}

/// What the Slack dialog asked for, and where its reply goes.
pub(crate) struct NewSetup {
    pub operation: String,
    pub org: Uuid,
    pub project: Uuid,
    pub actor: Uuid,
    pub name: String,
    pub environment: String,
    pub repository: Option<String>,
    pub host: Option<Host>,
    /// The host page the key goes on, as (label, URL).
    pub host_page: Option<(String, String)>,
    pub install: Uuid,
    pub channel: String,
    pub thread_ts: String,
}

/// One recorded setup. It never holds the key.
#[derive(Clone, Debug)]
pub(crate) struct Setup {
    pub id: Uuid,
    pub org: Uuid,
    pub project: Uuid,
    pub credential: Uuid,
    pub name: String,
    pub environment: String,
    pub host: Option<String>,
    /// The host page the key goes on, as (label, URL).
    pub host_page: Option<(String, String)>,
    /// The connected repository the person chose, by its full name.
    pub repository: Option<String>,
    pub thread: Option<Uuid>,
    pub revoked: bool,
    /// None once the Slack install it came from is gone.
    pub install: Option<Uuid>,
    pub channel: String,
    pub thread_ts: String,
}

impl Setup {
    /// A repository was chosen and no thread came of it: its code already exports telemetry, or
    /// the thread could not be opened. The person can still open one.
    pub(crate) fn offers_thread(&self) -> bool {
        self.repository.is_some() && self.thread.is_none() && !self.revoked
    }
}

/// A setup with its application's environment. `s` is the setup row.
const SELECT: &str = "SELECT s.id,s.org_id,s.project_id,s.credential_id,s.name,a.environment,s.host,s.host_label,s.host_url,s.repository,s.thread_id,s.install_id,s.channel,s.thread_ts, \
     (s.revoked_at IS NOT NULL OR a.revoked_at IS NOT NULL) AS revoked \
     FROM s JOIN telemetry_applications a ON a.credential_id=s.credential_id";

fn from_row(row: &sqlx::postgres::PgRow) -> Setup {
    Setup {
        id: row.get("id"),
        org: row.get("org_id"),
        project: row.get("project_id"),
        credential: row.get("credential_id"),
        name: row.get("name"),
        environment: row.get("environment"),
        host: row.get("host"),
        host_page: row
            .get::<Option<String>, _>("host_label")
            .zip(row.get::<Option<String>, _>("host_url")),
        repository: row.get("repository"),
        thread: row.get("thread_id"),
        revoked: row.get("revoked"),
        install: row.get("install_id"),
        channel: row.get("channel"),
        thread_ts: row.get("thread_ts"),
    }
}

pub(crate) async fn by_operation(state: &AppState, operation: &str) -> AppResult<Option<Setup>> {
    Ok(sqlx::query(&format!(
        "WITH s AS (SELECT * FROM telemetry_setups WHERE operation=$1) {SELECT}"
    ))
    .bind(operation)
    .fetch_optional(&state.pool)
    .await?
    .as_ref()
    .map(from_row))
}

pub(crate) async fn by_id(state: &AppState, id: Uuid) -> AppResult<Option<Setup>> {
    Ok(sqlx::query(&format!(
        "WITH s AS (SELECT * FROM telemetry_setups WHERE id=$1) {SELECT}"
    ))
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .as_ref()
    .map(from_row))
}

/// Adds the application once per operation: a retried Slack submit answers the setup it
/// already made. Needs the install's app-secret key, so a key is never made that Studio
/// cannot keep.
pub(crate) async fn add(state: &AppState, new: NewSetup) -> AppResult<Setup> {
    if !sealed::available() {
        return Err(AppError::Unavailable(
            "This installation cannot keep a new token safely yet.".into(),
        ));
    }
    let (keys, _) = sealed::ready()?;
    // ponytail: chat events are claimed one at a time with a 5-minute lease, so two workers
    // only run one submit together after a 5-minute hang. Add a claim row if that shows up.
    if let Some(done) = by_operation(state, &new.operation).await? {
        return Ok(done);
    }
    let created = application::create(
        state,
        new.actor,
        new.org,
        new.project,
        &new.operation,
        &new.environment,
        &new.name,
    )
    .await?;
    let credential = created["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| AppError::Unavailable("Signals did not name the new application.".into()))?;
    let Some(token) = created["token"].as_str().filter(|t| !t.is_empty()) else {
        if let Some(done) = by_operation(state, &new.operation).await? {
            return Ok(done);
        }
        // A replay answers without the key: it is lost, so the application must not stay.
        let operation = Uuid::new_v5(
            &Uuid::NAMESPACE_OID,
            format!("{}:orphan", new.operation).as_bytes(),
        );
        revoke_credential(
            state,
            new.actor,
            new.org,
            new.project,
            credential,
            operation,
        )
        .await?;
        return Err(AppError::Conflict(
            "Hamster could not keep the new token, so it removed that application.".into(),
        ));
    };
    let id = Uuid::new_v4();
    // The sealed key and its row commit together, so neither outlives the other. No network
    // call runs inside this transaction.
    let mut tx = state.pool.begin().await?;
    let key_ref =
        sealed::store_with(&mut *tx, keys, new.actor, Uuid::new_v4(), token, None).await?;
    let inserted = sqlx::query(&format!(
        "WITH s AS (INSERT INTO telemetry_setups(id,operation,org_id,project_id,created_by,credential_id,name,repository,host,key_ref,key_expires_at,install_id,channel,thread_ts,host_label,host_url) \
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,now()+make_interval(hours=>$11),$12,$13,$14,$15,$16) \
         ON CONFLICT (operation) DO NOTHING RETURNING *) {SELECT}"
    ))
    .bind(id)
    .bind(&new.operation)
    .bind(new.org)
    .bind(new.project)
    .bind(new.actor)
    .bind(credential)
    .bind(&new.name)
    .bind(&new.repository)
    .bind(new.host.as_ref().map(Host::name))
    .bind(&key_ref)
    .bind(KEY_HOURS)
    .bind(new.install)
    .bind(&new.channel)
    .bind(&new.thread_ts)
    .bind(new.host_page.as_ref().map(|(label, _)| label))
    .bind(new.host_page.as_ref().map(|(_, url)| url))
    .fetch_optional(&mut *tx)
    .await?;
    match inserted {
        Some(row) => {
            tx.commit().await?;
            Ok(from_row(&row))
        }
        None => {
            drop(tx);
            by_operation(state, &new.operation)
                .await?
                .ok_or(AppError::NotFound)
        }
    }
}

pub(crate) async fn set_thread(state: &AppState, setup: Uuid, thread: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE telemetry_setups SET thread_id=$2 WHERE id=$1")
        .bind(setup)
        .bind(thread)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// Deletes the sealed key of one setup (or of every setup past its time) and forgets it.
pub(crate) async fn drop_keys(state: &AppState, only: Option<Uuid>) -> AppResult<u64> {
    // The secret and its reference go in one transaction: a failure leaves both for the
    // next pass, never a secret nothing points to.
    let mut tx = state.pool.begin().await?;
    let rows = sqlx::query(
        "WITH old AS (SELECT id,created_by,key_ref FROM telemetry_setups WHERE key_ref IS NOT NULL \
         AND (id=$1 OR ($1::uuid IS NULL AND key_expires_at<=now())) FOR UPDATE) \
         UPDATE telemetry_setups t SET key_ref=NULL FROM old WHERE t.id=old.id \
         RETURNING old.created_by, old.key_ref AS old",
    )
    .bind(only)
    .fetch_all(&mut *tx)
    .await?;
    for row in &rows {
        if let Some(old) = row.get::<Option<String>, _>("old") {
            sealed::revoke_with(&mut *tx, row.get("created_by"), &old).await?;
        }
    }
    tx.commit().await?;
    Ok(rows.len() as u64)
}

/// Ends every setup on `credential` after its application was revoked.
pub(crate) async fn close_for_credential(state: &AppState, credential: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE telemetry_applications SET revoked_at=COALESCE(revoked_at,now()) WHERE credential_id=$1",
    )
    .bind(credential)
    .execute(&state.pool)
    .await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM telemetry_setups WHERE credential_id=$1 AND revoked_at IS NULL",
    )
    .bind(credential)
    .fetch_all(&state.pool)
    .await?;
    for id in ids {
        mark_revoked(state, id).await?;
    }
    Ok(())
}

/// Marks a setup revoked and deletes its key, after its application was revoked.
pub(crate) async fn mark_revoked(state: &AppState, setup: Uuid) -> AppResult<()> {
    sqlx::query(
        "WITH s AS (UPDATE telemetry_setups SET revoked_at=COALESCE(revoked_at,now()) WHERE id=$1 RETURNING credential_id) \
         UPDATE telemetry_applications a SET revoked_at=COALESCE(a.revoked_at,now()) FROM s WHERE a.credential_id=s.credential_id",
    )
    .bind(setup)
    .execute(&state.pool)
    .await?;
    drop_keys(state, Some(setup)).await?;
    Ok(())
}

/// The keys waiting for this admin in this project, opened for the page. Only their own,
/// and only while they still have `manage_access`. One that does not open is `unreadable` and
/// comes without its key, so the page can say so and offer a new one.
async fn keys(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    state
        .authz
        .check(user.user_id, org, project, "manage_access")
        .await?;
    let rows = sqlx::query(
        "SELECT s.id,s.credential_id,s.name,a.environment,s.repository,s.host,s.host_label,s.host_url,s.key_ref,s.key_expires_at \
         FROM telemetry_setups s JOIN telemetry_applications a ON a.credential_id=s.credential_id \
         WHERE s.org_id=$1 AND s.project_id=$2 AND s.created_by=$3 AND s.key_ref IS NOT NULL \
         AND s.key_expires_at>now() AND s.revoked_at IS NULL ORDER BY s.created_at",
    )
    .bind(org)
    .bind(project)
    .bind(user.user_id)
    .fetch_all(&state.pool)
    .await?;
    let mut items = Vec::new();
    for row in rows {
        let key = match sealed::read(user.user_id, row.get::<&str, _>("key_ref")).await {
            Ok(key) => Some(key),
            // One unreadable key must not hide the others. A database error says nothing about
            // the key, so it fails the request instead.
            Err(error @ (AppError::Unavailable(_) | AppError::Forbidden)) => {
                tracing::warn!(%error, setup = %row.get::<Uuid, _>("id"), "telemetry key not opened");
                None
            }
            Err(error) => return Err(error),
        };
        let mut item = json!({
            "id": row.get::<Uuid, _>("id"),
            "credentialId": row.get::<Uuid, _>("credential_id"),
            "name": row.get::<String, _>("name"),
            "environment": row.get::<String, _>("environment"),
            "host": row.get::<Option<String>, _>("host"),
            "hostPage": row.get::<Option<String>, _>("host_url").map(|url| json!({
                "label": row.get::<Option<String>, _>("host_label"),
                "url": url,
            })),
            "expiresAt": row.get::<chrono::DateTime<chrono::Utc>, _>("key_expires_at"),
            "unreadable": key.is_none(),
        });
        if let Some(key) = key {
            item["headerLine"] = json!(format!(
                "OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20{key}"
            ));
            item["key"] = json!(key);
        }
        items.push(item);
    }
    Ok(private(json!({ "items": items })))
}

/// "I have stored it": deletes the key for good.
async fn stored(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, setup)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Response> {
    state
        .authz
        .check(user.user_id, org, project, "manage_access")
        .await?;
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM telemetry_setups WHERE id=$1 AND org_id=$2 AND project_id=$3 AND created_by=$4)",
    )
    .bind(setup)
    .bind(org)
    .bind(project)
    .bind(user.user_id)
    .fetch_one(&state.pool)
    .await?;
    if !owned {
        return Err(AppError::NotFound);
    }
    drop_keys(&state, Some(setup)).await?;
    Ok(private(json!({ "stored": true })))
}

/// What Signals says about one application's key.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The first batch arrived; Signals' Last received time.
    Received(String),
    Waiting,
    /// Revoked, in Settings → Telemetry or elsewhere.
    Revoked,
}

/// Reads a Signals credential record. A revoked key wins over an earlier batch.
pub(crate) fn reading(item: &Value) -> Reading {
    let set = |field: &str| item[field].as_str().filter(|value| !value.is_empty());
    match (set("revoked_at"), set("last_received_at")) {
        (Some(_), _) => Reading::Revoked,
        (None, Some(at)) => Reading::Received(at.to_owned()),
        (None, None) => Reading::Waiting,
    }
}

/// One application's state, read with Studio's own Signals grant.
pub(crate) async fn last_received(state: &AppState, setup: &Setup) -> AppResult<Reading> {
    let (tenant, backend) =
        crate::integrations::telemetry_scope(&state.pool, setup.org, setup.project).await?;
    let client = super::Clients::configured(setup.org)?.within_signals_project(setup.project);
    let id = setup.credential.to_string();
    let item: Value = client
        .signals_read(&backend, &tenant, &["v1", "telemetry", "credentials", &id])
        .await?;
    Ok(reading(&item))
}

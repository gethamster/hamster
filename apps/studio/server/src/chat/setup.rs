//! Connect, choose the project, disconnect: an organization admin manages the organization's
//! own app for each provider (Settings → Organization → Agents). Credentials are taken once, proved with
//! the provider, and kept in the secret store. Reads only say that they are set.
use super::{Connected, Provider, ingress::request_url};
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}",
            get(status).put(connect).delete(disconnect),
        )
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/project",
            put(choose_project),
        )
}

/// Checks the caller manages `org` and names a provider Studio has.
pub(super) async fn admin(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    provider: &str,
) -> AppResult<Provider> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    Provider::parse(provider).ok_or(AppError::NotFound)
}

async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    // Settings shows this load's answer when Slack replies quickly; a slow Slack only delays the
    // result to the next load, the check keeps running in the background. Between full checks a
    // refused mark is still re-checked (once a minute), so one load clears it once Slack accepts
    // the token again.
    let check = check_token_soon(&state, org, provider);
    let _ = tokio::time::timeout(TOKEN_CHECK_WAIT, async {
        match check {
            Some(check) => drop(check.await),
            None => {
                if let Ok(Some(install)) = active_install(&state, org, provider).await {
                    recheck_refused_token(&state, &install).await;
                }
            }
        }
    })
    .await;
    view(&state, org, provider).await.map(Json)
}

/// Slack's refusals that mean the install's bot token no longer works. A reconnect, a token check or
/// any later Slack call that works with the same token clears them.
const REFUSED_TOKEN_CODES: [&str; 4] = [
    "invalid_auth",
    "account_inactive",
    "token_revoked",
    "not_authed",
];

/// Whether `error` is Slack refusing the install's token itself (`REFUSED_TOKEN_CODES`).
pub(crate) fn token_refused(error: &AppError) -> bool {
    // Slack's code, as `slack::api::call` puts it in its error: "Slack refused {method} ({code})."
    let text = error.to_string();
    REFUSED_TOKEN_CODES
        .iter()
        .any(|code| text.contains(&format!("({code})")))
}

/// Marks the install broken when `error` is a refused token, so Settings asks for a reconnect.
pub(crate) async fn note_refused_token(pool: &sqlx::PgPool, install: Uuid, error: &AppError) {
    if token_refused(error)
        && let Err(db) = set_token_refused(pool, install, true).await
    {
        tracing::warn!(%install, error = %db, "could not mark the chat install's token refused");
    }
}

/// Clears the refused mark after a Slack call with the install's token worked again, so Settings
/// and Channel routing recover without waiting for a token check. Costs one indexed no-op update
/// while the token is fine.
pub(crate) async fn note_token_works(pool: &sqlx::PgPool, install: Uuid) {
    if let Err(db) = set_token_refused(pool, install, false).await {
        tracing::warn!(%install, error = %db, "could not clear the chat install's refused token");
    }
}

/// Records (`refused`) or clears that the provider refuses the install's token. A new install
/// row (Replace credentials or a finished connect) starts clear.
pub(crate) async fn set_token_refused(
    pool: &sqlx::PgPool,
    install: Uuid,
    refused: bool,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_installs SET token_refused_at=CASE WHEN $2 THEN now() END, updated_at=now() \
         WHERE id=$1 AND revoked_at IS NULL AND (token_refused_at IS NULL) = $2",
    )
    .bind(install)
    .bind(refused)
    .execute(pool)
    .await?;
    Ok(())
}

/// How often opening Settings may ask Slack whether the install's token still works.
const TOKEN_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// How long opening Settings waits for the token check before it answers.
const TOKEN_CHECK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Asks Slack (`auth.test`) whether the install's token still works, at most once per
/// `TOKEN_CHECK_INTERVAL` per organization in this process. Returns the running check, if one
/// started, so Settings can wait for it up to `TOKEN_CHECK_WAIT`.
fn check_token_soon(
    state: &AppState,
    org: Uuid,
    provider: Provider,
) -> Option<tokio::task::JoinHandle<()>> {
    static LAST: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<Uuid, std::time::Instant>>,
    > = std::sync::LazyLock::new(Default::default);
    if !matches!(provider, Provider::Slack) {
        return None;
    }
    {
        let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = std::time::Instant::now();
        if last
            .get(&org)
            .is_some_and(|at| now.duration_since(*at) < TOKEN_CHECK_INTERVAL)
        {
            return None;
        }
        last.insert(org, now);
    }
    let state = state.clone();
    Some(tokio::spawn(async move {
        if let Err(error) = check_token(&state, org, provider).await {
            tracing::warn!(%org, %error, "could not check the chat install's token");
        }
    }))
}

/// How often the thread list sweep may ask Slack again about an install marked refused.
const REFUSED_RECHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// For an install marked refused, asks Slack (`auth.test`) again, at most once per
/// `REFUSED_RECHECK_INTERVAL` per install in this process, and clears the mark when the token
/// works. The thread list sweep calls it for installs with a routing channel, and opening
/// Settings calls it between full token checks. An install that is not marked costs one indexed read.
pub(crate) async fn recheck_refused_token(state: &AppState, install: &super::Install) {
    static LAST: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<Uuid, std::time::Instant>>,
    > = std::sync::LazyLock::new(Default::default);
    let refused = sqlx::query_scalar::<_, bool>(
        "SELECT token_refused_at IS NOT NULL FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install.id)
    .fetch_optional(&state.pool)
    .await;
    if !matches!(refused, Ok(Some(true))) {
        return;
    }
    {
        let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = std::time::Instant::now();
        if last
            .get(&install.id)
            .is_some_and(|at| now.duration_since(*at) < REFUSED_RECHECK_INTERVAL)
        {
            return;
        }
        last.insert(install.id, now);
    }
    // A transport failure or another refusal changes nothing.
    if let Ok(response) =
        super::slack::api::request(&install.token, "auth.test", json!({})).await
        && response["ok"] == json!(true)
    {
        note_token_works(&state.pool, install.id).await;
    }
}

async fn active_install(
    state: &AppState,
    org: Uuid,
    provider: Provider,
) -> AppResult<Option<super::Install>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    match id {
        Some(id) => super::install(state, id).await,
        None => Ok(None),
    }
}

async fn check_token(state: &AppState, org: Uuid, provider: Provider) -> AppResult<()> {
    let Some(install) = active_install(state, org, provider).await? else {
        return Ok(());
    };
    // A transport failure says nothing about the token, so it changes nothing.
    let response = super::slack::api::request(&install.token, "auth.test", json!({})).await?;
    let code = response["error"].as_str().unwrap_or_default();
    if response["ok"] == json!(true) {
        set_token_refused(&state.pool, install.id, false).await
    } else if REFUSED_TOKEN_CODES.contains(&code) {
        set_token_refused(&state.pool, install.id, true).await
    } else {
        Ok(())
    }
}

/// Only an app Hamster made (`app_id` present) can be updated by Hamster.
fn update_available(app_id: Option<&str>, app_version: i64, manifest_version: i64) -> bool {
    app_id.is_some() && app_version < manifest_version
}

pub(super) async fn view(state: &AppState, org: Uuid, provider: Provider) -> AppResult<Value> {
    let origin = super::public_origin(state);
    let url = request_url(&origin, provider, org);
    let row = sqlx::query(
        "SELECT i.app_id,i.app_version,i.workspace_id,i.workspace_name,i.app_user_id,i.project_id,i.verified_at,i.created_at,i.token_refused_at IS NOT NULL AS token_refused,(SELECT count(*) FROM chat_links l WHERE l.install_id=i.id AND l.revoked_at IS NULL) AS linked FROM chat_installs i WHERE i.org_id=$1 AND i.provider=$2 AND i.revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    let install = row.map(|r| {
        let app_id = r.get::<Option<String>, _>("app_id");
        let app_version = r.get::<Option<i64>, _>("app_version").unwrap_or(0);
        let manifest_version = provider.app_version();
        let update_available = update_available(app_id.as_deref(), app_version, manifest_version);
        let update_notes = if update_available && matches!(provider, Provider::Slack) {
            super::slack::update_notes(app_version, manifest_version)
        } else {
            Vec::new()
        };
        json!({
            "reinstallUrl": provider.reinstall_url(app_id.as_deref()),
            "verifyUrl": app_id.as_deref().zip(r.get::<Option<String>, _>("workspace_id")).and_then(|(app, workspace)| provider.verify_url(&workspace, app)),
            // Only an app Hamster made can be updated by Hamster.
            "updateAvailable": update_available,
            "appVersion": app_version,
            "manifestVersion": manifest_version,
            "updateNotes": update_notes,
            "workspaceId": r.get::<Option<String>, _>("workspace_id"),
            "workspaceName": r.get::<Option<String>, _>("workspace_name"),
            "linkedPeople": r.get::<i64, _>("linked"),
            // Slack refuses the bot token; only Replace credentials or a reconnect fixes it.
            "tokenRefused": r.get::<bool, _>("token_refused"),
            "appUserId": r.get::<Option<String>, _>("app_user_id"),
            "projectId": r.get::<Option<Uuid>, _>("project_id"),
            "directMessages": true,
            "verifiedAt": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("verified_at"),
            "connectedAt": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
        })
    });
    Ok(json!({
        "provider": provider.as_str(),
        "available": secret_store::available(),
        "requestUrl": url,
        "setup": provider.setup(&super::AppAddress::of(state, provider, org)),
        "install": install,
        "pending": super::app::pending(state, org, provider).await?,
        // The organization's quiet time between unprompted posts (`ambient::settings`).
        "cooldownMinutes": super::ambient::settings::cooldown_minutes(&state.pool, org).await?,
    }))
}

/// Metadata of an existing Hamster-made app that Replace credentials preserves when the new
/// credentials belong to the same workspace and bot user.
struct PreservedApp {
    install: Uuid,
    app_id: String,
    app_version: i64,
    client_id: Option<String>,
    client_reference: Option<String>,
}

async fn find_preserved_app(
    pool: &sqlx::PgPool,
    org: Uuid,
    provider: Provider,
    connected: &Connected,
) -> AppResult<Option<PreservedApp>> {
    let row = sqlx::query(
        "SELECT id, app_id, COALESCE(app_version, 0) AS app_version, client_id, client_reference \
         FROM chat_installs \
         WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL \
           AND workspace_id=$3 AND app_user_id=$4 AND app_id IS NOT NULL \
         LIMIT 1",
    )
    .bind(org)
    .bind(provider.as_str())
    .bind(&connected.workspace_id)
    .bind(&connected.app_user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| PreservedApp {
        install: r.get("id"),
        app_id: r.get("app_id"),
        app_version: r.get("app_version"),
        client_id: r.get("client_id"),
        client_reference: r.get("client_reference"),
    }))
}

/// Takes the pasted credentials, proves them with the provider, then stores them. A replaced
/// install for the same workspace keeps its project, links and open asks; when the bot user also
/// matches a Hamster-made app, it keeps its app id, manifest version and client credentials too.
async fn connect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<Value>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let credentials = provider.credentials(&input)?;
    if !secret_store::available() {
        return Err(AppError::Unavailable(format!(
            "Credential storage is not set up on this instance, so the {} app cannot be saved.",
            provider.label()
        )));
    }
    let connected = provider.check(&credentials).await?;
    let preserved = find_preserved_app(&state.pool, org, provider, &connected).await?;
    let install = Uuid::new_v4();
    let token_ref = secret_store::store(install, Uuid::new_v4(), &credentials.token).await?;
    let verification_ref = match &credentials.verification {
        Some(secret) => Some(secret_store::store(install, Uuid::new_v4(), secret).await?),
        None => None,
    };
    let copied_client_ref = match preserved
        .as_ref()
        .and_then(|p| p.client_reference.as_deref().map(|r| (p.install, r)))
    {
        Some((old_install, old_ref)) => match secret_store::read(old_install, old_ref).await {
            Ok(secret) => Some(secret_store::store(install, Uuid::new_v4(), &secret).await?),
            Err(error) => {
                tracing::warn!(%org, %old_install, %error, "could not copy chat app client secret while replacing credentials");
                None
            }
        },
        None => None,
    };
    let stored: Secrets = vec![(
        install,
        std::iter::once(token_ref.clone())
            .chain(verification_ref.clone())
            .chain(copied_client_ref.clone())
            .collect(),
    )];
    let saved = async {
        let mut tx = state.pool.begin().await?;
        // An app Hamster made that still waits to be allowed must not replace this one later.
        let mut replaced = super::app::drop_pending(&mut tx, org, provider).await?;
        replaced.extend(
            swap(
                &mut tx,
                Swap {
                    org,
                    provider,
                    install,
                    token_ref,
                    verification_ref,
                    connected: &connected,
                    app: preserved.as_ref().map(|p| MadeApp {
                        id: &p.app_id,
                        version: p.app_version,
                        client_id: p.client_id.as_deref(),
                        client_ref: copied_client_ref.as_deref(),
                    }),
                    project: None,
                },
            )
            .await?,
        );
        tx.commit().await?;
        AppResult::Ok(replaced)
    }
    .await;
    match saved {
        Ok(replaced) => {
            super::slack::invalidate_install_caches(install);
            revoke_secrets(replaced).await;
        }
        Err(error) => {
            revoke_secrets(stored).await;
            return Err(error);
        }
    }
    view(&state, org, provider).await.map(Json)
}

/// Secret references by their owner (an install's id), to revoke after a commit.
pub(super) type Secrets = Vec<(Uuid, Vec<String>)>;

/// An app Hamster made in the provider (`app`), as the install keeps it for later updates.
pub(super) struct MadeApp<'a> {
    pub id: &'a str,
    /// The manifest version the app was made or last updated with.
    pub version: i64,
    pub client_id: Option<&'a str>,
    /// The client secret, kept to ask the workspace again when an update adds permissions.
    pub client_ref: Option<&'a str>,
}

/// A new active install, as `swap` saves it.
pub(super) struct Swap<'a> {
    pub org: Uuid,
    pub provider: Provider,
    pub install: Uuid,
    pub token_ref: String,
    pub verification_ref: Option<String>,
    pub connected: &'a Connected,
    pub app: Option<MadeApp<'a>>,
    /// The default project for asks that name none (a default, not an access limit; see
    /// `project_routing`). `None` keeps the replaced install's project, else takes the
    /// organization's first active project by name, the first one the connecting admin sees.
    pub project: Option<Uuid>,
}

/// Saves a new active install in place of the old one. A replaced install for the same
/// workspace keeps its project, links, open asks and prompt cards; another workspace's links
/// end. Returns the replaced installs, whose secrets the caller revokes after commit.
pub(super) async fn swap(tx: &mut sqlx::PgConnection, new: Swap<'_>) -> AppResult<Secrets> {
    let Swap {
        org,
        provider,
        install,
        token_ref,
        verification_ref,
        connected,
        app,
        project,
    } = new;
    let replaced: Secrets = sqlx::query_as(
        "UPDATE chat_installs SET revoked_at=now(), updated_at=now() WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL RETURNING id,array_remove(ARRAY[token_reference,verification_reference,client_reference],NULL)",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_all(&mut *tx)
    .await?;
    let earlier: Vec<Uuid> = replaced.iter().map(|(id, _)| *id).collect();
    sqlx::query(
        "INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,verification_reference,token_reference,app_id,project_id,app_version,client_id,client_reference,update_notified_version) SELECT $1,$2,$3,$4,NULLIF($9,''),$5,$6,$7,$10,COALESCE($11,(SELECT project_id FROM chat_installs WHERE id=ANY($8) LIMIT 1),(SELECT id FROM projects WHERE org_id=$2 AND archived_at IS NULL ORDER BY name,id LIMIT 1)),$12,$13,$14,$15",
    )
    .bind(install)
    .bind(org)
    .bind(provider.as_str())
    .bind(&connected.workspace_id)
    .bind(&connected.app_user_id)
    .bind(&verification_ref)
    .bind(&token_ref)
    .bind(&earlier)
    .bind(&connected.workspace_name)
    .bind(app.as_ref().map(|a| a.id))
    .bind(project)
    .bind(app.as_ref().map(|a| a.version))
    .bind(app.as_ref().and_then(|a| a.client_id))
    .bind(app.as_ref().and_then(|a| a.client_ref))
    .bind(app.as_ref().map(|a| a.version).unwrap_or(0))
    .execute(&mut *tx)
    .await?;
    // A same-workspace app update keeps the thread list and the alignment channel. Another
    // workspace starts without them.
    sqlx::query(
        "UPDATE chat_installs AS fresh SET thread_list_channel=kept.thread_list_channel, thread_list_connection=kept.thread_list_connection, alignment_channel=kept.alignment_channel, updated_at=now() FROM chat_installs AS kept WHERE fresh.id=$1 AND kept.id=ANY($2) AND kept.workspace_id=$3",
    )
    .bind(install)
    .bind(&earlier)
    .bind(&connected.workspace_id)
    .execute(&mut *tx)
    .await?;
    // Channel intros already posted in this workspace stay posted, also after a disconnect and a
    // reconnect, so choosing the channel again does not post its intro again. A channel chosen
    // before intros were recorded counts as posted.
    sqlx::query(
        "WITH earlier AS (SELECT * FROM chat_installs WHERE org_id=$2 AND provider=$3 AND workspace_id=$4 AND id<>$1), \
         posted(e) AS ( \
           SELECT unnest(channel_intros) FROM earlier \
           UNION SELECT 'alignment:' || alignment_channel FROM earlier WHERE alignment_channel IS NOT NULL \
           UNION SELECT 'list:' || thread_list_channel FROM earlier WHERE thread_list_channel IS NOT NULL \
           UNION SELECT 'alignment:' || channel_id FROM slack_alignment_project_channels WHERE install_id IN (SELECT id FROM earlier) AND channel_id IS NOT NULL \
           UNION SELECT 'list:' || channel_id FROM slack_thread_list_project_channels WHERE install_id IN (SELECT id FROM earlier) AND channel_id IS NOT NULL) \
         UPDATE chat_installs SET channel_intros=(SELECT array_agg(e ORDER BY e) FROM posted) WHERE id=$1",
    )
    .bind(install)
    .bind(org)
    .bind(provider.as_str())
    .bind(&connected.workspace_id)
    .execute(&mut *tx)
    .await?;
    // The same app's open update DMs move too, so applying the update can still edit them.
    sqlx::query(
        "WITH moved AS (UPDATE chat_installs o SET update_notice_messages=NULL FROM chat_installs k WHERE k.id=o.id AND o.id=ANY($2) AND o.workspace_id=$3 AND k.update_notice_messages IS NOT NULL RETURNING k.update_notice_messages) \
         UPDATE chat_installs SET update_notice_messages=COALESCE(update_notice_messages,'[]'::jsonb) || (SELECT jsonb_agg(e) FROM (SELECT jsonb_array_elements(update_notice_messages) e FROM moved) x) WHERE id=$1 AND EXISTS (SELECT 1 FROM moved)",
    )
    .bind(install)
    .bind(&earlier)
    .bind(&connected.workspace_id)
    .execute(&mut *tx)
    .await?;
    // The same app's people, threads, open questions and cards, channel settings, notices, thread
    // list and decision history move to the new install (an app update re-consents into one), so
    // a button on a card posted before the update still answers it; another workspace's do not.
    for table in [
        "chat_links",
        "chat_asks",
        "chat_prompts",
        "chat_link_offers",
        "chat_channels",
        "chat_channel_notices",
        "chat_mutes",
        "chat_ambient_messages",
        "chat_decisions",
        "chat_intros",
        "slack_thread_list_rows",
        "slack_thread_list_events",
        "slack_thread_list_project_channels",
        "slack_alignment_project_channels",
    ] {
        sqlx::query(&format!(
            "UPDATE {table} SET install_id=$1 WHERE install_id IN (SELECT id FROM chat_installs WHERE id=ANY($2) AND workspace_id=$3)"
        ))
        .bind(install)
        .bind(&earlier)
        .bind(&connected.workspace_id)
        .execute(&mut *tx)
        .await?;
    }
    let ended = end_links(&mut *tx, &earlier).await?;
    tracing::info!(%org, %install, provider = provider.as_str(), workspace = %connected.workspace_id, ended, "chat app connected");
    Ok(replaced)
}

/// Removing the app ends everything it allowed: its links, the members' connections made by
/// linking, and its stored credentials.
async fn disconnect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<StatusCode> {
    let provider = admin(&state, &user, org, &provider).await?;
    let mut tx = state.pool.begin().await?;
    let removed: Secrets = sqlx::query_as(
        "UPDATE chat_installs SET revoked_at=now(), updated_at=now() WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL RETURNING id,array_remove(ARRAY[token_reference,verification_reference,client_reference],NULL)",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<Uuid> = removed.iter().map(|(id, _)| *id).collect();
    let ended = end_links(&mut tx, &ids).await?;
    // A pending consent ends too, so the app cannot come back after it is removed.
    let pending = super::app::drop_pending(&mut tx, org, provider).await?;
    tx.commit().await?;
    revoke_secrets(removed).await;
    revoke_secrets(pending).await;
    tracing::info!(%org, provider = provider.as_str(), ended, "chat app disconnected");
    Ok(StatusCode::NO_CONTENT)
}

/// Ends links and their connections. Both callers log the number of links ended.
async fn end_links(tx: &mut sqlx::PgConnection, installs: &[Uuid]) -> AppResult<u64> {
    let changed: Vec<Uuid> = sqlx::query_scalar(
        "WITH ended AS (UPDATE chat_links SET revoked_at=now() WHERE install_id=ANY($1) AND revoked_at IS NULL RETURNING connection_id,install_id),
         disconnected AS (UPDATE agent_connections SET revoked_at=now() WHERE id IN (SELECT connection_id FROM ended) AND revoked_at IS NULL)
         SELECT install_id FROM ended")
        .bind(installs).fetch_all(&mut *tx).await?;
    super::link::audience_changed(tx, &changed).await?;
    Ok(changed.len() as u64)
}

/// A replaced or removed install's secrets are deleted; a failure leaves an unused secret, logged.
pub(super) async fn revoke_secrets(installs: Secrets) {
    for (install, references) in installs {
        super::slack::invalidate_install_caches(install);
        for reference in references {
            if let Err(error) = secret_store::revoke(install, &reference).await {
                tracing::warn!(%install, %error, "could not delete a replaced chat app secret");
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectChoice {
    project_id: Uuid,
}

/// The project asks from this provider run in. Each linked member must also be able to read
/// it; a member who cannot is told so on their next message.
async fn choose_project(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<ProjectChoice>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let updated: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "UPDATE chat_installs i SET project_id=p.id, updated_at=now() FROM projects p WHERE i.org_id=$1 AND i.provider=$2 AND i.revoked_at IS NULL AND p.id=$3 AND p.org_id=$1 AND p.archived_at IS NULL RETURNING i.id, i.thread_list_channel",
    )
    .bind(org)
    .bind(provider.as_str())
    .bind(input.project_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some((install_id, thread_list_channel)) = updated else {
        return Err(AppError::Invalid(format!(
            "Connect a {} app first, then choose an active project of this organization.",
            provider.label()
        )));
    };
    if thread_list_channel.is_some()
        || super::thread_list::has_any_list_channel(&state.pool, install_id).await?
    {
        super::thread_list::ensure_list_feed(
            &state,
            install_id,
            user.user_id,
            Some(input.project_id),
        )
        .await?;
    }
    view(&state, org, provider).await.map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::thread_list::{self, ParentPlace};
    use crate::chat::{Connected, Provider};

    struct Listed {
        org: Uuid,
        install: Uuid,
        connection: Uuid,
        resource: Uuid,
    }

    async fn listed(pool: &sqlx::PgPool, workspace: &str) -> anyhow::Result<Listed> {
        let (org, install, actor, project, connection, resource) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Chat test',$2)")
            .bind(org)
            .bind(format!("chat-{org}"))
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ada')")
            .bind(actor)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'P',$3)")
            .bind(project)
            .bind(org)
            .bind(format!("p-{project}"))
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'slack-thread-list','Slack two-way sync',now()+interval '1 day')")
            .bind(connection)
            .bind(actor)
            .bind(org)
            .bind(project)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,thread_list_channel,thread_list_connection) VALUES($1,$2,'slack',$3,'UBOT','token-ref',1,'C9',$4)")
            .bind(install)
            .bind(org)
            .bind(workspace)
            .bind(connection)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO slack_thread_list_rows(install_id,resource_id,channel_id,parent_ts,parent_body_hash) VALUES($1,$2,'C9','1.1','h1')")
            .bind(install)
            .bind(resource)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO slack_thread_list_events(install_id,resource_id,event_key) VALUES($1,$2,'e1')")
            .bind(install)
            .bind(resource)
            .execute(pool)
            .await?;
        Ok(Listed {
            org,
            install,
            connection,
            resource,
        })
    }

    async fn swap_workspace(
        pool: &sqlx::PgPool,
        org: Uuid,
        workspace: &str,
    ) -> anyhow::Result<Uuid> {
        let install = Uuid::new_v4();
        let connected = Connected {
            workspace_id: workspace.into(),
            workspace_name: "Acme".into(),
            app_user_id: "UBOT".into(),
        };
        let mut tx = pool.begin().await?;
        super::swap(
            &mut tx,
            Swap {
                org,
                provider: Provider::Slack,
                install,
                token_ref: "new-token".into(),
                verification_ref: None,
                connected: &connected,
                app: None,
                project: None,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(install)
    }

    async fn held(
        pool: &sqlx::PgPool,
        install: Uuid,
    ) -> anyhow::Result<(Option<String>, Option<Uuid>, i64, i64)> {
        let row: (Option<String>, Option<Uuid>) = sqlx::query_as(
            "SELECT thread_list_channel, thread_list_connection FROM chat_installs WHERE id=$1",
        )
        .bind(install)
        .fetch_one(pool)
        .await?;
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM slack_thread_list_rows WHERE install_id=$1")
                .bind(install)
                .fetch_one(pool)
                .await?;
        let events: i64 =
            sqlx::query_scalar("SELECT count(*) FROM slack_thread_list_events WHERE install_id=$1")
                .bind(install)
                .fetch_one(pool)
                .await?;
        Ok((row.0, row.1, rows, events))
    }

    #[test]
    fn manual_install_never_reports_update_available() {
        assert!(!update_available(None, 0, 8));
        assert!(!update_available(None, 7, 8));
        assert!(update_available(Some("A1"), 7, 8));
        assert!(!update_available(Some("A1"), 8, 8));
    }

    #[test]
    fn reinstall_links_only_a_plain_slack_app_id() {
        use crate::chat::slack::reinstall_url;
        assert_eq!(
            reinstall_url(Some("A0CTQCFUN5R")),
            "https://api.slack.com/apps/A0CTQCFUN5R/install-on-team"
        );
        assert_eq!(reinstall_url(None), "https://api.slack.com/apps");
        assert_eq!(reinstall_url(Some("A1/../x")), "https://api.slack.com/apps");
    }

    #[test]
    fn only_refusals_of_the_token_itself_mark_it_refused() {
        for code in ["invalid_auth", "account_inactive", "token_revoked", "not_authed"] {
            let error = AppError::Unavailable(format!("Slack refused conversations.list ({code})."));
            assert!(token_refused(&error), "{code}");
        }
        for code in ["missing_scope", "channel_not_found", "ratelimited"] {
            let error = AppError::Unavailable(format!("Slack refused conversations.list ({code})."));
            assert!(!token_refused(&error), "{code}");
        }
        let unreachable =
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into());
        assert!(!token_refused(&unreachable));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_refused_token_shows_until_cleared_or_replaced() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_setup_token_refused", |pool| async move {
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let member = crate::system_mcp::events::tests::member(&state, "Ada").await?;
            let old = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference) VALUES($1,$2,'slack','T1','UBOT','token-ref')")
                .bind(old)
                .bind(member.org_id)
                .execute(&pool)
                .await?;
            let refused = |v: Value| v["install"]["tokenRefused"].clone();
            assert_eq!(refused(view(&state, member.org_id, Provider::Slack).await?), false);

            // A transient failure marks nothing; a refused token does.
            let busy = AppError::Unavailable("Slack refused conversations.list (ratelimited).".into());
            note_refused_token(&pool, old, &busy).await;
            assert_eq!(refused(view(&state, member.org_id, Provider::Slack).await?), false);
            let dead = AppError::Unavailable("Slack refused conversations.list (invalid_auth).".into());
            note_refused_token(&pool, old, &dead).await;
            assert_eq!(refused(view(&state, member.org_id, Provider::Slack).await?), true);
            // Marking again keeps the first time.
            let first: Option<chrono::DateTime<chrono::Utc>> =
                sqlx::query_scalar("SELECT token_refused_at FROM chat_installs WHERE id=$1").bind(old).fetch_one(&pool).await?;
            note_refused_token(&pool, old, &dead).await;
            let again: Option<chrono::DateTime<chrono::Utc>> =
                sqlx::query_scalar("SELECT token_refused_at FROM chat_installs WHERE id=$1").bind(old).fetch_one(&pool).await?;
            assert_eq!(first, again);

            // A successful auth.test clears it.
            set_token_refused(&pool, old, false).await?;
            assert_eq!(refused(view(&state, member.org_id, Provider::Slack).await?), false);

            // Any later Slack call that works with the same token clears it too.
            note_refused_token(&pool, old, &dead).await;
            assert_eq!(refused(view(&state, member.org_id, Provider::Slack).await?), true);
            note_token_works(&pool, old).await;
            assert_eq!(refused(view(&state, member.org_id, Provider::Slack).await?), false);
            // The warning links to where Slack issues a new token; a hand-made app gets the list.
            assert_eq!(
                view(&state, member.org_id, Provider::Slack).await?["install"]["reinstallUrl"],
                "https://api.slack.com/apps"
            );

            // Replace credentials makes a new install row, which starts clear.
            note_refused_token(&pool, old, &dead).await;
            let connected = Connected {
                workspace_id: "T1".into(),
                workspace_name: "Acme".into(),
                app_user_id: "UBOT".into(),
            };
            let mut tx = pool.begin().await?;
            super::swap(
                &mut tx,
                Swap {
                    org: member.org_id,
                    provider: Provider::Slack,
                    install: Uuid::new_v4(),
                    token_ref: "new-token".into(),
                    verification_ref: None,
                    connected: &connected,
                    app: None,
                    project: None,
                },
            )
            .await?;
            tx.commit().await?;
            assert_eq!(refused(view(&state, member.org_id, Provider::Slack).await?), false);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_manual_install_and_replace_credentials_update_availability()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_setup_update_available", |pool| async move {
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let member = crate::system_mcp::events::tests::member(&state, "Ada").await?;

            // Manual install (`app_id` NULL, `app_version` NULL): updateAvailable must be false.
            let manual_id = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference) VALUES($1,$2,'slack','T1','UBOT','token-ref')")
                .bind(manual_id)
                .bind(member.org_id)
                .execute(&pool)
                .await?;
            let manual_view = view(&state, member.org_id, Provider::Slack).await?;
            assert_eq!(manual_view["install"]["updateAvailable"], false);
            assert_eq!(manual_view["install"]["updateNotes"], json!([]));

            // Replace with a Hamster-made app at version 5 (below manifest version): updateAvailable is true.
            let made_id = Uuid::new_v4();
            let connected = Connected {
                workspace_id: "T1".into(),
                workspace_name: "Acme".into(),
                app_user_id: "UBOT".into(),
            };
            let mut tx = pool.begin().await?;
            super::swap(
                &mut tx,
                Swap {
                    org: member.org_id,
                    provider: Provider::Slack,
                    install: made_id,
                    token_ref: "made-token".into(),
                    verification_ref: None,
                    connected: &connected,
                    app: Some(MadeApp {
                        id: "A123",
                        version: 5,
                        client_id: Some("C123"),
                        client_ref: Some("client-ref-1"),
                    }),
                    project: Some(member.project_id),
                },
            )
            .await?;
            tx.commit().await?;
            let made_view = view(&state, member.org_id, Provider::Slack).await?;
            assert_eq!(made_view["install"]["updateAvailable"], true);
            assert_eq!(made_view["install"]["appVersion"], 5);

            // Different bot user or different workspace does NOT preserve the Hamster-made app.
            let other_bot = Connected {
                workspace_id: "T1".into(),
                workspace_name: "Acme".into(),
                app_user_id: "UOTHER".into(),
            };
            assert!(find_preserved_app(&pool, member.org_id, Provider::Slack, &other_bot).await?.is_none());
            let other_ws = Connected {
                workspace_id: "T2".into(),
                workspace_name: "Other".into(),
                app_user_id: "UBOT".into(),
            };
            assert!(find_preserved_app(&pool, member.org_id, Provider::Slack, &other_ws).await?.is_none());

            // Same workspace + same bot user preserves app_id, app_version, client_id, client_reference.
            let preserved = find_preserved_app(&pool, member.org_id, Provider::Slack, &connected)
                .await?
                .expect("same workspace and bot should preserve Hamster-made app");
            assert_eq!(preserved.app_id, "A123");
            assert_eq!(preserved.app_version, 5);
            assert_eq!(preserved.client_id.as_deref(), Some("C123"));
            assert_eq!(preserved.client_reference.as_deref(), Some("client-ref-1"));

            let replaced_id = Uuid::new_v4();
            let mut tx = pool.begin().await?;
            super::swap(
                &mut tx,
                Swap {
                    org: member.org_id,
                    provider: Provider::Slack,
                    install: replaced_id,
                    token_ref: "rotated-token".into(),
                    verification_ref: None,
                    connected: &connected,
                    app: Some(MadeApp {
                        id: &preserved.app_id,
                        version: preserved.app_version,
                        client_id: preserved.client_id.as_deref(),
                        client_ref: Some("copied-client-ref"),
                    }),
                    project: None,
                },
            )
            .await?;
            tx.commit().await?;

            let row: (Option<String>, Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
                "SELECT app_id, app_version, client_id, client_reference FROM chat_installs WHERE id=$1",
            )
            .bind(replaced_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(
                row,
                (
                    Some("A123".into()),
                    Some(5),
                    Some("C123".into()),
                    Some("copied-client-ref".into()),
                )
            );
            let after_view = view(&state, member.org_id, Provider::Slack).await?;
            assert_eq!(after_view["install"]["updateAvailable"], true);
            assert_eq!(after_view["install"]["appVersion"], 5);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_same_workspace_app_update_keeps_the_thread_list() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_swap_thread_list", |pool| async move {
            let same = listed(&pool, "T1").await?;
            let fresh = swap_workspace(&pool, same.org, "T1").await?;
            assert_eq!(
                held(&pool, fresh).await?,
                (Some("C9".into()), Some(same.connection), 1, 1)
            );
            assert_eq!(held(&pool, same.install).await?.2, 0);
            assert_eq!(held(&pool, same.install).await?.3, 0);
            assert_eq!(
                thread_list::resource_for_parent(&pool, fresh, "C9", "1.1").await?,
                Some(ParentPlace::Current(same.resource))
            );
            let revoked: bool =
                sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM chat_installs WHERE id=$1")
                    .bind(same.install)
                    .fetch_one(&pool)
                    .await?;
            assert!(revoked);

            let other = listed(&pool, "T-other").await?;
            let elsewhere = swap_workspace(&pool, other.org, "T-new").await?;
            assert_eq!(held(&pool, elsewhere).await?, (None, None, 0, 0));
            assert_eq!(
                held(&pool, other.install).await?,
                (Some("C9".into()), Some(other.connection), 1, 1)
            );
            assert_eq!(
                thread_list::resource_for_parent(&pool, elsewhere, "C9", "1.1").await?,
                None
            );
            assert_eq!(
                thread_list::resource_for_parent(&pool, other.install, "C9", "1.1").await?,
                Some(ParentPlace::Current(other.resource))
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_same_workspace_app_update_keeps_open_question_cards() -> anyhow::Result<()>
    {
        studio_db::test_util::isolated("chat_swap_prompts", |pool| async move {
            let card = |install: Uuid| {
                sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,conversation_id,message_ts,kind,target_id,request_id,detail) VALUES($1,$2,'U1','D1','1.1','discovery_input',$3,'q1','{\"inThread\":true,\"cardTs\":\"1.2\"}')")
                    .bind(Uuid::new_v4())
                    .bind(install)
                    .bind(Uuid::new_v4())
            };
            let installed_on = |pool: sqlx::PgPool| async move {
                sqlx::query_scalar::<_, Uuid>("SELECT install_id FROM chat_prompts")
                    .fetch_all(&pool)
                    .await
            };
            let same = listed(&pool, "T1").await?;
            card(same.install).execute(&pool).await?;
            let fresh = swap_workspace(&pool, same.org, "T1").await?;
            assert_eq!(installed_on(pool.clone()).await?, vec![fresh]);

            sqlx::query("DELETE FROM chat_prompts").execute(&pool).await?;
            let other = listed(&pool, "T-other").await?;
            card(other.install).execute(&pool).await?;
            swap_workspace(&pool, other.org, "T-new").await?;
            assert_eq!(installed_on(pool.clone()).await?, vec![other.install]);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_channel_intros_post_once_per_workspace_channel() -> anyhow::Result<()> {
        use crate::chat::alignment::ALIGNMENT_INTRO;
        use thread_list::{LIST_INTRO, claim_channel_intro};
        studio_db::test_util::isolated("chat_swap_channel_intros", |pool| async move {
            let same = listed(&pool, "T1").await?;
            sqlx::query("UPDATE chat_installs SET alignment_channel='C7' WHERE id=$1")
                .bind(same.install)
                .execute(&pool)
                .await?;
            let project: Uuid =
                sqlx::query_scalar("SELECT id FROM projects WHERE org_id=$1")
                    .bind(same.org)
                    .fetch_one(&pool)
                    .await?;
            sqlx::query("INSERT INTO slack_alignment_project_channels(install_id,project_id,channel_id) VALUES($1,$2,'C8')")
                .bind(same.install)
                .bind(project)
                .execute(&pool)
                .await?;

            // The first choice of each channel posts; choosing it again does not.
            assert!(claim_channel_intro(&pool, same.install, ALIGNMENT_INTRO, "C7").await?);
            assert!(!claim_channel_intro(&pool, same.install, ALIGNMENT_INTRO, "C7").await?);
            // The two intros are separate: the alignment intro still posts in the sync channel.
            assert!(claim_channel_intro(&pool, same.install, ALIGNMENT_INTRO, "C9").await?);
            // The sync channel C9 and the override C8 were chosen with no recorded intro, as
            // before intros were recorded: the update below counts them as posted.

            // An app update keeps the alignment channel, its overrides and the posted intros.
            let updated = swap_workspace(&pool, same.org, "T1").await?;
            let kept: Option<String> =
                sqlx::query_scalar("SELECT alignment_channel FROM chat_installs WHERE id=$1")
                    .bind(updated)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(kept.as_deref(), Some("C7"));
            let overrides: Vec<String> = sqlx::query_scalar(
                "SELECT channel_id FROM slack_alignment_project_channels WHERE install_id=$1",
            )
            .bind(updated)
            .fetch_all(&pool)
            .await?;
            assert_eq!(overrides, vec!["C8".to_string()]);
            assert!(!claim_channel_intro(&pool, updated, ALIGNMENT_INTRO, "C7").await?);
            assert!(!claim_channel_intro(&pool, updated, LIST_INTRO, "C9").await?);
            assert!(!claim_channel_intro(&pool, updated, ALIGNMENT_INTRO, "C8").await?);
            // A new channel still posts its intro once.
            assert!(claim_channel_intro(&pool, updated, ALIGNMENT_INTRO, "C5").await?);
            assert!(!claim_channel_intro(&pool, updated, ALIGNMENT_INTRO, "C5").await?);

            // A disconnect and a reconnect to the same workspace keep the posted intros.
            sqlx::query("UPDATE chat_installs SET revoked_at=now() WHERE id=$1")
                .bind(updated)
                .execute(&pool)
                .await?;
            let reconnected = swap_workspace(&pool, same.org, "T1").await?;
            for (kind, channel) in [
                (ALIGNMENT_INTRO, "C5"),
                (ALIGNMENT_INTRO, "C7"),
                (ALIGNMENT_INTRO, "C8"),
                (ALIGNMENT_INTRO, "C9"),
                (LIST_INTRO, "C9"),
            ] {
                assert!(!claim_channel_intro(&pool, reconnected, kind, channel).await?);
            }

            // A replaced install cannot claim an intro any more.
            assert!(!claim_channel_intro(&pool, same.install, ALIGNMENT_INTRO, "C6").await?);
            // Another organization on the same workspace keeps its own intros.
            let other_org = listed(&pool, "T1").await?;
            assert!(claim_channel_intro(&pool, other_org.install, ALIGNMENT_INTRO, "C7").await?);

            // Another workspace starts with no posted intros.
            let moved = swap_workspace(&pool, same.org, "T-new").await?;
            assert!(claim_channel_intro(&pool, moved, ALIGNMENT_INTRO, "C7").await?);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_choose_project_starts_thread_list_feed_when_channel_was_saved_first()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_choose_project_feed", |pool| async move {
            let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
            let owner = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Owner',$2)")
                .bind(owner)
                .bind(format!("{owner}@example.test"))
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            let mut projects = Vec::new();
            for slug in ["p1", "p2"] {
                let project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                    .bind(project)
                    .bind(org)
                    .bind(slug)
                    .bind(format!("{slug}-{project}"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                    .bind(project)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                projects.push(project);
            }
            let install_id = Uuid::new_v4();
            // Channel saved while project_id is still NULL -> no thread_list_connection yet.
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT','token-ref',8,NULL,'C9')")
                .bind(install_id)
                .bind(org)
                .execute(&pool)
                .await?;

            let user = CurrentUser {
                user_id: owner,
                session_id: Uuid::new_v4(),
            };
            let _ = choose_project(
                State(state.clone()),
                user,
                Path((org, "slack".into())),
                Json(ProjectChoice {
                    project_id: projects[0],
                }),
            )
            .await?;

            let conn1: Option<Uuid> = sqlx::query_scalar(
                "SELECT thread_list_connection FROM chat_installs WHERE id=$1",
            )
            .bind(install_id)
            .fetch_one(&pool)
            .await?;
            let conn1 = conn1.expect("choose_project should create thread_list_connection");
            let conn1_project: Uuid =
                sqlx::query_scalar("SELECT project_id FROM agent_connections WHERE id=$1")
                    .bind(conn1)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(conn1_project, projects[0]);
            let subs1: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat-thread-list'",
            )
            .bind(conn1)
            .fetch_one(&pool)
            .await?;
            assert_eq!(subs1, 2);

            // Switching to a second project replaces the feed connection with one for project 2.
            let _ = choose_project(
                State(state.clone()),
                user,
                Path((org, "slack".into())),
                Json(ProjectChoice {
                    project_id: projects[1],
                }),
            )
            .await?;
            let conn2: Uuid = sqlx::query_scalar(
                "SELECT thread_list_connection FROM chat_installs WHERE id=$1",
            )
            .bind(install_id)
            .fetch_one(&pool)
            .await?;
            assert_ne!(conn2, conn1);
            let conn2_project: Uuid =
                sqlx::query_scalar("SELECT project_id FROM agent_connections WHERE id=$1")
                    .bind(conn2)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(conn2_project, projects[1]);
            let subs2: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat-thread-list'",
            )
            .bind(conn2)
            .fetch_one(&pool)
            .await?;
            assert_eq!(subs2, 2);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_swap_defaults_the_project_without_a_picker() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_swap_default_project", |pool| async move {
            // `listed` makes project "P" and an install with no project.
            let first = listed(&pool, "T1").await?;
            let mut alpha = Uuid::nil();
            for (name, archived) in [("Alpha", false), ("Aardvark", true)] {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug,archived_at) VALUES($1,$2,$3,$4,CASE WHEN $5 THEN now() END)")
                    .bind(id)
                    .bind(first.org)
                    .bind(name)
                    .bind(format!("p-{id}"))
                    .bind(archived)
                    .execute(&pool)
                    .await?;
                if !archived {
                    alpha = id;
                }
            }
            let project_of = |install: Uuid| {
                sqlx::query_scalar::<_, Option<Uuid>>("SELECT project_id FROM chat_installs WHERE id=$1")
                    .bind(install)
                    .fetch_one(&pool)
            };
            // No choice and nothing to keep: the first active project by name.
            let second = swap_workspace(&pool, first.org, "T1").await?;
            assert_eq!(project_of(second).await?, Some(alpha));
            // A later default switch, as `choose_project` makes it.
            let p: Uuid = sqlx::query_scalar("SELECT id FROM projects WHERE org_id=$1 AND name='P'")
                .bind(first.org)
                .fetch_one(&pool)
                .await?;
            sqlx::query("UPDATE chat_installs SET project_id=$2 WHERE id=$1")
                .bind(second)
                .bind(p)
                .execute(&pool)
                .await?;
            // A reconnect keeps it instead of falling back to the first project.
            let third = swap_workspace(&pool, first.org, "T1").await?;
            assert_eq!(project_of(third).await?, Some(p));
            Ok(())
        })
        .await
    }
}

//! The incident hand-off a member turns on in Settings > Telemetry: Chief analyzes each new
//! Signals incident of the project as that member, through a connection Studio holds for
//! them (`CLIENT`), as the operator's `STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON` does for the
//! projects it names. It records each incident on its issue's thread. With Start work on, an
//! incident Chief suggests work for also starts work on that thread (`record_incident`); the
//! operator's projects never do.
use super::{private, worker};
use crate::{
    AppState, agent_access,
    auth::CurrentUser,
    error::{AppError, AppResult},
    integrations::clients::Clients,
};
use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const OPERATOR_SET: &str = "This installation's operator set the incident hand-off for this project, so it cannot be changed here.";
const NO_REPOSITORY: &str = "Select a repository in Source to start work automatically.";
const ALREADY_ON: &str = "The incident hand-off is already on for this project.";
/// What a member needs to turn the hand-off on.
pub(crate) const TURN_ON: [&str; 3] = ["manage_access", "create", "execute"];

const SIGNALS_READ: Duration = Duration::from_secs(3);

/// The connection Studio holds for the member a hand-off runs as: it lists and revokes in
/// Settings > Agents like any connection, and no client ever holds its token.
pub(crate) const CLIENT: &str = "incident-handoff";
const LABEL: &str = "Incident hand-off";

/// A connection lasts 30 days and never renews, so the worker replaces the hand-off's once it
/// has less than this left.
const RENEW_WITHIN: &str = "15 days";

/// How long this worker leaves a hand-off whose replacement connection could not be made
/// before it tries again. Nothing is written when `create_internal` refuses, so the
/// database's 5-minute wait in `renew` cannot see the attempt; this process remembers it.
const REFUSED_WAIT: Duration = Duration::from_secs(5 * 60);
static REFUSED: LazyLock<Mutex<HashMap<Uuid, Instant>>> = LazyLock::new(Default::default);

fn operator_set(project: Uuid) -> AppResult<Option<Uuid>> {
    Ok(worker::configured()
        .map_err(AppError::Internal)?
        .get(&project)
        .copied())
}

/// Whether the member is active and may still run the hand-off: read the project, create its
/// threads and run its agents. A hand-off connection is only made or replaced then. A failed
/// read is an error, never a refusal.
pub(crate) async fn may_run(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    member: Uuid,
) -> AppResult<bool> {
    let active: Option<bool> = sqlx::query_scalar("SELECT active FROM users WHERE id=$1")
        .bind(member)
        .fetch_optional(&state.pool)
        .await?;
    if active != Some(true) {
        return Ok(false);
    }
    for action in ["read", "create", "execute"] {
        match state.authz.check(member, org, project, action).await {
            Ok(()) => {}
            Err(AppError::Forbidden) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

pub(super) async fn worker_may_run(
    state: &AppState,
    grant: &agent_access::Grant,
) -> AppResult<bool> {
    if operator_set(grant.project_id)? == Some(grant.id) {
        return Ok(true);
    }
    may_run(state, grant.org_id, grant.project_id, grant.actor_id).await
}

/// Why a hand-off cannot run now, by the first checks of each worker pass: its connection
/// still reaches the project, and Signals can read from the saved cursor (or return the
/// head before enrollment). A missing saved event is reported separately. A member's
/// hand-off whose member lost the access it needs says so, even while its connection still
/// works; when that cannot be read, the connection is checked as before. A slow or failed read
/// means it is not running; it never fails the page.
async fn stopped(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    grant: Uuid,
    member: Option<Uuid>,
) -> Option<&'static str> {
    if let Some(member) = member
        && matches!(may_run(state, org, project, member).await, Ok(false))
    {
        return Some("access");
    }
    if agent_access::active_grant(state, grant, project)
        .await
        .is_err()
    {
        return Some("connection");
    }
    let feed = async {
        let (tenant, backend) = worker::project_binding(state, org, project).await?;
        let client = Clients::configured(org)?.within_signals_project(project);
        worker::check_feed(state, &client, (&tenant, &backend), project, grant).await
    };
    match tokio::time::timeout(SIGNALS_READ, feed).await {
        Ok(Ok(true)) => None,
        Ok(Ok(false)) => Some("cursor"),
        _ => Some("signals"),
    }
}

/// The project's hand-off: off, the operator's, or a member's, with whether it can run and,
/// when it cannot, why.
pub(super) async fn read(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    Ok(private(view(&state, user.user_id, org, project).await?))
}

async fn view(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> AppResult<Value> {
    state.authz.check(actor, org, project, "read").await?;
    let can_manage = state
        .authz
        .check(actor, org, project, "manage_access")
        .await
        .is_ok();
    if let Some(grant) = operator_set(project)? {
        let stopped = stopped(state, org, project, grant, None).await;
        return Ok(json!({
            "on":true,"operator":true,"canManage":false,"active":stopped.is_none(),"stopped":stopped,
        }));
    }
    let row: Option<(Uuid, Uuid, String, DateTime<Utc>, bool)> = sqlx::query_as(
        "SELECT s.grant_id,s.updated_by,u.name,s.updated_at,s.start_work
         FROM signals_discovery_settings s JOIN users u ON u.id=s.updated_by
         WHERE s.project_id=$1 AND s.org_id=$2",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let Some((grant, by, name, at, start_work)) = row else {
        return Ok(json!({"on":false,"canManage":can_manage}));
    };
    let stopped = stopped(state, org, project, grant, Some(by)).await;
    Ok(json!({
        "on":true,"operator":false,"canManage":can_manage,"active":stopped.is_none(),
        "stopped":stopped,"startWork":start_work,
        "canStartWork":can_manage && by == actor,
        "repository":super::source_selected(state, org, project).await?,
        "turnedOnBy":{"id":by,"name":name,"at":at},
    }))
}

/// Moves the cursor and the incidents not yet ended of the project's hand-off from one
/// connection to the next. An analysis already asked through the old connection is asked
/// again through the new one, which cannot read the old connection's conversation.
async fn carry(tx: &mut PgConnection, project: Uuid, from: Uuid, to: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE signals_discovery_cursors SET grant_id=$3,enabled_at=now() WHERE project_id=$1 AND grant_id=$2",
    )
    .bind(project)
    .bind(from)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE signals_discovery_jobs SET grant_id=$3,
         conversation_id=CASE WHEN state='pending' THEN NULL ELSE conversation_id END,
         dispatched_at=CASE WHEN state='pending' THEN NULL ELSE dispatched_at END
         WHERE project_id=$1 AND grant_id=$2 AND state IN ('pending','thread_pending')",
    )
    .bind(project)
    .bind(from)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    used(tx, to).await
}

/// The hand-off runs on this connection from now on, so Settings > Agents lists it as
/// connected rather than waiting for a client.
async fn used(tx: &mut PgConnection, connection: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE agent_connections SET last_used_at=now() WHERE id=$1")
        .bind(connection)
        .execute(&mut *tx)
        .await?;
    Ok(())
}

/// Ends a hand-off connection the hand-off no longer runs on. Thread work started under it
/// keeps it until it lapses: deliveries, a retry and a completed thread's previews all re-read
/// the starter's grant.
async fn release(tx: &mut PgConnection, connection: Uuid) -> AppResult<()> {
    let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE grant_id=$1)")
        .bind(connection)
        .fetch_one(&mut *tx)
        .await?;
    if held {
        return Ok(());
    }
    agent_access::end_internal(tx, connection, CLIENT).await
}

/// Turns the hand-off on as the caller, who manages the project's access, may create its
/// threads and run its agents, and whose project has telemetry. Studio holds the connection it
/// runs on: the caller's current one when it still works, else a new one. Another member's
/// save takes the hand-off over.
pub(super) async fn turn_on(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    enable(&state, user.user_id, org, project, true).await?;
    Ok(private(view(&state, user.user_id, org, project).await?))
}

/// [`turn_on`] for Settings and Slack. Without `take_over`, a hand-off that is already on stays
/// as it is and this is a `Conflict`.
pub(crate) async fn enable(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    take_over: bool,
) -> AppResult<()> {
    crate::telemetry::scope(state, actor, org, project, true).await?;
    for action in ["create", "execute"] {
        state.authz.check(actor, org, project, action).await?;
    }
    if operator_set(project)?.is_some() {
        return Err(AppError::Conflict(OPERATOR_SET.into()));
    }
    if !take_over && !matches!(saved(state, org, project).await?, Saved::Off) {
        return Err(AppError::Conflict(ALREADY_ON.into()));
    }
    let held: Option<Uuid> = sqlx::query_scalar(
        "SELECT s.grant_id FROM signals_discovery_settings s
         JOIN agent_connections c ON c.id=s.grant_id
         WHERE s.project_id=$1 AND c.actor_id=$2 AND c.client_id=$3",
    )
    .bind(project)
    .bind(actor)
    .bind(CLIENT)
    .fetch_optional(&state.pool)
    .await?;
    let (grant, made) = match held {
        Some(id) if agent_access::active_grant(state, id, project).await.is_ok() => (id, false),
        _ => (
            agent_access::create_internal(state, actor, project, CLIENT, LABEL)
                .await?
                .id,
            true,
        ),
    };
    let saved = async {
        let mut tx = state.pool.begin().await?;
        let previous: Option<Uuid> = sqlx::query_scalar(
            "SELECT grant_id FROM signals_discovery_settings WHERE project_id=$1 FOR UPDATE",
        )
        .bind(project)
        .fetch_optional(&mut *tx)
        .await?;
        let written = sqlx::query(
            "INSERT INTO signals_discovery_settings(project_id,org_id,grant_id,updated_by)
         VALUES($1,$2,$3,$4)
         ON CONFLICT (project_id) DO UPDATE
         SET grant_id=EXCLUDED.grant_id,updated_by=EXCLUDED.updated_by,updated_at=now(),
             start_work=signals_discovery_settings.start_work
                 AND signals_discovery_settings.updated_by=EXCLUDED.updated_by
         WHERE $5",
        )
        .bind(project)
        .bind(org)
        .bind(grant)
        .bind(actor)
        .bind(take_over)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        // Someone turned it on since the check above.
        if written == 0 {
            return Err(AppError::Conflict(ALREADY_ON.into()));
        }
        // A takeover reads on from the hand-off's cursor with the incidents it has not ended.
        match previous {
            Some(previous) if previous != grant => {
                carry(&mut tx, project, previous, grant).await?;
                release(&mut tx, previous).await?;
            }
            _ => used(&mut tx, grant).await?,
        }
        tx.commit().await?;
        AppResult::Ok(())
    }
    .await;
    if let Err(error) = saved {
        if made {
            let ended = async {
                agent_access::end_internal(&mut *state.pool.acquire().await?, grant, CLIENT).await
            };
            if let Err(error) = ended.await {
                tracing::warn!(%project, %error, "Signals Discovery could not end an unused hand-off connection");
            }
        }
        return Err(error);
    }
    Ok(())
}

/// Who the project's hand-off runs as, as saved. It says nothing about whether it runs: that
/// read can take `SIGNALS_READ`, too long for a Slack dialog.
pub(crate) enum Saved {
    Off,
    Operator,
    On {
        by: Uuid,
        name: String,
        start_work: bool,
    },
}

pub(crate) async fn saved(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Saved> {
    if operator_set(project)?.is_some() {
        return Ok(Saved::Operator);
    }
    let row: Option<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT s.updated_by,u.name,s.start_work
         FROM signals_discovery_settings s JOIN users u ON u.id=s.updated_by
         WHERE s.project_id=$1 AND s.org_id=$2",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map_or(Saved::Off, |(by, name, start_work)| Saved::On {
        by,
        name,
        start_work,
    }))
}

/// Whether the project has a repository selected in Source, which Start work needs.
pub(crate) async fn source_selected(state: &AppState, org: Uuid, project: Uuid) -> AppResult<bool> {
    super::source_selected(state, org, project).await
}

/// Gives each member's hand-off a new connection Studio holds for the member when its
/// connection has under `RENEW_WITHIN` left, or is still one of the member's own agent
/// connections from before hand-offs ran as their member (that connection stays the
/// member's; this stays because an installation may skip releases). Only while the member
/// may still run the hand-off: `active_grant` re-reads their role, then `may_run`. The new
/// connection takes the hand-off, its cursor and the incidents it has not ended, and Start
/// work stays. Without that access nothing is replaced: a member who is deactivated or can
/// no longer read the project, create its threads or run its agents stops the hand-off on the
/// next pass, and the card says it stopped for access.
/// After a replacement is created, wait five minutes before trying another move.
/// If creation itself fails, this worker waits `REFUSED_WAIT` before checking
/// access and retrying the connection.
/// The worker calls this before each pass.
pub(super) async fn renew(state: &AppState) -> AppResult<()> {
    let operator = worker::configured().map_err(AppError::Internal)?;
    let due: Vec<(Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT s.org_id,s.project_id,s.grant_id,s.updated_by FROM signals_discovery_settings s
         JOIN agent_connections c ON c.id=s.grant_id AND c.actor_id=s.updated_by
         WHERE c.revoked_at IS NULL AND c.expires_at>now()
           AND (c.client_id<>$1 OR c.expires_at<now()+$2::interval)
           AND NOT EXISTS(SELECT 1 FROM agent_connections n WHERE n.actor_id=s.updated_by
               AND n.project_id=s.project_id AND n.client_id=$1 AND n.id<>s.grant_id
               AND n.created_at>now()-interval '5 minutes')",
    )
    .bind(CLIENT)
    .bind(RENEW_WITHIN)
    .fetch_all(&state.pool)
    .await?;
    let waiting = |project: &Uuid| {
        let mut refused = REFUSED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        refused.retain(|_, at| at.elapsed() < REFUSED_WAIT);
        refused.contains_key(project)
    };
    for (org, project, grant, member) in due {
        if waiting(&project)
            || operator.contains_key(&project)
            || agent_access::active_grant(state, grant, project)
                .await
                .is_err()
            || !matches!(may_run(state, org, project, member).await, Ok(true))
        {
            continue;
        }
        let next = match agent_access::create_internal(state, member, project, CLIENT, LABEL).await
        {
            Ok(next) => next,
            Err(error) => {
                tracing::warn!(%project, %error, "Signals Discovery could not replace a hand-off's connection");
                REFUSED
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(project, Instant::now());
                continue;
            }
        };
        let renewed = async {
            let mut tx = state.pool.begin().await?;
            let kept = sqlx::query(
                "UPDATE signals_discovery_settings SET grant_id=$3 WHERE project_id=$1 AND grant_id=$2",
            )
            .bind(project)
            .bind(grant)
            .bind(next.id)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1;
            // Turned off or taken over meanwhile: the new connection is not needed.
            if kept {
                carry(&mut tx, project, grant, next.id).await?;
                release(&mut tx, grant).await?;
            } else {
                release(&mut tx, next.id).await?;
            }
            tx.commit().await?;
            AppResult::Ok(())
        };
        if let Err(error) = renewed.await {
            tracing::warn!(%project, %error, "Signals Discovery could not replace a hand-off's connection");
            // Not installed, so it ends rather than wait for a pass that makes another.
            let ended = async {
                agent_access::end_internal(&mut *state.pool.acquire().await?, next.id, CLIENT).await
            };
            if let Err(error) = ended.await {
                tracing::warn!(%project, %error, "Signals Discovery could not end an unused hand-off connection");
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StartWork {
    on: bool,
}

/// Turns Start work on or off, with the checks turning the hand-off on makes. Only the member
/// who turned the hand-off on may: work starts in their name.
pub(super) async fn set_start_work(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<StartWork>,
) -> AppResult<Response> {
    start_work(&state, user.user_id, org, project, input.on).await?;
    Ok(private(view(&state, user.user_id, org, project).await?))
}

/// [`set_start_work`] for Settings and Slack.
pub(crate) async fn start_work(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    on: bool,
) -> AppResult<()> {
    crate::telemetry::scope(state, actor, org, project, true).await?;
    for action in ["create", "execute"] {
        state.authz.check(actor, org, project, action).await?;
    }
    if operator_set(project)?.is_some() {
        return Err(AppError::Conflict(OPERATOR_SET.into()));
    }
    if on && !source_selected(state, org, project).await? {
        return Err(AppError::Conflict(NO_REPOSITORY.into()));
    }
    let member: Option<Uuid> = sqlx::query_scalar(
        "UPDATE signals_discovery_settings s SET start_work=CASE WHEN s.updated_by=$4 THEN $3
         ELSE s.start_work END WHERE project_id=$1 AND org_id=$2 RETURNING s.updated_by",
    )
    .bind(project)
    .bind(org)
    .bind(on)
    .bind(actor)
    .fetch_optional(&state.pool)
    .await?;
    match member {
        None => {
            return Err(AppError::Conflict(
                "Turn the incident hand-off on first.".into(),
            ));
        }
        Some(member) if member != actor => {
            return Err(AppError::Conflict(
                "Only the member who turned the incident hand-off on can change Start work.".into(),
            ));
        }
        Some(_) => {}
    }
    Ok(())
}

/// Turns the hand-off off, ending its connection unless thread work was started under it
/// (`release`). Its cursor goes, so turning it on again starts at the current Signals event,
/// and incidents still waiting for analysis or a thread end with it. A finished analysis keeps
/// its outcome, its reason and its time.
pub(super) async fn turn_off(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let actor = user.user_id;
    state
        .authz
        .check(actor, org, project, "manage_access")
        .await?;
    if operator_set(project)?.is_some() {
        return Err(AppError::Conflict(OPERATOR_SET.into()));
    }
    let mut tx = state.pool.begin().await?;
    let removed: Option<Uuid> = sqlx::query_scalar(
        "DELETE FROM signals_discovery_settings WHERE project_id=$1 AND org_id=$2 RETURNING grant_id",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(grant) = removed {
        release(&mut tx, grant).await?;
        sqlx::query("DELETE FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE signals_discovery_jobs SET state='failed',analysis_input=NULL,
                 analysis_outcome=CASE WHEN state='pending' THEN 'failed' ELSE analysis_outcome END,
                 analysis_failure_code=CASE WHEN state='pending' THEN $2 ELSE analysis_failure_code END,
                 analysis_finished_at=CASE WHEN state='pending' THEN now() ELSE analysis_finished_at END
             WHERE project_id=$1 AND state IN ('pending','thread_pending')",
        )
        .bind(project)
        .bind(super::failure::HANDOFF_OFF)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(private(view(&state, actor, org, project).await?))
}

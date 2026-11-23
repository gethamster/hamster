//! The incident hand-off a member turns on in Settings > Telemetry: Chief analyses each new
//! Signals incident of the project through that member's own agent connection, as the
//! operator's `STUDIO_SIGNALS_DISCOVERY_GRANTS_JSON` does for the projects it names. It
//! records each incident on its issue's thread. With Start work on, an incident Chief
//! suggests work for also starts work on that thread (`record_incident`); the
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
use std::time::Duration;
use uuid::Uuid;

const OPERATOR_SET: &str = "This installation's operator set the incident hand-off for this project, so it cannot be changed here.";

const SIGNALS_READ: Duration = Duration::from_secs(3);

fn operator_set(project: Uuid) -> AppResult<Option<Uuid>> {
    Ok(worker::configured()
        .map_err(AppError::Internal)?
        .get(&project)
        .copied())
}

/// Why a hand-off cannot run now, by the first checks of each worker pass: its agent
/// connection still reaches the project, and Signals answers the project's event head. A
/// slow or failed read means it is not running; it never fails the page.
async fn stopped(state: &AppState, org: Uuid, project: Uuid, grant: Uuid) -> Option<&'static str> {
    if agent_access::active_grant(state, grant, project)
        .await
        .is_err()
    {
        return Some("connection");
    }
    let head = async {
        let (tenant, backend) = worker::project_binding(state, org, project).await?;
        let client = Clients::configured(org)?.within_signals_project(project);
        worker::event_head(&client, (&tenant, &backend)).await
    };
    match tokio::time::timeout(SIGNALS_READ, head).await {
        Ok(Ok(_)) => None,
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
        let stopped = stopped(state, org, project, grant).await;
        return Ok(json!({
            "on":true,"operator":true,"canManage":false,"active":stopped.is_none(),"stopped":stopped,
        }));
    }
    type Row = (
        Uuid,
        String,
        DateTime<Utc>,
        Uuid,
        String,
        DateTime<Utc>,
        bool,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT c.id,c.label,c.expires_at,s.updated_by,u.name,s.updated_at,s.start_work
         FROM signals_discovery_settings s
         JOIN agent_connections c ON c.id=s.grant_id JOIN users u ON u.id=s.updated_by
         WHERE s.project_id=$1 AND s.org_id=$2",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let Some((connection, label, expires_at, by, name, at, start_work)) = row else {
        return Ok(json!({"on":false,"canManage":can_manage}));
    };
    let stopped = stopped(state, org, project, connection).await;
    Ok(json!({
        "on":true,"operator":false,"canManage":can_manage,"active":stopped.is_none(),
        "stopped":stopped,"startWork":start_work,
        "canStartWork":can_manage && by == actor,
        "turnedOnBy":{"id":by,"name":name,"at":at},
        "connection":{"id":connection,"label":label,"expiresAt":expires_at},
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct TurnOn {
    connection_id: Uuid,
}

/// Turns the hand-off on with one of the caller's own live agent connections that reaches
/// the project. The caller manages the project's access, may create its threads and run its
/// agents, and the project has telemetry. Another member's save takes the hand-off over.
pub(super) async fn turn_on(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<TurnOn>,
) -> AppResult<Response> {
    let actor = user.user_id;
    crate::telemetry::scope(&state, actor, org, project, true).await?;
    for action in ["create", "execute"] {
        state.authz.check(actor, org, project, action).await?;
    }
    if operator_set(project)?.is_some() {
        return Err(AppError::Conflict(OPERATOR_SET.into()));
    }
    let owner: Option<Uuid> =
        sqlx::query_scalar("SELECT actor_id FROM agent_connections WHERE id=$1 AND org_id=$2")
            .bind(input.connection_id)
            .bind(org)
            .fetch_optional(&state.pool)
            .await?;
    if owner != Some(actor) {
        return Err(AppError::Invalid(
            "Choose one of your own agent connections.".into(),
        ));
    }
    let grant = agent_access::active_grant(&state, input.connection_id, project)
        .await
        .map_err(|_| {
            AppError::Invalid(
                "That agent connection has ended or does not reach this project. Choose another."
                    .into(),
            )
        })?;
    let mut tx = state.pool.begin().await?;
    let previous: Option<Uuid> = sqlx::query_scalar(
        "SELECT grant_id FROM signals_discovery_settings WHERE project_id=$1 FOR UPDATE",
    )
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO signals_discovery_settings(project_id,org_id,grant_id,updated_by)
         VALUES($1,$2,$3,$4)
         ON CONFLICT (project_id) DO UPDATE
         SET grant_id=EXCLUDED.grant_id,updated_by=EXCLUDED.updated_by,updated_at=now(),
             start_work=signals_discovery_settings.start_work
                 AND signals_discovery_settings.updated_by=EXCLUDED.updated_by",
    )
    .bind(project)
    .bind(org)
    .bind(grant.id)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    // A takeover reads on from the hand-off's cursor with the incidents it has not ended, as
    // a reconnect does. An analysis already asked through the previous connection is asked
    // again through this one, which cannot read the other connection's conversation.
    if let Some(previous) = previous.filter(|previous| *previous != grant.id) {
        sqlx::query(
            "UPDATE signals_discovery_cursors SET grant_id=$3 WHERE project_id=$1 AND grant_id=$2",
        )
        .bind(project)
        .bind(previous)
        .bind(grant.id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE signals_discovery_jobs SET grant_id=$3,
             conversation_id=CASE WHEN state='pending' THEN NULL ELSE conversation_id END,
             dispatched_at=CASE WHEN state='pending' THEN NULL ELSE dispatched_at END
             WHERE project_id=$1 AND grant_id=$2 AND state IN ('pending','thread_pending')",
        )
        .bind(project)
        .bind(previous)
        .bind(grant.id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(private(view(&state, actor, org, project).await?))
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
    let actor = user.user_id;
    crate::telemetry::scope(&state, actor, org, project, true).await?;
    for action in ["create", "execute"] {
        state.authz.check(actor, org, project, action).await?;
    }
    if operator_set(project)?.is_some() {
        return Err(AppError::Conflict(OPERATOR_SET.into()));
    }
    let member: Option<Uuid> = sqlx::query_scalar(
        "UPDATE signals_discovery_settings s SET start_work=CASE WHEN s.updated_by=$4 THEN $3
         ELSE s.start_work END WHERE project_id=$1 AND org_id=$2 RETURNING s.updated_by",
    )
    .bind(project)
    .bind(org)
    .bind(input.on)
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
    Ok(private(view(&state, actor, org, project).await?))
}

/// Turns the hand-off off. Its cursor goes, so turning it on again starts at the current
/// Signals event, and incidents still waiting for analysis or a thread end with it.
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
    let removed =
        sqlx::query("DELETE FROM signals_discovery_settings WHERE project_id=$1 AND org_id=$2")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if removed > 0 {
        sqlx::query("DELETE FROM signals_discovery_cursors WHERE project_id=$1")
            .bind(project)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE signals_discovery_jobs SET state='failed',analysis_input=NULL
             WHERE project_id=$1 AND state IN ('pending','thread_pending')",
        )
        .bind(project)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(private(view(&state, actor, org, project).await?))
}

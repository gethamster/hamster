//! Durable human workspace. External workflow state is only accepted from services.
pub(crate) mod attachments;
#[cfg(test)]
mod attachments_smoke;
pub(crate) mod commands;
pub use commands::{Command, execute as execute_command};
#[cfg(test)]
mod list_tests;
mod projection;
mod reviews;
#[cfg(test)]
mod undelivered_message_smoke;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use futures::{StreamExt, stream};
pub(crate) use projection::{lifecycle, source_access};
pub use projection::{project_thread, record_backend_state};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/organizations", get(organizations))
        .route("/api/v1/projects", get(projects))
        .route("/api/v1/organizations/{id}/users", get(directory))
        .route("/api/v1/threads", get(threads).post(create_thread))
        .route("/api/v1/threads/{id}", get(thread))
        .route("/api/v1/threads/{id}/commands", post(commands::command))
        .route("/api/v1/threads/{id}/events", get(events))
        .route("/api/v1/artifacts/{id}", get(artifact))
        .merge(attachments::routes())
}

/// Read-only view of a linked OKF artifact at its bound exact revision.
async fn artifact(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        crate::knowledge_files::artifacts::project(&state, user.user_id, id).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListQuery {
    org_id: Option<Uuid>,
    project_id: Option<Uuid>,
    cursor: Option<i64>,
}

async fn organizations(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    Ok(Json(json!(
        state.authz.accessible_organizations(user.user_id).await?
    )))
}
async fn projects(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    let items = state.authz.accessible_projects(user.user_id).await?;
    Ok(Json(json!(
        items
            .into_iter()
            .filter(|p| query
                .org_id
                .is_none_or(|id| p["orgId"].as_str() == Some(&id.to_string())))
            .collect::<Vec<_>>()
    )))
}
async fn directory(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    state.authz.check(user.user_id, org, org, "read").await?;
    let rows=sqlx::query("SELECT u.id,u.name,u.email,m.kind FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active ORDER BY u.name,u.id LIMIT 500")
        .bind(org).fetch_all(&state.pool).await?;
    Ok(Json(json!(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"email":r.get::<Option<String>,_>("email"),"kind":r.get::<String,_>("kind")})).collect::<Vec<_>>())))
}
async fn threads(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        list_threads(&state, user.user_id, query.org_id, query.project_id).await?,
    ))
}

/// How many of a page's threads are projected at once. Projections share the server's
/// 12-connection pool with every other request, and a thread with a backend run also reads
/// Horde and Releases (75-second client timeout), so a page keeps at most four in flight.
const THREAD_PROJECTIONS: usize = 4;

pub async fn list_threads(
    state: &AppState,
    actor: Uuid,
    org: Option<Uuid>,
    project: Option<Uuid>,
) -> AppResult<Value> {
    // Apply the canonical policy predicate before the page limit, so hidden
    // resources cannot displace visible resources or disclose pagination state.
    let ids=sqlx::query_scalar::<_,Uuid>("SELECT r.id FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE ($2::uuid IS NULL OR r.org_id=$2) AND ($3::uuid IS NULL OR r.project_id=$3) AND authz_permission_valid(r.org_id,$1,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT 500")
        .bind(actor).bind(org).bind(project).fetch_all(&state.pool).await?;
    project_page(ids, |id| project_thread(state, actor, id)).await
}

/// The page's threads, projected `THREAD_PROJECTIONS` at a time and listed in page order,
/// without those the actor can no longer read. Any other failure fails the page. A slow
/// thread holds only its own slot: the others keep starting while it waits.
async fn project_page<F, P>(ids: Vec<Uuid>, project: F) -> AppResult<Value>
where
    F: Fn(Uuid) -> P,
    P: Future<Output = AppResult<Value>>,
{
    let mut items: Vec<Option<Value>> = vec![None; ids.len()];
    let mut projections = stream::iter(ids.into_iter().enumerate())
        .map(|(index, id)| {
            let projection = project(id);
            async move { (index, projection.await) }
        })
        .buffer_unordered(THREAD_PROJECTIONS);
    while let Some((index, projection)) = projections.next().await {
        match projection {
            Ok(value) => items[index] = Some(value),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(json!(items.into_iter().flatten().collect::<Vec<_>>()))
}
async fn thread(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    Ok(Json(project_thread(&state, user.user_id, id).await?))
}
pub(crate) async fn events(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    let org = resource_org(&state, id).await?;
    state.authz.check(user.user_id, org, id, "read").await?;
    let items=sqlx::query("SELECT id,action,data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND id>$3 ORDER BY id LIMIT 100")
        .bind(org).bind(id).bind(query.cursor.unwrap_or(0)).fetch_all(&state.pool).await?;
    let mut visible = Vec::new();
    for row in items {
        let mut data: Value = row.get("data");
        // A storage reference (a screenshot's object key and version) stays inside Studio.
        if let Some(fields) = data.as_object_mut() {
            fields.remove("object");
        }
        let scope = data["artifactId"]
            .as_str()
            .or_else(|| data["resourceId"].as_str())
            .and_then(|id| Uuid::parse_str(id).ok());
        if let Some(scope) = scope
            && state
                .authz
                .check(user.user_id, org, scope, "read")
                .await
                .is_err()
        {
            continue;
        }
        visible.push(json!({"id":row.get::<i64,_>("id"),"action":row.get::<String,_>("action"),"data":data,"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")}));
    }
    Ok(Json(json!(visible)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateThread {
    pub org_id: Uuid,
    pub project_id: Option<Uuid>,
    pub idea: String,
    #[serde(default = "work_kind")]
    pub thread_kind: String,
    #[serde(default)]
    pub parent_thread_ids: Vec<Uuid>,
    pub operation_id: String,
    /// Files uploaded on the new-thread page, linked to the opening message.
    #[serde(default)]
    pub attachment_ids: Vec<Uuid>,
}
fn work_kind() -> String {
    "work".into()
}

pub(crate) async fn create_thread(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<CreateThread>,
) -> AppResult<Json<Value>> {
    Ok(Json(create_thread_as(&state, user.user_id, input).await?))
}

pub async fn create_thread_as(
    state: &AppState,
    actor: Uuid,
    input: CreateThread,
) -> AppResult<Value> {
    create_thread_in_context(state, actor, input, None).await
}

/// Native work inherits its already-authorized parent audience; no new grants.
pub async fn create_thread_in_context(
    state: &AppState,
    actor: Uuid,
    input: CreateThread,
    parent: Option<Uuid>,
) -> AppResult<Value> {
    validate_text(&input.idea, 4000, "Add an idea of up to 4,000 characters.")?;
    attachments::check_ids(&input.attachment_ids)?;
    if !["work", "goal", "initiative"].contains(&input.thread_kind.as_str()) {
        return Err(AppError::Invalid("Invalid thread type.".into()));
    }
    let mut tx = state.pool.begin().await?;
    let scope = parent.unwrap_or(input.project_id.unwrap_or(input.org_id));
    if let Some(parent) = parent {
        let project: Option<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind IN ('organization','business_unit','project','thread','conversation')",
        ).bind(parent).bind(input.org_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
        if project != input.project_id {
            return Err(AppError::Forbidden);
        }
    }
    state
        .authz
        .check_in_tx(&mut tx, actor, input.org_id, scope, "create")
        .await?;
    let mut request = json!({"orgId":input.org_id,"projectId":input.project_id,"idea":input.idea,"threadKind":input.thread_kind,"parentThreadIds":input.parent_thread_ids});
    if let Some(parent) = parent {
        request["scopeParentId"] = json!(parent);
    }
    if !input.attachment_ids.is_empty() {
        request["attachmentIds"] = json!(input.attachment_ids);
    }
    if let Some(result) = claim_operation(
        &mut tx,
        input.org_id,
        actor,
        &input.operation_id,
        "thread_create",
        &request,
    )
    .await?
    {
        let id = payload_id(&result, "id")?;
        tx.commit().await?;
        return project_thread(state, actor, id).await;
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$5,'thread',$6,$4)").bind(id).bind(input.org_id).bind(input.project_id).bind(actor).bind(scope).bind(parent.is_none()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,$2,$3,$4)")
        .bind(id)
        .bind(&input.thread_kind)
        .bind(input.idea.trim().chars().take(85).collect::<String>())
        .bind(input.idea.trim())
        .execute(&mut *tx)
        .await?;
    if parent.is_none() {
        state
            .authz
            .grant_owner_in_tx(&mut tx, input.org_id, id, actor)
            .await?;
    }
    sqlx::query(
        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
    )
    .bind(id)
    .bind(actor)
    .execute(&mut *tx)
    .await?;
    commands::set_parents(
        state,
        &mut tx,
        actor,
        input.org_id,
        id,
        &input.thread_kind,
        &input.parent_thread_ids,
    )
    .await?;
    // The brief is the thread text; documents are agent-authored OKF files (ADR 0007).
    // Our Git thread branches have a stable repository identity from creation,
    // including the interval before the first delivery environment starts.
    if let Some(project) = input.project_id {
        let selected: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected)",
        )
        .bind(project)
        .fetch_one(&mut *tx)
        .await?;
        if selected {
            crate::source::thread_repositories(&mut tx, id, actor).await?;
        }
    }
    let opening = Uuid::new_v4();
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id) VALUES($1,$2,$3,$4,$5)").bind(opening).bind(id).bind(actor).bind(input.idea.trim()).bind(&input.operation_id).execute(&mut *tx).await?;
    attachments::link(
        &mut tx,
        input.org_id,
        id,
        actor,
        opening,
        &input.attachment_ids,
        false,
    )
    .await?;
    audit(
        &mut tx,
        input.org_id,
        actor,
        id,
        "thread_create",
        json!({"threadKind":input.thread_kind}),
    )
    .await?;
    // Save an identity receipt transactionally, then return the complete current projection.
    finish_operation(
        &mut tx,
        input.org_id,
        actor,
        &input.operation_id,
        &json!({"id":id}),
    )
    .await?;
    tx.commit().await?;
    project_thread(state, actor, id).await
}

/// The message a thread was created with: its id and text. The agent is shown its text as
/// the thread's opening context on every turn, and its files with the first delivered turn.
pub(crate) async fn opening_message(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Option<(Uuid, String)>> {
    Ok(sqlx::query_as("SELECT m.id,m.text FROM workspace_threads t JOIN resources r ON r.id=t.id JOIN commands c ON c.org_id=r.org_id AND c.kind='thread_create' AND c.state='complete' AND c.result->>'id'=t.id::text JOIN workspace_messages m ON m.thread_id=t.id AND m.operation_id=c.operation_id AND m.author_id=c.actor_id AND m.context_id IS NULL AND m.provenance='{}'::jsonb WHERE t.id=$1 AND r.org_id=$2 AND r.kind='thread' ORDER BY m.created_at,m.id LIMIT 1")
        .bind(thread).bind(org).fetch_optional(conn).await?)
}
pub(crate) async fn resource_org(state: &AppState, id: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)
}
pub(crate) fn validate_text(value: &str, max: usize, message: &str) -> AppResult<()> {
    if value.trim().is_empty() || value.len() > max {
        Err(AppError::Invalid(message.into()))
    } else {
        Ok(())
    }
}
pub(crate) fn payload_id(value: &Value, key: &str) -> AppResult<Uuid> {
    value[key]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| AppError::Invalid(format!("Provide a valid {key}.")))
}
pub(crate) async fn claim_operation(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    kind: &str,
    request: &Value,
) -> AppResult<Option<Value>> {
    validate_text(operation, 200, "Provide a stable operation ID.")?;
    let hash = hex::encode(Sha256::digest(
        serde_json::to_vec(request).map_err(anyhow::Error::from)?,
    ));
    let inserted=sqlx::query("INSERT INTO commands(org_id,actor_id,operation_id,kind,payload_hash,request) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING").bind(org).bind(actor).bind(operation).bind(kind).bind(&hash).bind(request).execute(&mut **tx).await?.rows_affected();
    if inserted == 1 {
        return Ok(None);
    }
    let row=sqlx::query("SELECT kind,payload_hash,result,state FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 FOR UPDATE").bind(org).bind(actor).bind(operation).fetch_one(&mut **tx).await?;
    if row.get::<String, _>("kind") != kind || row.get::<String, _>("payload_hash") != hash {
        return Err(AppError::Conflict(
            "This operation ID was already used with different content.".into(),
        ));
    }
    if let Some(result) = row.get::<Option<Value>, _>("result") {
        return Ok(Some(result));
    }
    if kind.starts_with("external:") {
        return Ok(Some(json!({"__pending":true})));
    }
    Err(AppError::Conflict(
        "This operation is awaiting a confirmed result. Retry with the same operation ID.".into(),
    ))
}
pub(crate) async fn finish_operation(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    operation: &str,
    result: &Value,
) -> AppResult<()> {
    sqlx::query("UPDATE commands SET result=$4,state='complete' WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(org).bind(actor).bind(operation).bind(result).execute(&mut **tx).await?;
    Ok(())
}
pub(crate) async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    id: Uuid,
    action: &str,
    data: Value,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(org)
    .bind(actor)
    .bind(id)
    .bind(action)
    .bind(data)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

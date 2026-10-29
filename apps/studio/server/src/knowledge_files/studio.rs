//! Studio's human knowledge surface: Markdown viewer, search, revision history and
//! decision controls. Reads use the same retrieval as MCP; decisions need a browser
//! session and project approval, never an agent grant.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use std::collections::HashMap;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/projects/{project}/knowledge/search", get(search))
        .route("/api/v1/projects/{project}/knowledge/documents", get(list))
        .route(
            "/api/v1/projects/{project}/knowledge/documents/{id}",
            get(document),
        )
        .route(
            "/api/v1/projects/{project}/knowledge/decisions",
            post(decide),
        )
}

async fn authority(state: &AppState, user: &CurrentUser, project: Uuid) -> AppResult<Uuid> {
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='project'")
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state
        .authz
        .check(user.user_id, org, project, "read")
        .await?;
    Ok(org)
}

async fn run(
    state: &AppState,
    user: &CurrentUser,
    project: Uuid,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let org = authority(state, user, project).await?;
    let authority = Authority {
        actor_id: user.user_id,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    match retrieval::execute(state, &authority, operation, &args, &Storage::configured()?).await {
        // An empty project has no head yet; show an empty corpus, not an error.
        Err(AppError::NotFound) if head(state, project).await?.is_none() => {
            Ok(json!({"revision":null,"results":[],"documents":[]}))
        }
        other => other,
    }
}

async fn search(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    let args = json!({"query":query.get("q").cloned().unwrap_or_default(),"standing":query.get("standing"),"limit":25});
    Ok(Json(
        run(&state, &user, project, "knowledge.search", args).await?,
    ))
}

async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    let types: Vec<&str> = query
        .get("type")
        .map(|t| t.split(',').collect())
        .unwrap_or_default();
    let args = json!({"types":types,"standing":query.get("standing"),"limit":500});
    Ok(Json(
        run(&state, &user, project, "knowledge.list", args).await?,
    ))
}

async fn document(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    let revision = query.get("revision").and_then(|r| r.parse::<Uuid>().ok());
    let mut found = run(
        &state,
        &user,
        project,
        "knowledge.get",
        json!({"id":id,"revision":revision}),
    )
    .await?;
    let org = authority(&state, &user, project).await?;
    found["history"] = history(&state, project, id).await?;
    found["receipts"] = acceptance::receipts(&state, project, id).await?;
    found["head"] = json!(head(&state, project).await?);
    found["canDecide"] = json!(
        state
            .authz
            .check(user.user_id, org, project, "approve")
            .await
            .is_ok()
    );
    Ok(Json(found))
}

/// Revisions at which this file's bytes changed, newest first.
async fn history(state: &AppState, project: Uuid, id: Uuid) -> AppResult<Value> {
    let storage = Storage::configured()?;
    let rows = sqlx::query("SELECT p.revision,p.actor_id,p.created_at,p.manifest_ref,u.name FROM knowledge_file_publications p JOIN users u ON u.id=p.actor_id WHERE p.project_id=$1 ORDER BY p.created_at DESC LIMIT 100")
        .bind(project)
        .fetch_all(&state.pool)
        .await?;
    let mut history: Vec<Value> = Vec::new();
    for row in rows {
        let reference: ObjectRef =
            serde_json::from_value(row.get("manifest_ref")).map_err(anyhow::Error::from)?;
        let manifest: Manifest = serde_json::from_slice(&storage.read(&reference).await?)
            .map_err(anyhow::Error::from)?;
        let Some(file) = manifest.files.iter().find(|f| f.id == id) else {
            continue;
        };
        let entry = json!({"revision":row.get::<Uuid,_>("revision"),"path":file.path,"contentSha256":file.object.sha256(),"actorId":row.get::<Uuid,_>("actor_id"),"actor":row.get::<String,_>("name"),"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")});
        match history.last_mut() {
            Some(last) if last["contentSha256"] == entry["contentSha256"] => *last = entry,
            _ => history.push(entry),
        }
    }
    Ok(json!(history))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DecideRequest {
    operation_id: String,
    file_id: Uuid,
    revision: Uuid,
    action: String,
    #[serde(default)]
    rationale: String,
}

async fn decide(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Json(input): Json<DecideRequest>,
) -> AppResult<Json<Value>> {
    let org = authority(&state, &user, project).await?;
    let mut tx = state.pool.begin().await?;
    let result = acceptance::decide_tx(
        &state,
        &mut tx,
        user.user_id,
        org,
        project,
        None,
        &input.operation_id,
        acceptance::Decide {
            file_id: input.file_id,
            revision: input.revision,
            action: input.action,
            rationale: input.rationale,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(result))
}

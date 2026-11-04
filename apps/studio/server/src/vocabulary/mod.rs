//! Product vocabulary (ADR 0012): the project's own names for its concepts. Terms are
//! OKF knowledge files (`type: term`); this module owns what surrounds them: code
//! inventories that anchor terms, learning through project-mode dreaming, undo, and
//! the Studio and agent surfaces that read them.
pub mod inventory;

use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// How often Studio checks project repositories for a new commit to scan.
const WATCH_SECONDS: u64 = 300;

/// Background loop: when a project's code moves, scan the new commit. Each scan is
/// keyed by commit, so concurrent replicas at worst repeat an idempotent scan.
pub async fn watch(state: AppState) {
    loop {
        match inventory::watched_projects(&state).await {
            Ok(projects) => {
                for (org, project) in projects {
                    if let Err(error) = inventory::scan_project(&state, org, project).await {
                        tracing::warn!(%project, %error, "Vocabulary inventory scan pending");
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "Vocabulary inventory watch pending"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(WATCH_SECONDS)).await;
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/projects/{project}/vocabulary/inventory",
            get(inventories).post(rescan),
        )
        .route(
            "/api/v1/projects/{project}/vocabulary/terms/{term}/anchors",
            get(anchors),
        )
}

/// The project's organization, after checking the person may take `action` on it.
pub(crate) async fn project_org(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    action: &str,
) -> AppResult<Uuid> {
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='project'")
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state.authz.check(actor, org, project, action).await?;
    Ok(org)
}

async fn inventories(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
) -> AppResult<Json<Value>> {
    project_org(&state, user.user_id, project, "read").await?;
    Ok(Json(
        json!({"inventories": inventory::receipts(&state, project).await?}),
    ))
}

/// Scans the project's code now, rather than waiting for the next change check.
async fn rescan(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let org = project_org(&state, user.user_id, project, "edit").await?;
    let scanned = inventory::scan_project(&state, org, project).await?;
    Ok(Json(json!({
        "scanned": scanned.iter().map(|s| json!({"repo":s.repo,"commit":s.commit,"changed":s.changed,"anchors":s.anchors,"incomplete":s.incomplete})).collect::<Vec<_>>(),
    })))
}

/// Whether each code anchor a term names exists in the newest inventories.
async fn anchors(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, term)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    project_org(&state, user.user_id, project, "read").await?;
    let written = term_anchors(&state, user.user_id, project, term).await?;
    let inventories = inventory::latest(&state, project).await?;
    Ok(Json(json!({
        "anchors": inventory::resolve(&inventories, &written),
        "inventories": inventories.iter().map(|i| json!({"repo":i.repo,"commit":i.commit,"incomplete":i.incomplete})).collect::<Vec<_>>(),
    })))
}

/// The anchors a term names at the current revision, as its reader may see it.
async fn term_anchors(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    term: Uuid,
) -> AppResult<Vec<String>> {
    let graph = crate::knowledge_files::current_graph(state, actor, project).await?;
    let node = graph.nodes.get(&term).ok_or(AppError::NotFound)?;
    Ok(node
        .concept
        .as_ref()
        .and_then(|c| c.term.as_ref())
        .map(|t| t.represents.clone())
        .unwrap_or_default())
}

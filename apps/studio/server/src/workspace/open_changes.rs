//! Before a second head exists there is nothing to merge. Give the coding agent
//! a snapshot of open files, so it can check its intended edits locally. Never
//! send the member's edit paths to Studio or create activity from this read.
use crate::{AppState, error::AppResult};
use serde::Serialize;
use sqlx::FromRow;
use uuid::Uuid;

#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenChange {
    thread_id: Uuid,
    repository: String,
    title: String,
    files: Vec<String>,
    progress: Option<String>,
}

pub(crate) async fn open_changes(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    repository: Option<&str>,
    delivery: Option<Uuid>,
) -> AppResult<Vec<OpenChange>> {
    let repositories: Vec<Uuid> = sqlx::query_scalar(
        "SELECT g.id FROM our_git_repositories g JOIN provider_connections c ON c.id=g.id
         WHERE g.project_id=$1 AND g.selected AND c.org_id=$2 AND c.state='active'
           AND ($3::text IS NULL OR g.full_name=$3)",
    )
    .bind(project)
    .bind(org)
    .bind(repository)
    .fetch_all(&state.pool)
    .await?;
    let mut allowed = Vec::new();
    for id in repositories {
        if crate::source::require_our_git_access(state, actor, org, project, id, "git_read")
            .await
            .is_ok()
        {
            allowed.push(id);
        }
    }
    let changes: Vec<OpenChange> = sqlx::query_as(
        "SELECT s.thread_id,g.full_name AS repository,t.title,
           ARRAY(SELECT f->>'path' FROM jsonb_array_elements(s.file_stats->'files') f
                 WHERE f->>'path' IS NOT NULL) AS files,
           (SELECT left(split_part(a.body,chr(10),1),200) FROM thread_activity a
            WHERE a.thread_id=t.id AND a.org_id=$1 AND a.kind='comment' AND a.subject_kind IS NULL
              AND a.data->>'kind' IS NULL AND a.body IS NOT NULL
            ORDER BY a.created_at DESC,a.id DESC LIMIT 1) AS progress
         FROM source_submissions s JOIN our_git_repositories g ON g.id=s.repository_id
         JOIN workspace_threads t ON t.id=s.thread_id JOIN resources r ON r.id=t.id
         WHERE r.org_id=$1 AND r.project_id=$2 AND s.project_id=$2 AND s.repository_id=ANY($3)
           AND s.state IN ('pending','held','approved') AND s.thread_id IS DISTINCT FROM $4
           AND ($4::uuid IS NULL OR NOT r.private) ORDER BY s.updated_at DESC,s.id",
    )
    .bind(org)
    .bind(project)
    .bind(&allowed)
    .bind(delivery)
    .fetch_all(&state.pool)
    .await?;
    let mut visible = std::collections::HashSet::new();
    for chunk in changes.chunks(500) {
        let ids = chunk.iter().map(|c| c.thread_id).collect();
        visible.extend(state.authz.filter_visible(actor, org, ids, "read").await?);
    }
    Ok(changes
        .into_iter()
        .filter(|c| !c.files.is_empty() && visible.contains(&c.thread_id))
        .collect())
}

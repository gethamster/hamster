//! Current project source metadata; credential material never enters this projection.
use super::{Provider, RepositoryBinding};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

pub(super) async fn get(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let project_exists: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(project)
            .bind(org)
            .fetch_optional(&mut *tx)
            .await?;
    if project_exists.is_none() {
        return Err(AppError::NotFound);
    }
    let choices=sqlx::query("SELECT r.id,r.full_name,r.base_branch,p.state,p.label FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND p.org_id=$2 AND p.state='active' ORDER BY r.full_name")
        .bind(project).bind(org).fetch_all(&mut *tx).await?;
    let choices=choices.into_iter().map(|row|json!({"repositoryId":row.get::<Uuid,_>("id"),"fullName":row.get::<String,_>("full_name"),"baseBranch":row.get::<String,_>("base_branch"),"displayName":if row.get::<String,_>("label")=="Our Git" {row.get::<String,_>("full_name")} else {row.get::<String,_>("label")}})).collect::<Vec<_>>();
    let available = studio_core::env::var("STUDIO_OUR_GIT_URL").is_ok();
    let creation_available = super::create::available();
    let enrollment_available = super::our_git::installation_access_available();
    let pending=sqlx::query("SELECT r.id,r.base_branch,p.label FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND p.org_id=$2 AND p.state='pending' AND p.slot='source-create-'||r.id::text ORDER BY p.created_at LIMIT 50")
        .bind(project).bind(org).fetch_all(&mut *tx).await?;
    let pending=pending.into_iter().map(|row|json!({"operationId":row.get::<Uuid,_>("id"),"name":row.get::<String,_>("label"),"baseBranch":row.get::<String,_>("base_branch")})).collect::<Vec<_>>();
    let selected=sqlx::query("SELECT r.id,r.full_name,r.base_branch,p.state,p.revision,p.org_id,p.tenant_id,p.public_config->>'remote' AS remote FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND r.selected")
        .bind(project).fetch_optional(&mut *tx).await?;
    if let Some(selected) = selected {
        if selected.get::<Option<Uuid>, _>("org_id") != Some(org)
            || studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
                .ok()
                .as_deref()
                != Some(selected.get::<String, _>("tenant_id").as_str())
        {
            return Err(AppError::Unavailable(
                "The configured source belongs to a different installation.".into(),
            ));
        }
        let id: Uuid = selected.get("id");
        let repository = RepositoryBinding {
            provider: Provider::OurGit,
            repository_id: id.to_string(),
            full_name: selected.get("full_name"),
            base_branch: selected.get("base_branch"),
            remote: selected.get("remote"),
        };
        return Ok(Json(
            json!({"ourGitAvailable":available,"ourGitCreationAvailable":creation_available,"ourGitEnrollmentAvailable":enrollment_available,"ourGitCreations":pending,"ourGitRepositories":choices,"provider":"our_git","repositories":[repository],"connection":{"id":id,"state":selected.get::<String,_>("state"),"revision":selected.get::<i64,_>("revision")}}),
        ));
    }
    let rows:Vec<(i64,String,String)>=sqlx::query_as("SELECT repository_id,full_name,COALESCE(base_branch,default_branch) FROM project_repositories WHERE project_id=$1 AND org_id=$2 ORDER BY full_name")
        .bind(project).bind(org).fetch_all(&mut *tx).await?;
    let repositories: Vec<_> = rows
        .into_iter()
        .map(|(id, full_name, base_branch)| RepositoryBinding {
            provider: Provider::Github,
            repository_id: id.to_string(),
            full_name,
            base_branch,
            remote: None,
        })
        .collect();
    Ok(Json(
        json!({"ourGitAvailable":available,"ourGitCreationAvailable":creation_available,"ourGitEnrollmentAvailable":enrollment_available,"ourGitCreations":pending,"ourGitRepositories":choices,"provider":"github","repositories":repositories}),
    ))
}

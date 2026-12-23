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
        .sharing_revision()
        .check_in_tx(&mut tx, user.user_id, org, project, "git_merge")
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
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").ok();
    let choices=sqlx::query("SELECT r.id,r.full_name,r.base_branch,p.label FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND p.org_id=$2 AND p.tenant_id=$3 AND p.library_id='our-git' AND p.state='active' ORDER BY r.full_name,r.base_branch")
        .bind(project).bind(org).bind(&tenant).fetch_all(&mut *tx).await?;
    let choices=choices.into_iter().map(|row|json!({"repositoryId":row.get::<Uuid,_>("id"),"fullName":row.get::<String,_>("full_name"),"baseBranch":row.get::<String,_>("base_branch"),"displayName":if row.get::<String,_>("label")=="Our Git" {row.get::<String,_>("full_name")} else {row.get::<String,_>("label")}})).collect::<Vec<_>>();
    let available = super::our_git::configured_base().is_some();
    let creation_available = super::create::available();
    let enrollment_available = super::our_git::installation_access_available();
    let pending=sqlx::query("SELECT r.id,r.base_branch,p.label FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND p.org_id=$2 AND p.tenant_id=$3 AND p.library_id='our-git' AND p.state='pending' AND p.slot='source-create-'||r.id::text ORDER BY p.created_at LIMIT 50")
        .bind(project).bind(org).bind(&tenant).fetch_all(&mut *tx).await?;
    let pending=pending.into_iter().map(|row|json!({"operationId":row.get::<Uuid,_>("id"),"name":row.get::<String,_>("label"),"baseBranch":row.get::<String,_>("base_branch")})).collect::<Vec<_>>();
    let selected=sqlx::query("SELECT r.id,r.full_name,r.base_branch,p.state,p.revision,p.org_id,p.tenant_id,p.library_id,p.public_config->>'remote' AS remote FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND r.selected ORDER BY r.full_name,r.id")
        .bind(project).fetch_all(&mut *tx).await?;
    let mut result = json!({
        "ourGitAvailable":available,
        "ourGitCreationAvailable":creation_available,
        "ourGitEnrollmentAvailable":enrollment_available,
        "ourGitCreations":pending,
        "ourGitRepositories":choices,
        "exportAvailable":crate::variables::secret_store::available(),
    });
    // Export targets name every repository of the project, so only an administrator reads them.
    // Asked on this transaction: a second connection could wait for one that never comes free.
    match state
        .authz
        .check_read_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await
    {
        Ok(()) => result["exports"] = json!(super::export::targets(&mut tx, project).await?),
        Err(AppError::Forbidden) => {}
        Err(error) => return Err(error),
    }
    if !selected.is_empty() {
        let mut repositories = Vec::with_capacity(selected.len());
        let mut connections = Vec::with_capacity(selected.len());
        for row in selected {
            if row.get::<Option<Uuid>, _>("org_id") != Some(org)
                || tenant.as_deref() != Some(row.get::<&str, _>("tenant_id"))
                || row.get::<&str, _>("library_id") != "our-git"
            {
                return Err(AppError::Unavailable(
                    "The configured source belongs to a different installation.".into(),
                ));
            }
            let id: Uuid = row.get("id");
            repositories.push(RepositoryBinding {
                provider: Provider::OurGit,
                repository_id: id.to_string(),
                full_name: row.get("full_name"),
                base_branch: row.get("base_branch"),
                remote: row.get("remote"),
            });
            connections.push(json!({"id":id,"state":row.get::<&str,_>("state"),"revision":row.get::<i64,_>("revision")}));
        }
        if let [connection] = connections.as_slice() {
            result["connection"] = connection.clone();
        }
        result["provider"] = json!("our_git");
        // Where a member clones and pushes each repository.
        let origin = state.config.origin();
        result["repositories"] = json!(
            repositories
                .iter()
                .map(|binding| {
                    let mut repository = json!(binding);
                    repository["cloneUrl"] =
                        json!(super::readiness::clone_url(origin, &binding.full_name));
                    repository
                })
                .collect::<Vec<_>>()
        );
        result["connections"] = json!(connections);
        return Ok(Json(result));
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
    result["provider"] = json!("github");
    result["repositories"] = json!(repositories);
    result["connections"] = json!([]);
    Ok(Json(result))
}

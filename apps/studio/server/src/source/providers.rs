//! Resolve credentials from the immutable thread source, with live authorization.
use super::{Provider, RepositoryBinding};
use crate::error::{AppError, AppResult};
use uuid::Uuid;

pub(crate) async fn providers_in(
    pool: &sqlx::PgPool,
    thread: Uuid,
    actor: Uuid,
) -> AppResult<Vec<String>> {
    let mut tx = pool.begin().await?;
    let (repositories, _) = match super::thread_repositories(&mut tx, thread, actor).await {
        Ok(binding) => binding,
        // Source availability cannot block cleanup or unrelated environments.
        // Activation still validates the binding before booting this thread.
        Err(AppError::Unavailable(_)) => {
            tx.rollback().await?;
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    tx.commit().await?;
    let bindings: Vec<RepositoryBinding> = serde_json::from_value(repositories)
        .map_err(|_| AppError::Unavailable("The thread source is invalid.".into()))?;
    let mut providers = Vec::new();
    if bindings
        .iter()
        .any(|binding| binding.provider == Provider::Github)
    {
        providers.extend(super::github::github_providers_in(pool, thread, actor).await?);
    }
    for binding in bindings
        .iter()
        .filter(|binding| binding.provider == Provider::OurGit)
    {
        let id = Uuid::parse_str(&binding.repository_id)
            .map_err(|_| AppError::Unavailable("The thread source identity is invalid.".into()))?;
        let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
            .map_err(|_| AppError::Unavailable("Our Git needs sandbox access.".into()))?;
        let provider:Option<String>=sqlx::query_scalar("SELECT p.provider_name FROM provider_connections p JOIN our_git_repositories s ON s.id=p.id JOIN resources r ON r.project_id=s.project_id JOIN projects project ON project.id=s.project_id AND project.org_id=p.org_id WHERE r.id=$1 AND s.id=$2 AND p.tenant_id=$3 AND p.library_id='our-git' AND p.state='active' AND s.full_name=$4 AND p.public_config->>'remote'=$5")
            .bind(thread).bind(id).bind(tenant).bind(&binding.full_name).bind(&binding.remote).fetch_optional(pool).await?;
        if let Some(provider) = provider {
            providers.push(provider);
        }
    }
    Ok(providers)
}

//! Source providers for checked-out repositories that the Thread can still access.
use super::{Provider, bindings, project_source::project_sources_in, thread_sign_in};
use crate::error::{AppError, AppResult};
use uuid::Uuid;

pub(crate) async fn providers_in(
    pool: &sqlx::PgPool,
    thread: Uuid,
    actor: Uuid,
) -> AppResult<Vec<String>> {
    let mut tx = pool.begin().await?;
    let (recorded, _) = bindings::recorded(&mut tx, thread).await?;
    if recorded.is_empty() {
        return Ok(Vec::new());
    }
    let project: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT project_id,org_id FROM resources WHERE id=$1 AND project_id IS NOT NULL AND kind='thread'",
    )
    .bind(thread)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((project, org)) = project else {
        return Ok(Vec::new());
    };
    let live = match project_sources_in(&mut tx, project, org).await {
        Ok(sources) => sources,
        Err(AppError::Unavailable(_)) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let own = thread_sign_in::providers(&mut tx, thread).await?;
    let mut providers = Vec::new();
    let mut github = false;
    for source in live {
        if !recorded
            .iter()
            .any(|r| bindings::same_repository(r, &source.binding))
            || !bindings::allowed_to_attach(&mut tx, thread, project, org, actor, &source.binding)
                .await?
        {
            continue;
        }
        match source.binding.provider {
            Provider::Github => github = true,
            Provider::OurGit => providers.extend(
                own.get(&source.binding.repository_id)
                    .cloned()
                    .or(source.provider_name),
            ),
        }
    }
    tx.commit().await?;
    if github {
        providers.extend(super::github::github_providers_in(pool, thread, actor).await?);
    }
    Ok(providers)
}

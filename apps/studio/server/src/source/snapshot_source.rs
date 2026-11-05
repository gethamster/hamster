//! The source a project snapshot is built from: the project's first repository
//! on its default branch, the provider that lets a build sandbox clone it, and
//! the branch tip Studio observes to start a rebuild.
use super::{Provider, RepositoryBinding};
use crate::error::{AppError, AppResult};
use uuid::Uuid;

/// The recipe a project commits to have a snapshot.
pub(crate) const RECIPE: &str = ".system/sandbox.Dockerfile";

#[derive(Clone, Debug)]
pub(crate) struct SnapshotSource {
    pub binding: RepositoryBinding,
    /// The provider a build sandbox attaches to clone the repository.
    pub provider: String,
    /// The GitHub App installation of a GitHub repository.
    installation: Option<u64>,
}

/// The repository a project's snapshot is built from, if the project has one.
pub(crate) async fn project_source(
    pool: &sqlx::PgPool,
    project: Uuid,
) -> AppResult<Option<SnapshotSource>> {
    let org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_optional(pool)
        .await?;
    let Some(org) = org else {
        return Ok(None);
    };
    let mut tx = pool.begin().await?;
    let selection = super::bindings::project_selection(&mut tx, project, org).await;
    tx.commit().await?;
    let Some(binding) = selection?.into_iter().next() else {
        return Ok(None);
    };
    let (provider, installation) = match binding.provider {
        Provider::Github => {
            let installation: Option<i64> = sqlx::query_scalar(
                "SELECT installation_id FROM project_repositories WHERE project_id=$1 AND repository_id::text=$2",
            )
            .bind(project)
            .bind(&binding.repository_id)
            .fetch_optional(pool)
            .await?;
            (
                crate::github::tokens::repo_provider(project),
                installation.and_then(|id| u64::try_from(id).ok()),
            )
        }
        Provider::OurGit => {
            let id = Uuid::parse_str(&binding.repository_id)
                .map_err(|_| AppError::Unavailable("Invalid Our Git repository.".into()))?;
            let provider: Option<String> = sqlx::query_scalar(
                "SELECT provider_name FROM provider_connections WHERE id=$1 AND library_id='our-git' AND state='active'",
            )
            .bind(id)
            .fetch_optional(pool)
            .await?;
            let Some(provider) = provider else {
                return Ok(None);
            };
            (provider, None)
        }
    };
    Ok(Some(SnapshotSource {
        binding,
        provider,
        installation,
    }))
}

impl SnapshotSource {
    fn github(&self) -> AppResult<(&'static crate::github::app::GitHubApp, u64, u64)> {
        let app = crate::github::app::GitHubApp::configured()?;
        let installation = self
            .installation
            .ok_or_else(|| AppError::Unavailable("No GitHub installation.".into()))?;
        let repository = self
            .binding
            .repository_id
            .parse()
            .map_err(|_| AppError::Unavailable("Invalid GitHub repository.".into()))?;
        Ok((app, installation, repository))
    }

    /// The commit at the tip of the default branch.
    pub(crate) async fn tip(&self) -> AppResult<String> {
        match self.binding.provider {
            Provider::Github => {
                let (app, installation, repository) = self.github()?;
                app.branch_head(
                    installation,
                    repository,
                    &self.binding.full_name,
                    &self.binding.base_branch,
                )
                .await
            }
            Provider::OurGit => {
                let remote = self
                    .binding
                    .remote
                    .as_deref()
                    .ok_or_else(|| AppError::Unavailable("Our Git has no remote.".into()))?;
                super::our_git::merge_tip(remote, &self.binding.base_branch).await
            }
        }
    }

    /// Whether `commit` has a snapshot recipe. Only GitHub is checked without a
    /// clone; an Our Git project starts with a member rebuild or a merge.
    pub(crate) async fn has_recipe(&self, commit: &str) -> AppResult<bool> {
        match self.binding.provider {
            Provider::Github => {
                let (app, installation, repository) = self.github()?;
                app.file_exists(
                    installation,
                    repository,
                    &self.binding.full_name,
                    RECIPE,
                    commit,
                )
                .await
            }
            Provider::OurGit => Ok(false),
        }
    }
}

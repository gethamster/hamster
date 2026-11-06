//! Authorized repositories and default-branch observations for dependency preparation.
use super::{
    Provider, RepositoryBinding,
    bundle::{self, Bundle, Want},
};
use crate::error::{AppError, AppResult};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) struct ProjectSource {
    pub binding: RepositoryBinding,
    /// The GitHub App installation of a GitHub repository.
    installation: Option<u64>,
}

/// Authorized repositories in link order; empty
/// when the project has none (or its Our Git connection is unavailable).
pub(crate) async fn project_sources(
    pool: &sqlx::PgPool,
    project: Uuid,
) -> AppResult<Vec<ProjectSource>> {
    let org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_optional(pool)
        .await?;
    let Some(org) = org else {
        return Ok(Vec::new());
    };
    // Every selected Our Git repository with an active connection, in the order
    // it was linked (an Our Git project selects one today).
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").unwrap_or_default();
    let our_git: Vec<(Uuid, String, String, serde_json::Value, String)> = sqlx::query_as(
        "SELECT s.id,s.full_name,s.base_branch,p.public_config,p.provider_name FROM our_git_repositories s JOIN provider_connections p ON p.id=s.id
         WHERE s.project_id=$1 AND s.selected AND p.state='active' AND p.org_id=$2 AND p.library_id='our-git' AND p.tenant_id=$3
         ORDER BY s.created_at,s.full_name",
    )
    .bind(project)
    .bind(org)
    .bind(&tenant)
    .fetch_all(pool)
    .await?;
    if !our_git.is_empty() {
        return Ok(our_git
            .into_iter()
            .filter_map(|(id, full_name, base_branch, config, _provider)| {
                Some(ProjectSource {
                    binding: RepositoryBinding {
                        provider: Provider::OurGit,
                        repository_id: id.to_string(),
                        full_name,
                        base_branch,
                        remote: Some(config["remote"].as_str()?.to_owned()),
                    },
                    installation: None,
                })
            })
            .collect());
    }
    let mut tx = pool.begin().await?;
    let selection = super::bindings::project_selection(&mut tx, project, org).await;
    tx.commit().await?;
    let selection = selection?;
    let linked: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT repository_id,installation_id FROM project_repositories WHERE project_id=$1 ORDER BY added_at,full_name",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(linked
        .into_iter()
        .filter_map(|(repository, installation)| {
            let binding = selection
                .iter()
                .find(|binding| binding.repository_id == repository.to_string())?;
            Some(ProjectSource {
                binding: binding.clone(),
                installation: u64::try_from(installation).ok(),
            })
        })
        .collect())
}

impl ProjectSource {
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

    /// A bundle of `commit` (else the default branch tip), fetched with
    /// Studio's credential: for GitHub a read-only token narrowed to this
    /// repository, for Our Git the merge token.
    pub(crate) async fn bundle(&self, commit: Option<&str>) -> AppResult<Bundle> {
        let (remote, authorization) = match self.binding.provider {
            Provider::Github => {
                let (app, installation, repository) = self.github()?;
                let token = app.contents_token(installation, &[repository]).await?;
                (
                    format!("https://github.com/{}.git", self.binding.full_name),
                    basic(&token.token),
                )
            }
            Provider::OurGit => (
                self.binding
                    .remote
                    .clone()
                    .ok_or_else(|| AppError::Unavailable("Our Git has no remote.".into()))?,
                format!("Bearer {}", super::git::our_git_token()?),
            ),
        };
        let commits = commit.map(|commit| [commit.to_owned()]);
        let want = match &commits {
            Some(commits) => Want::Commits(commits),
            None => Want::Branch(&self.binding.base_branch),
        };
        bundle::create(&remote, Some(&authorization), want).await
    }
}

/// `Authorization` for git over HTTPS with a GitHub installation token.
fn basic(token: &str) -> String {
    use base64::Engine;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"))
    )
}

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
    /// Project whose Git permissions apply to this repository.
    pub access_project_id: Uuid,
    /// The OpenShell provider attached for an Our Git checkout.
    pub provider_name: Option<String>,
    /// The GitHub App installation of a GitHub repository.
    installation: Option<u64>,
}

/// Current sources of an active project, with Our Git taking precedence.
pub(crate) async fn project_sources(
    pool: &sqlx::PgPool,
    project: Uuid,
) -> AppResult<Vec<ProjectSource>> {
    let mut tx = pool.begin().await?;
    let org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(org) = org else {
        return Ok(Vec::new());
    };
    let sources = project_sources_in(&mut tx, project, org).await?;
    tx.commit().await?;
    Ok(sources)
}

#[derive(sqlx::FromRow)]
struct SourceRow {
    id: String,
    full_name: String,
    base_branch: String,
    remote: Option<String>,
    provider_name: Option<String>,
    installation_id: Option<i64>,
    access_project_id: Uuid,
}

/// Project membership and provider activity are read from one database snapshot.
/// Callers check the actor's authority before exposing or using the results.
pub(crate) async fn project_sources_in(
    tx: &mut sqlx::PgConnection,
    project: Uuid,
    org: Uuid,
) -> AppResult<Vec<ProjectSource>> {
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").unwrap_or_default();
    let rows: Vec<SourceRow> = sqlx::query_as(
        "WITH active_project AS (
           SELECT id FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL
         ), selected AS (
           SELECT r.* FROM our_git_repositories r JOIN active_project a ON a.id=r.project_id
           WHERE r.selected
         )
         SELECT r.id::text AS id,r.full_name,r.base_branch,p.public_config->>'remote' AS remote,
                p.provider_name,NULL::bigint AS installation_id,access.id AS access_project_id,
                r.created_at AS linked_at
         FROM selected r JOIN provider_connections p ON p.id=r.id
         JOIN projects access ON access.id=COALESCE(r.access_project_id,r.project_id) AND access.org_id=$2
         WHERE p.state='active' AND p.org_id=$2 AND p.library_id='our-git' AND p.tenant_id=$3
         UNION ALL
         SELECT r.repository_id::text,r.full_name,COALESCE(r.base_branch,r.default_branch),
                NULL::text,NULL::text,r.installation_id,a.id,r.added_at
         FROM project_repositories r JOIN active_project a ON a.id=r.project_id
         WHERE r.org_id=$2 AND NOT EXISTS(SELECT 1 FROM selected)
         ORDER BY linked_at,full_name,id",
    )
    .bind(project)
    .bind(org)
    .bind(tenant)
    .fetch_all(&mut *tx)
    .await?;
    rows.into_iter()
        .map(|row| {
            let (provider, installation) = match row.installation_id {
                Some(id) => (
                    Provider::Github,
                    Some(u64::try_from(id).map_err(|_| {
                        AppError::Unavailable("Studio cannot use the saved GitHub connection. Reconnect GitHub in Settings.".into())
                    })?),
                ),
                None if row.remote.is_some() => (Provider::OurGit, None),
                None => return Err(AppError::Unavailable("This Our Git repository has no remote address. Reconnect the source in Settings.".into())),
            };
            Ok(ProjectSource {
                binding: RepositoryBinding {
                    provider,
                    repository_id: row.id,
                    full_name: row.full_name,
                    base_branch: row.base_branch,
                    remote: row.remote,
                },
                installation,
                access_project_id: row.access_project_id,
                provider_name: row.provider_name,
            })
        })
        .collect()
}

impl ProjectSource {
    fn github(&self) -> AppResult<(&'static crate::github::app::GitHubApp, u64, u64)> {
        let app = crate::github::app::GitHubApp::configured()?;
        let installation = self.installation.ok_or_else(|| {
            AppError::Unavailable(
                "GitHub is not connected to this project. Connect GitHub in Settings.".into(),
            )
        })?;
        let repository = self.binding.repository_id.parse().map_err(|_| {
            AppError::Unavailable(
                "Studio cannot use the saved GitHub connection. Reconnect GitHub in Settings."
                    .into(),
            )
        })?;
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
                    .ok_or_else(|| AppError::Unavailable("This Our Git repository has no remote address. Reconnect the source in Settings.".into()))?;
                super::our_git::merge_tip(remote, &self.binding.base_branch).await
            }
        }
    }

    /// A bundle of `commit` (else the default branch tip), fetched with
    /// Studio's credential: for GitHub a read-only token narrowed to this
    /// repository, for Our Git the merge token.
    pub(crate) async fn bundle(&self, commit: Option<&str>) -> AppResult<Bundle> {
        let (remote, authorization) = match self.binding.provider {
            Provider::Github => self.read_only_origin().await?,
            Provider::OurGit => (
                self.binding
                    .remote
                    .clone()
                    .ok_or_else(|| AppError::Unavailable("This Our Git repository has no remote address. Reconnect the source in Settings.".into()))?,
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

    /// A read-only credential for one authorized source. Keep the header server-side.
    pub(crate) async fn read_only_origin(&self) -> AppResult<(String, String)> {
        match self.binding.provider {
            Provider::Github => {
                let (app, installation, repository) = self.github()?;
                let token = app.contents_token(installation, &[repository]).await?;
                Ok((
                    format!("https://github.com/{}.git", self.binding.full_name),
                    basic(&token.token),
                ))
            }
            Provider::OurGit => {
                let remote = self
                    .binding
                    .remote
                    .clone()
                    .ok_or_else(|| AppError::Unavailable("This Our Git repository has no remote address. Reconnect the source in Settings.".into()))?;
                let token = studio_core::env::var("STUDIO_OUR_GIT_READ_TOKEN").map_err(|_| {
                    AppError::Unavailable("Our Git read access is not configured.".into())
                })?;
                Ok((remote, format!("Bearer {token}")))
            }
        }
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

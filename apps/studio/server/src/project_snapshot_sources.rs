//! The source of a running snapshot build, for the lifecycle owner.
//!
//! A build sandbox on hosted Kata cannot hold a source credential, so the
//! owner asks Studio for each repository (and each private git dependency) as
//! a git bundle and copies it into the sandbox. Studio serves only a project
//! with a build or trial the owner claimed and that is still running, only
//! the project's own repositories, and git dependencies only with the access
//! the build sandbox had before (the project's GitHub repositories and public
//! repositories).
use super::hex;
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router, body::Body, extract::State, http::HeaderMap, response::Response, routing::post,
};
use serde::Deserialize;
use uuid::Uuid;

/// The most commits of one git dependency a request names.
const MAX_COMMITS: usize = 64;
/// The size of each chunk Studio streams.
const CHUNK: usize = 256 * 1024;

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/internal/project-snapshots/source", post(source_route))
}

/// One repository of the project (at `commit`, else its default branch tip),
/// or one GitHub git dependency at some commits.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceRequest {
    pub project_id: Uuid,
    #[serde(default)]
    pub repository_id: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub dependency: Option<Dependency>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    /// `<owner>/<name>` on GitHub.
    pub repository: String,
    pub commits: Vec<String>,
}

fn github_name(value: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty()
            && part.len() <= 100
            && !part.starts_with('.')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    };
    value
        .split_once('/')
        .is_some_and(|(owner, name)| part(owner) && part(name))
}

impl SourceRequest {
    fn validate(&self) -> AppResult<()> {
        let valid = match (&self.repository_id, &self.dependency) {
            (Some(repository), None) => {
                !repository.is_empty()
                    && repository.len() <= 64
                    && self.commit.as_deref().is_none_or(|c| hex(c, &[40, 64]))
            }
            (None, Some(dependency)) => {
                self.commit.is_none()
                    && github_name(&dependency.repository)
                    && !dependency.commits.is_empty()
                    && dependency.commits.len() <= MAX_COMMITS
                    && dependency.commits.iter().all(|c| hex(c, &[40]))
            }
            _ => false,
        };
        valid.then_some(()).ok_or_else(|| {
            AppError::Invalid(
                "Name one repository (with an optional full commit) or one GitHub dependency with full commits.".into(),
            )
        })
    }
}

/// Whether the project has a build or trial that the owner claimed and that
/// is still running.
pub(crate) async fn claimed(pool: &sqlx::PgPool, project: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_snapshots WHERE project_id=$1 AND build_status='building')
             OR EXISTS(SELECT 1 FROM project_snapshot_trials WHERE project_id=$1 AND status='building')",
    )
    .bind(project)
    .fetch_one(pool)
    .await?)
}

async fn source_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<SourceRequest>,
) -> AppResult<Response> {
    agent_access::owner_auth(&state, &headers).await?;
    input.validate()?;
    if !claimed(&state.pool, input.project_id).await? {
        return Err(AppError::Forbidden);
    }
    let sources = crate::source::project_sources(&state.pool, input.project_id).await?;
    let bundle = match (&input.repository_id, &input.dependency) {
        (Some(repository), _) => {
            sources
                .iter()
                .find(|source| source.binding.repository_id == *repository)
                .ok_or(AppError::NotFound)?
                .bundle(input.commit.as_deref())
                .await?
        }
        (None, Some(dependency)) => {
            crate::source::dependency_bundle(&sources, &dependency.repository, &dependency.commits)
                .await?
        }
        (None, None) => return Err(AppError::NotFound),
    };
    stream(bundle).await
}

/// Streams the bundle file; the bundle (and its temporary directory) lives
/// until the stream ends.
async fn stream(bundle: crate::source::Bundle) -> AppResult<Response> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(bundle.path())
        .await
        .map_err(|e| AppError::Internal(e.into()))?;
    let (size, commits) = (bundle.size, bundle.commits.join(","));
    let body = futures::stream::try_unfold((file, bundle), |(mut file, bundle)| async move {
        let mut chunk = vec![0; CHUNK];
        let read = file.read(&mut chunk).await?;
        if read == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        chunk.truncate(read);
        Ok(Some((axum::body::Bytes::from(chunk), (file, bundle))))
    });
    Response::builder()
        .header("content-type", "application/x-git-bundle")
        .header("content-length", size)
        .header("x-source-commits", commits)
        .header("cache-control", "no-store")
        .body(Body::from_stream(body))
        .map_err(|error| AppError::Internal(error.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> AppResult<()> {
        serde_json::from_value::<SourceRequest>(value)
            .map_err(|e| AppError::Invalid(e.to_string()))?
            .validate()
    }

    #[test]
    fn a_request_names_one_repository_or_one_dependency() {
        let project = Uuid::nil();
        let sha = "a".repeat(40);
        assert!(parse(json!({"projectId": project, "repositoryId": "42"})).is_ok());
        assert!(parse(json!({"projectId": project, "repositoryId": "42", "commit": sha})).is_ok());
        assert!(
            parse(
                json!({"projectId": project, "dependency": {"repository": "o/n", "commits": [sha]}})
            )
            .is_ok()
        );
        for refused in [
            json!({"projectId": project}),
            json!({"projectId": project, "repositoryId": "42", "commit": "main"}),
            json!({"projectId": project, "repositoryId": "42", "dependency": {"repository": "o/n", "commits": [sha]}}),
            json!({"projectId": project, "dependency": {"repository": "o/n", "commits": []}}),
            json!({"projectId": project, "dependency": {"repository": "../n", "commits": [sha]}}),
            json!({"projectId": project, "dependency": {"repository": "o/n", "commits": ["HEAD"]}}),
            json!({"projectId": project, "dependency": {"repository": "o/n", "commits": [sha]}, "commit": sha}),
        ] {
            assert!(parse(refused.clone()).is_err(), "{refused}");
        }
    }
}

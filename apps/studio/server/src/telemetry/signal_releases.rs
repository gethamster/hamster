//! Read release evidence for the exact approved revisions of an incident's thread.
use crate::{
    AppState,
    error::{AppError, AppResult},
    managed_releases::client::Client,
    source::{Provider, RepositoryBinding, require_our_git_access},
};
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::{Value, json};
use uuid::Uuid;

#[cfg(test)]
#[path = "signal_releases_tests.rs"]
mod tests;
pub mod watch;

#[derive(sqlx::FromRow)]
struct SourceRevision {
    repository_id: String,
    our_git_repository: Option<Uuid>,
    branch_ref: String,
    commit_sha: String,
    tree_sha: String,
}

#[derive(Deserialize)]
struct Build {
    id: String,
    state: String,
    source: BuildSource,
    configuration: Configuration,
    /// What a release check reported on this build, one per deployment target
    /// (`releases-check-results`, level 1). Absent on a build no check reported on, and from a
    /// Releases that does not keep them.
    #[serde(default)]
    check_results: Vec<CheckResult>,
    /// Unix seconds, when Releases recorded them. They order two builds of one merge.
    #[serde(default)]
    queued_at: Option<i64>,
    #[serde(default)]
    finished_at: Option<i64>,
}

/// The fields of `contracts/v1/release-check-result.schema.json` the watcher tells a thread.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct CheckResult {
    deployment_target: String,
    status: String,
    #[serde(default)]
    step: Option<String>,
    #[serde(default = "one")]
    runs: u64,
}

fn one() -> u64 {
    1
}

#[derive(Deserialize)]
struct BuildSource {
    tenant_id: String,
    project_id: String,
    repository_id: String,
    branch_ref: String,
    commit_sha: String,
    tree_sha: String,
}

#[derive(Deserialize)]
struct Configuration {
    mode: Mode,
    #[serde(default)]
    environment: String,
    publication: Option<IgnoredAny>,
    deployment: Option<IgnoredAny>,
    preparation: Option<IgnoredAny>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Publish,
    Deploy,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct BuildDetail {
    build: Build,
    result: Option<BuildResult>,
    actions: Vec<Action>,
    publications: Vec<Publication>,
}

#[derive(Deserialize)]
struct BuildResult {
    outcome: Outcome,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Succeeded {
        artifacts: Vec<Artifact>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct Action {
    build_id: String,
    phase: String,
    state: String,
    artifacts: Vec<Artifact>,
}

#[derive(Deserialize)]
struct Publication {
    tenant_id: String,
    project_id: String,
    build_id: String,
    destination_id: String,
    state: String,
    artifacts: Vec<PublishedArtifact>,
}

#[derive(Deserialize)]
struct PublishedArtifact {
    destination_id: String,
    sha256: String,
    size: u64,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Artifact {
    name: String,
    sha256: String,
    #[serde(skip_serializing)]
    size: u64,
}

#[derive(Serialize)]
pub(super) struct ReleaseEvidence {
    build_id: String,
    commit_sha: String,
    artifacts: Vec<Artifact>,
    stage: &'static str,
}

pub(super) struct ThreadEvidence {
    pub fix_merge_commit: Option<String>,
    pub fix_merge_unavailable: bool,
    pub releases: AppResult<Vec<ReleaseEvidence>>,
}

/// Project-scoped, read-only projection. The browser gets identities, never release configuration.
pub(super) async fn for_thread(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    environment: &str,
) -> AppResult<ThreadEvidence> {
    state.authz.check(actor, org, project, "read").await?;
    state.authz.check(actor, org, thread, "read").await?;
    let binding: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT p.backend_tenant_id,p.backend_project_id FROM projects p JOIN resources r
         ON r.project_id=p.id AND r.org_id=p.org_id AND r.kind='thread'
         WHERE p.org_id=$1 AND p.id=$2 AND r.id=$3",
    )
    .bind(org)
    .bind(project)
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let Some((tenant, backend)) = binding else {
        return Err(AppError::NotFound);
    };

    let client = match (tenant, backend) {
        (Some(tenant), Some(backend)) => Client::configured(org, &tenant, &backend),
        (None, None) => Client::configured(org, &org.to_string(), &project.to_string()),
        _ => Ok(None),
    };

    let revisions = thread_revisions(state, org, project, thread).await;
    let mut fix_merge_unavailable = revisions.is_err();
    let fix_merge_commit = match revisions.as_deref() {
        Ok([revision]) => match readable_fix_merge(state, actor, org, project, revision).await {
            Ok(commit) => commit,
            Err(error) => {
                tracing::warn!(%error, %thread, "Incident fix merge access unavailable");
                fix_merge_unavailable = true;
                None
            }
        },
        _ => None,
    };
    let releases = match (client, revisions) {
        (Ok(None), revisions) => {
            if let Err(error) = revisions {
                tracing::warn!(%error, %thread, "Incident fix merge verification unavailable");
            }
            Ok(Vec::new())
        }
        (Err(error), _) | (_, Err(error)) => Err(error),
        (Ok(Some(client)), Ok(revisions)) => stream::iter(revisions)
            .map(|revision| {
                let client = &client;
                async move { for_revision(client, &revision, environment).await }
            })
            .buffered(4)
            .try_collect::<Vec<Vec<ReleaseEvidence>>>()
            .await
            .map(|batches| batches.into_iter().flatten().collect()),
    };
    Ok(ThreadEvidence {
        fix_merge_commit,
        fix_merge_unavailable,
        releases,
    })
}

async fn readable_fix_merge(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    revision: &SourceRevision,
) -> AppResult<Option<String>> {
    if let Some(repository) = revision.our_git_repository {
        match require_our_git_access(state, actor, org, project, repository, "git_read").await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(Some(revision.commit_sha.clone()))
}

async fn thread_revisions(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<SourceRevision>> {
    let mut revisions = approved_our_git(state, project, thread).await?;
    if let Some(revision) = approved_github(state, org, project, thread).await? {
        revisions.push(revision);
    }
    Ok(revisions)
}

/// The change that shipped `revisions`, or `status: unknown`.
///
/// Verified only when every revision is one thread's approved Our Git merge:
/// the submission, the ledger row, the commit, and the tree. A nearby merge,
/// a GitHub row, or the incident's later thread is not a substitute.
pub(super) async fn shipping_change(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    revisions: &[String],
) -> AppResult<Value> {
    let revisions: Vec<String> = revisions
        .iter()
        .filter(|revision| is_source_revision(revision))
        .cloned()
        .collect();
    if revisions.is_empty() {
        return Ok(json!({"status": "unknown"}));
    }
    let rows: Vec<Shipped> = sqlx::query_as(&format!(
        "SELECT r.commit_sha,s.repository_id,s.thread_id,t.brief FROM {APPROVED_OUR_GIT}
         JOIN workspace_threads t ON t.id=s.thread_id
         WHERE {APPROVED_OUR_GIT_IN_PROJECT} AND r.commit_sha=ANY($2)"
    ))
    .bind(project)
    .bind(&revisions)
    .fetch_all(&state.pool)
    .await?;
    let mut chosen: Option<(Uuid, String)> = None;
    for revision in &revisions {
        let mut matched: Vec<(Uuid, String)> = Vec::new();
        for row in &rows {
            if row.commit_sha != *revision {
                continue;
            }
            if !matched.iter().any(|(id, _)| *id == row.thread_id) {
                matched.push((row.thread_id, row.brief.clone()));
            }
        }
        let (thread, rationale) = match matched.as_slice() {
            [(thread, rationale)] => (*thread, rationale.clone()),
            _ => return Ok(json!({"status": "unknown"})),
        };
        if chosen.as_ref().is_some_and(|(id, _)| *id != thread) {
            return Ok(json!({"status": "unknown"}));
        }
        chosen = Some((thread, rationale));
    }
    let Some((thread, rationale)) = chosen else {
        return Ok(json!({"status": "unknown"}));
    };
    if crate::signal_discovery::visible_thread(state, actor, org, Some(thread)).await?
        != Some(thread)
    {
        return Ok(json!({"status": "unknown"}));
    }
    // Check every matching repository, including duplicate matches for the same thread.
    // Filtering denied matches out would turn an incomplete association into a verified one.
    let repositories: std::collections::BTreeSet<_> =
        rows.iter().map(|row| row.repository_id).collect();
    for repository in repositories {
        match require_our_git_access(state, actor, org, project, repository, "git_read").await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => {
                return Ok(json!({"status": "unknown"}));
            }
            Err(error) => return Err(error),
        }
    }

    Ok(json!({
        "status": "verified",
        "thread_id": thread,
        "commit": revisions[0],
        "rationale": rationale,
    }))
}

/// When `thread`'s newest approved Our Git merge landed, if each of `revisions` is a merge
/// recorded earlier on that merge's repository and branch, so none of them carries it.
pub(super) async fn merged_before_fix(
    state: &AppState,
    project: Uuid,
    thread: Uuid,
    revisions: &[String],
) -> AppResult<Option<chrono::DateTime<chrono::Utc>>> {
    if revisions.is_empty()
        || !revisions
            .iter()
            .all(|revision| is_source_revision(revision))
    {
        return Ok(None);
    }
    let mut revisions = revisions.to_vec();
    revisions.sort();
    revisions.dedup();
    Ok(sqlx::query_scalar(&format!(
        "WITH fix AS (
           SELECT r.repository_id,r.branch_ref,r.merged_at FROM {APPROVED_OUR_GIT}
           WHERE {APPROVED_OUR_GIT_IN_PROJECT} AND s.thread_id=$2
           ORDER BY r.merged_at DESC,r.id LIMIT 1)
         SELECT fix.merged_at FROM fix WHERE (
           SELECT count(DISTINCT m.commit_sha) FROM source_merged_revisions m
           WHERE m.project_id=$1 AND m.repository_id=fix.repository_id
             AND m.branch_ref=fix.branch_ref AND m.merged_at<fix.merged_at
             AND m.commit_sha=ANY($3)) = cardinality($3::text[])"
    ))
    .bind(project)
    .bind(thread)
    .bind(&revisions)
    .fetch_optional(&state.pool)
    .await?)
}

/// A full Git object name, SHA-1 or SHA-256 hex. Release names and other labels are not.
pub(crate) fn is_source_revision(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// An approved Our Git merge: the merged submission, its ledger row, the commit, and the
/// tree. The one rule both release readers share.
const APPROVED_OUR_GIT: &str = "source_submissions s JOIN source_merged_revisions r
    ON r.project_id=s.project_id AND r.provider='our_git' AND r.repository_id=s.repository_id::text
    AND r.approval_reference='our_git:' || s.id::text AND r.commit_sha=s.merge_sha AND r.tree_sha=s.tree_sha";
/// `APPROVED_OUR_GIT` rows of project `$1`.
const APPROVED_OUR_GIT_IN_PROJECT: &str =
    "s.project_id=$1 AND s.state='merged' AND s.approved_by IS NOT NULL";

#[derive(sqlx::FromRow)]
struct Shipped {
    commit_sha: String,
    repository_id: Uuid,
    thread_id: Uuid,
    brief: String,
}

async fn approved_our_git(
    state: &AppState,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<SourceRevision>> {
    Ok(sqlx::query_as(&format!(
        "SELECT r.repository_id,s.repository_id AS our_git_repository,r.branch_ref,r.commit_sha,r.tree_sha
         FROM {APPROVED_OUR_GIT}
         WHERE {APPROVED_OUR_GIT_IN_PROJECT} AND s.thread_id=$2
         ORDER BY r.merged_at DESC,r.id LIMIT 20"
    ))
    .bind(project)
    .bind(thread)
    .fetch_all(&state.pool)
    .await?)
}

async fn approved_github(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Option<SourceRevision>> {
    let binding: Option<(String, sqlx::types::Json<Vec<RepositoryBinding>>)> = sqlx::query_as(
        "SELECT w.progress,b.repositories FROM team_work w JOIN thread_source_bindings b
         ON b.thread_id=w.thread_id AND b.project_id=w.project_id
         WHERE w.org_id=$1 AND w.project_id=$2 AND w.thread_id=$3 AND w.progress LIKE '%/pull/%'",
    )
    .bind(org)
    .bind(project)
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let Some((progress, sqlx::types::Json(bindings))) = binding else {
        return Ok(None);
    };
    let repositories = bindings
        .iter()
        .filter(|b| b.provider == Provider::Github)
        .map(|b| b.full_name.clone())
        .collect::<Vec<_>>();
    let Some(url) = crate::team_work::delivery_pull_request(&progress, &repositories) else {
        return Ok(None);
    };
    let (repository, reference, commit) =
        match crate::source::github_thread_merge(state, org, project, thread, &url).await {
            Ok(Some(merge)) => merge,
            Ok(None) | Err(AppError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
    let Some(bound) = bindings
        .iter()
        .find(|b| b.provider == Provider::Github && b.repository_id == repository)
    else {
        return Ok(None);
    };
    Ok(sqlx::query_as(
        "SELECT repository_id,NULL::uuid AS our_git_repository,branch_ref,commit_sha,tree_sha
         FROM source_merged_revisions
         WHERE project_id=$1 AND provider='github' AND repository_id=$2 AND branch_ref=$3
         AND approval_reference=$4 AND commit_sha=$5",
    )
    .bind(project)
    .bind(repository)
    .bind(format!("refs/heads/{}", bound.base_branch))
    .bind(reference)
    .bind(commit)
    .fetch_optional(&state.pool)
    .await?)
}

async fn for_revision(
    client: &Client,
    revision: &SourceRevision,
    environment: &str,
) -> AppResult<Vec<ReleaseEvidence>> {
    let builds: Vec<Build> = serde_json::from_value(
        client
            .get_query(
                &["builds"],
                &[
                    ("source_commit", &revision.commit_sha),
                    ("environment", environment),
                    ("limit", "20"),
                ],
            )
            .await?,
    )
    .map_err(|_| invalid_receipt())?;
    let evidence: Vec<Option<ReleaseEvidence>> = stream::iter(
        builds
            .into_iter()
            .filter(|build| build.matches(&client.tenant, &client.project, revision, environment)),
    )
    .map(|build| async move {
        let detail: BuildDetail =
            serde_json::from_value(client.get_segments(&["builds", &build.id]).await?)
                .map_err(|_| invalid_receipt())?;
        if detail.build.id != build.id
            || !detail
                .build
                .matches(&client.tenant, &client.project, revision, environment)
        {
            return Err(invalid_receipt());
        }
        Ok(detail.release())
    })
    .buffered(4)
    .try_collect()
    .await?;
    Ok(evidence.into_iter().flatten().collect())
}

fn invalid_receipt() -> AppError {
    AppError::Unavailable("Managed Releases returned invalid release evidence.".into())
}

impl Build {
    fn matches(
        &self,
        tenant: &str,
        project: &str,
        revision: &SourceRevision,
        environment: &str,
    ) -> bool {
        self.state == "succeeded"
            && digest(&self.id)
            && matches!(self.configuration.mode, Mode::Publish | Mode::Deploy)
            && self.configuration.preparation.is_none()
            && self.configuration.environment == environment
            && self.source.tenant_id == tenant
            && self.source.project_id == project
            && self.source.repository_id == revision.repository_id
            && self.source.branch_ref == revision.branch_ref
            && self.source.commit_sha == revision.commit_sha
            && self.source.tree_sha == revision.tree_sha
    }
}

impl BuildDetail {
    fn release(self) -> Option<ReleaseEvidence> {
        let Outcome::Succeeded { mut artifacts } = self.result?.outcome else {
            return None;
        };
        if artifacts.is_empty() || artifacts.iter().any(|artifact| !digest(&artifact.sha256)) {
            return None;
        }
        artifacts.sort();
        let action_succeeded = |phase| {
            self.actions.iter().any(|action| {
                action.build_id == self.build.id
                    && action.phase == phase
                    && action.state == "succeeded"
                    && sorted(action.artifacts.iter()) == sorted(artifacts.iter())
            })
        };
        let stage = match self.build.configuration.mode {
            Mode::Deploy
                if self.build.configuration.deployment.is_some()
                    && action_succeeded("deployment") =>
            {
                "deployed"
            }
            Mode::Publish if self.build.configuration.publication.is_some() => {
                if !action_succeeded("publication") {
                    return None;
                }
                "published"
            }
            Mode::Publish
                if self
                    .publications
                    .iter()
                    .any(|receipt| receipt.matches(&self.build, &artifacts)) =>
            {
                "published"
            }
            _ => return None,
        };
        Some(ReleaseEvidence {
            build_id: self.build.id,
            commit_sha: self.build.source.commit_sha,
            artifacts,
            stage,
        })
    }
}

impl Publication {
    fn matches(&self, build: &Build, artifacts: &[Artifact]) -> bool {
        self.state == "succeeded"
            && self.build_id == build.id
            && self.tenant_id == build.source.tenant_id
            && self.project_id == build.source.project_id
            && self
                .artifacts
                .iter()
                .all(|artifact| artifact.destination_id == self.destination_id)
            && sorted(self.artifacts.iter().map(|a| (&a.sha256, a.size)))
                == sorted(artifacts.iter().map(|a| (&a.sha256, a.size)))
    }
}

fn sorted<T: Ord>(items: impl Iterator<Item = T>) -> Vec<T> {
    let mut items: Vec<T> = items.collect();
    items.sort();
    items
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

//! Project snapshot trials: build and check a project's snapshot from one of
//! its repositories at an exact commit, optionally with an uploaded recipe in
//! place of that repository's `.system/sandbox.Containerfile`, without serving it.
//!
//! A trial runs the build pipeline of a real snapshot (the other repositories
//! at their default-branch heads, the offline checks) and records only passed
//! or failed with the log tail. It is never pushed and never changes the
//! project's snapshot record. One trial per project is requested or building at
//! a time, and a project starts at most [`TRIALS_PER_HOUR`] an hour.
//!
//! An uploaded recipe must pass the shared recipe check (`system-sandbox-recipe`,
//! the check `system-agent recipe check` runs) before a trial is queued; the
//! member route refuses it with the check's report.
//!
//! Members request and read trials with project `approve` and `read`
//! (`POST/GET …/projects/{project}/snapshots/trials[/{id}]`). Delivery reaches
//! [`start`] and [`get`] through the thread operation `team.snapshot_trial`,
//! bound to its thread's project. Only the lifecycle owner claims and records.
use crate::{
    AppState, agent_access,
    auth::CurrentUser,
    error::{AppError, AppResult},
    project_snapshots::{
        BUILD_LEASE_MINUTES, ClaimRequest, SnapshotRuntime, SourceRecord, hex, require_project,
        sources_json, tail,
    },
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{self, post},
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// How many trials one project may request an hour.
pub const TRIALS_PER_HOUR: i64 = 10;
/// How many times a trial may be claimed (the first time and after expired leases).
pub const MAX_ATTEMPTS: i32 = 3;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/projects/{project}/snapshots/trials",
            post(member_request),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/snapshots/trials/{id}",
            routing::get(member_read),
        )
        .route("/internal/project-snapshot-trials/claim", post(claim_route))
        .route(
            "/internal/project-snapshot-trials/{id}/record",
            post(record_route),
        )
}

/// A trial to start, from a member (body of the member route) or from Delivery
/// (the thread operation `team.snapshot_trial`, which also names the thread).
/// An empty `repository_id` means the project's only repository; without a
/// commit the repository's default-branch head is used; a recipe replaces the
/// repository's committed one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrialRequest {
    pub project: Uuid,
    pub runtime: String,
    pub repository_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipe: Option<String>,
    pub requested_by: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<Uuid>,
}

/// The member route's body.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MemberBody {
    runtime: SnapshotRuntime,
    #[serde(default)]
    repository_id: Option<String>,
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    recipe: Option<String>,
}

/// The API shape of a trial row.
fn view(row: &Value) -> Value {
    json!({
        "id": row["id"], "status": row["status"], "runtime": row["runtime"],
        "repositoryId": row["repository_id"], "commit": row["source_commit"],
        "recipeSource": row["recipe_source"], "recipeSha256": row["recipe_sha256"],
        "logTail": row["log_tail"], "requestedAt": row["requested_at"],
        "startedAt": row["started_at"], "finishedAt": row["finished_at"],
    })
}

/// The columns a trial view reads (never the recipe bytes).
const COLUMNS: &str = "id,project_id,status,runtime,repository_id,source_commit,recipe_source,recipe_sha256,log_tail,requested_at,started_at,finished_at";

/// Start a trial; returns `{"trial": {...}}`. 409 while another trial of the
/// project is requested or building; 429 over ten an hour per project.
pub(crate) async fn start(state: &AppState, input: TrialRequest) -> AppResult<Value> {
    let pool = &state.pool;
    let project = input.project;
    let runtime = SnapshotRuntime::parse(&input.runtime)
        .ok_or_else(|| AppError::Invalid("runtime must be standard or docker.".into()))?;
    crate::project_snapshots::require_reported(runtime)?;
    let recipe = match &input.recipe {
        Some(recipe) => {
            crate::project_recipes::validate_upload(recipe)?;
            if let Some(report) = refused_upload(recipe) {
                return Err(AppError::Invalid(format!(
                    "The recipe check refused this recipe; fix it before a trial build.\n{}",
                    system_sandbox_recipe::human(&report)
                )));
            }
            Some(recipe.as_bytes().to_vec())
        }
        None => None,
    };
    if let Some(commit) = &input.commit
        && !hex(commit, &[40, 64])
    {
        return Err(AppError::Invalid(
            "Name a full lowercase commit hash.".into(),
        ));
    }
    let sources = crate::source::project_sources(pool, project).await?;
    let source = match input.repository_id.as_str() {
        "" if sources.len() == 1 => sources.first(),
        "" => None,
        id => sources
            .iter()
            .find(|source| source.binding.repository_id == id),
    }
    .ok_or_else(|| AppError::Invalid("Choose one of the project's linked repositories.".into()))?;
    expire_stale(pool, project).await?;
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM project_snapshot_trials WHERE project_id=$1 AND requested_at > now() - interval '1 hour'",
    )
    .bind(project)
    .fetch_one(pool)
    .await?;
    if recent >= TRIALS_PER_HOUR {
        return Err(AppError::TooMany(
            "This project has requested ten snapshot trials in the last hour. Try again later."
                .into(),
        ));
    }
    let commit = match &input.commit {
        Some(commit) => commit.clone(),
        None => source.tip().await?,
    };
    let sha = recipe
        .as_ref()
        .map(|bytes| hex::encode(Sha256::digest(bytes)));
    let inserted: Result<Value, sqlx::Error> = sqlx::query_scalar(&format!(
        "WITH t AS (INSERT INTO project_snapshot_trials(project_id,runtime,repository_id,source_commit,recipe_source,recipe_sha256,recipe,requested_by,thread_id)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING {COLUMNS}) SELECT to_jsonb(t) FROM t"
    ))
    .bind(project)
    .bind(runtime.as_str())
    .bind(&source.binding.repository_id)
    .bind(&commit)
    .bind(if recipe.is_some() { "upload" } else { "repo" })
    .bind(&sha)
    .bind(&recipe)
    .bind(input.requested_by)
    .bind(input.thread)
    .fetch_one(pool)
    .await;
    match inserted {
        Ok(row) => Ok(json!({ "trial": view(&row) })),
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Err(
            AppError::Conflict("A snapshot trial is already running for this project.".into()),
        ),
        Err(error) => Err(error.into()),
    }
}

/// The shared recipe check of an uploaded recipe. Studio has no checkout, so only
/// the recipe itself is checked (the trial build applies the same recipe-only
/// check). `Some(report)` when the check found errors.
pub(crate) fn refused_upload(recipe: &str) -> Option<system_sandbox_recipe::Report> {
    let report = system_sandbox_recipe::check(recipe.as_bytes(), None);
    (!report.ok).then_some(report)
}

/// A member's "Add to repository": trial `id` of `project` passed for
/// `repository_id` with exactly this uploaded recipe.
pub(crate) async fn require_passed_upload(
    state: &AppState,
    project: Uuid,
    id: Uuid,
    repository_id: &str,
    recipe: &str,
) -> AppResult<()> {
    let refused = || {
        AppError::Invalid(
            "Add a recipe only after its trial build passed, unchanged, for this repository."
                .into(),
        )
    };
    let trial = match get(state, project, id).await {
        Ok(found) => found["trial"].clone(),
        Err(AppError::NotFound) => return Err(refused()),
        Err(error) => return Err(error),
    };
    let sha = hex::encode(Sha256::digest(recipe.as_bytes()));
    let passed = trial["status"] == "passed"
        && trial["recipeSource"] == "upload"
        && trial["repositoryId"] == repository_id
        && trial["recipeSha256"] == sha.as_str();
    if passed { Ok(()) } else { Err(refused()) }
}

/// Fail this project's trials that no builder will finish, so they stop
/// blocking new ones: requested for over an hour (no builder claimed them), or
/// building past their lease with no attempts left or for many leases.
async fn expire_stale(pool: &sqlx::PgPool, project: Uuid) -> AppResult<()> {
    sqlx::query(
        "UPDATE project_snapshot_trials SET status='failed',finished_at=now(),
           log_tail=CASE WHEN status='requested'
             THEN 'Expired: no snapshot builder claimed this trial within an hour.'
             ELSE 'Expired: the snapshot builder did not record a result before its lease ended.' END
         WHERE project_id=$1 AND (
           (status='requested' AND requested_at < now() - interval '1 hour')
           OR (status='building' AND (
             (attempts >= $3 AND started_at < now() - make_interval(mins => $2))
             OR started_at < now() - make_interval(mins => $2 * $3))))",
    )
    .bind(project)
    .bind(BUILD_LEASE_MINUTES)
    .bind(MAX_ATTEMPTS)
    .execute(pool)
    .await?;
    Ok(())
}

/// Read a trial of `project`; returns `{"trial": {...}}`.
pub(crate) async fn get(state: &AppState, project: Uuid, id: Uuid) -> AppResult<Value> {
    let pool = &state.pool;
    let row: Option<Value> = sqlx::query_scalar(&format!(
        "SELECT to_jsonb(t) FROM (SELECT {COLUMNS} FROM project_snapshot_trials WHERE id=$1 AND project_id=$2) t"
    ))
    .bind(id)
    .bind(project)
    .fetch_optional(pool)
    .await?;
    row.map(|row| json!({ "trial": view(&row) }))
        .ok_or(AppError::NotFound)
}

/// Claim the oldest queued trial on one of the owner's runtimes, or one whose
/// lease expired, in one locked update.
pub async fn claim(pool: &sqlx::PgPool, input: &ClaimRequest) -> AppResult<Value> {
    input.validate()?;
    // A trial on a runtime the owner does not report would wait forever.
    for runtime in ["standard", "docker"] {
        if !input.names().contains(&runtime) {
            sqlx::query(
                "UPDATE project_snapshot_trials SET status='failed',finished_at=now(),log_tail=$2
                 WHERE runtime=$1 AND status='requested'",
            )
            .bind(runtime)
            .bind(crate::project_snapshots::absent_runtime(runtime))
            .execute(pool)
            .await?;
        }
    }
    let row: Option<Value> = sqlx::query_scalar(
        "WITH c AS (SELECT id FROM project_snapshot_trials
               WHERE runtime = ANY($1) AND (status='requested'
                 OR (status='building' AND attempts < $3 AND started_at < now() - make_interval(mins => $2)))
               ORDER BY requested_at LIMIT 1 FOR UPDATE SKIP LOCKED),
         t AS (UPDATE project_snapshot_trials s SET status='building',started_at=now(),finished_at=NULL,log_tail=NULL,attempts=s.attempts+1
               FROM c WHERE s.id=c.id RETURNING s.*)
         SELECT to_jsonb(t) FROM t",
    )
    .bind(input.names())
    .bind(BUILD_LEASE_MINUTES)
    .bind(MAX_ATTEMPTS)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(json!({"claim": null}));
    };
    let project: Uuid = serde_json::from_value(row["project_id"].clone())
        .map_err(|error| AppError::Internal(error.into()))?;
    let organization: Uuid = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_one(pool)
        .await?;
    let id: Uuid = serde_json::from_value(row["id"].clone())
        .map_err(|error| AppError::Internal(error.into()))?;
    let started_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(row["started_at"].clone())
            .map_err(|error| AppError::Internal(error.into()))?;
    let recipe: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT recipe FROM project_snapshot_trials WHERE id=$1")
            .bind(id)
            .fetch_one(pool)
            .await?;
    // An unreadable source is a failed trial, not a trial without a repository.
    let sources = match crate::source::project_sources(pool, project).await {
        Ok(sources) => sources,
        Err(error) => {
            tracing::warn!(%error, %project, trial = %id, "snapshot sources unreadable at claim");
            sqlx::query(
                "UPDATE project_snapshot_trials SET status='failed',finished_at=now(),log_tail=$3
                 WHERE id=$1 AND status='building' AND started_at=$2",
            )
            .bind(id)
            .bind(started_at)
            .bind(format!(
                "Could not read this project's repositories: {}. Check Settings → Source, then try again.",
                crate::project_snapshots::source_error_message(&error)
            ))
            .execute(pool)
            .await?;
            return Ok(json!({"claim": null}));
        }
    };
    Ok(json!({"claim": {
        "trial": view(&row),
        "projectId": project,
        "organizationId": organization,
        "repositories": sources.iter().map(crate::source::SnapshotSource::claim).collect::<Vec<_>>(),
        "recipe": recipe.map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes)),
    }}))
}

/// The owner's result of a claimed trial.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrialRecord {
    pub status: TrialStatus,
    #[serde(default)]
    pub log_tail: Option<String>,
    /// The recipe the trial built from its repository (a `repo` trial).
    #[serde(default)]
    pub recipe_sha256: Option<String>,
    #[serde(default)]
    pub sources: Option<Vec<SourceRecord>>,
    /// The `startedAt` the claim returned. When given, only that claim may record,
    /// so a slow first builder cannot overwrite a later claim's result.
    #[serde(default)]
    pub claimed_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum TrialStatus {
    Passed,
    Failed,
}

/// Record a building trial's result. A trial that is not building (finished,
/// or taken over after its lease) is a conflict.
pub async fn record(pool: &sqlx::PgPool, id: Uuid, input: &TrialRecord) -> AppResult<Value> {
    if input
        .recipe_sha256
        .as_deref()
        .is_some_and(|sha| !hex(sha, &[64]))
    {
        return Err(AppError::Invalid("Provide a SHA-256 recipe digest.".into()));
    }
    let sources = sources_json(input.sources.as_deref())?;
    let status = match input.status {
        TrialStatus::Passed => "passed",
        TrialStatus::Failed => "failed",
    };
    let row: Option<Value> = sqlx::query_scalar(&format!(
        "WITH t AS (UPDATE project_snapshot_trials SET status=$2,log_tail=$3,recipe_sha256=COALESCE(recipe_sha256,$4),sources=$5,finished_at=now()
         WHERE id=$1 AND status='building' AND ($6::timestamptz IS NULL OR started_at=$6) RETURNING {COLUMNS}) SELECT to_jsonb(t) FROM t"
    ))
    .bind(id)
    .bind(status)
    .bind(
        input
            .log_tail
            .as_deref()
            .map(|log| tail(&crate::log_redact::redact(log)).to_owned()),
    )
    .bind(&input.recipe_sha256)
    .bind(&sources)
    .bind(input.claimed_at)
    .fetch_optional(pool)
    .await?;
    row.map(|row| view(&row))
        .ok_or_else(|| AppError::Conflict("The snapshot trial is not building.".into()))
}

async fn member_request(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(body): Json<MemberBody>,
) -> AppResult<(StatusCode, Json<Value>)> {
    state
        .authz
        .check(user.user_id, org, project, "approve")
        .await?;
    require_project(&state.pool, org, project).await?;
    if let Some(recipe) = body.recipe.as_deref()
        && let Some(report) = {
            crate::project_recipes::validate_upload(recipe)?;
            refused_upload(recipe)
        }
    {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "The recipe check refused this recipe; fix it before a trial build.",
                "report": report,
            })),
        ));
    }
    let request = TrialRequest {
        project,
        runtime: body.runtime.as_str().into(),
        repository_id: body.repository_id.unwrap_or_default(),
        commit: body.commit,
        recipe: body.recipe,
        requested_by: user.user_id,
        thread: None,
    };
    Ok((StatusCode::ACCEPTED, Json(start(&state, request).await?)))
}

async fn member_read(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "read")
        .await?;
    require_project(&state.pool, org, project).await?;
    Ok(Json(get(&state, project, id).await?))
}

async fn claim_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<ClaimRequest>,
) -> AppResult<Json<Value>> {
    agent_access::owner_auth(&state, &headers).await?;
    Ok(Json(claim(&state.pool, &input).await?))
}

async fn record_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(input): Json<TrialRecord>,
) -> AppResult<Json<Value>> {
    agent_access::owner_auth(&state, &headers).await?;
    Ok(Json(
        json!({"trial": record(&state.pool, id, &input).await?}),
    ))
}

/// The linked repository of `repositories` (a thread's source binding) whose
/// clone directory under /sandbox/repos is `name`: the last part of its full name.
pub(crate) fn repository_named<'a>(repositories: &'a Value, name: &str) -> Option<&'a Value> {
    repositories.as_array()?.iter().find(|repository| {
        repository["fullName"]
            .as_str()
            .and_then(|full| full.rsplit('/').next())
            == Some(name)
    })
}

fn commit(value: &Value) -> AppResult<String> {
    value
        .as_str()
        .filter(|c| c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| AppError::Invalid("commit must be a 40-character commit ID.".into()))
}

/// The request a Delivery `team.snapshot_trial` start describes, for the thread's
/// project and its retained repositories.
pub(crate) fn thread_request(
    project: Uuid,
    thread: Uuid,
    actor: Uuid,
    repositories: &Value,
    args: &Value,
) -> AppResult<TrialRequest> {
    let name = args["repository"].as_str().unwrap_or_default();
    let repository = repository_named(repositories, name).ok_or_else(|| {
        AppError::Invalid(format!(
            "`{name}` is not a repository of this thread; use its directory name under /sandbox/repos."
        ))
    })?;
    let runtime = match args["runtime"].as_str().unwrap_or("standard") {
        runtime @ ("standard" | "docker") => runtime.to_owned(),
        _ => {
            return Err(AppError::Invalid(
                "runtime must be standard or docker.".into(),
            ));
        }
    };
    Ok(TrialRequest {
        project,
        runtime,
        repository_id: repository["repositoryId"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        commit: Some(commit(&args["commit"])?),
        recipe: None,
        requested_by: actor,
        thread: Some(thread),
    })
}

/// The thread's active trial of exactly `request` (repository, commit and
/// runtime), as `start` returns it: Delivery retries a start whose result it did
/// not see, and gets the trial that start queued instead of a conflict.
async fn replayed(state: &AppState, request: &TrialRequest) -> AppResult<Option<Value>> {
    let row: Option<Value> = sqlx::query_scalar(&format!(
        "WITH t AS (SELECT {COLUMNS} FROM project_snapshot_trials
         WHERE project_id=$1 AND thread_id=$2 AND repository_id=$3 AND source_commit=$4
           AND runtime=$5 AND recipe_source='repo' AND status IN ('requested','building'))
         SELECT to_jsonb(t) FROM t"
    ))
    .bind(request.project)
    .bind(request.thread)
    .bind(&request.repository_id)
    .bind(&request.commit)
    .bind(&request.runtime)
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map(|row| json!({ "trial": view(&row) })))
}

/// `team.snapshot_trial` for the delivery minion of `thread`.
pub(crate) async fn thread_operation(
    state: &AppState,
    thread: Uuid,
    actor: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let (project, org): (Uuid, Uuid) =
        sqlx::query_as("SELECT project_id,org_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&state.pool)
            .await?;
    match args["operation"].as_str() {
        Some("start") => {
            // The thread's member needs the same project permission as the member route.
            state.authz.check(actor, org, project, "approve").await?;
            let mut tx = state.pool.begin().await?;
            let (repositories, _) =
                crate::source::thread_repositories(&mut tx, thread, actor).await?;
            tx.commit().await?;
            let request = thread_request(project, thread, actor, &repositories, args)?;
            match start(state, request.clone()).await {
                Err(AppError::Conflict(message)) => replayed(state, &request)
                    .await?
                    .ok_or(AppError::Conflict(message)),
                result => result,
            }
        }
        Some("inspect") => {
            let id = args["trialId"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .ok_or_else(|| AppError::Invalid("trialId must be a trial ID.".into()))?;
            get(state, project, id).await
        }
        _ => Err(AppError::Invalid(
            "operation must be start or inspect.".into(),
        )),
    }
}

#[cfg(test)]
#[path = "snapshot_trials_tests.rs"]
mod tests;

#[cfg(test)]
mod thread_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_thread_trial_names_one_of_its_repositories_and_a_commit() {
        let (project, thread, actor) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let repositories = json!([
            {"provider":"github","repositoryId":"42","fullName":"acme/web","defaultBranch":"main"},
            {"provider":"github","repositoryId":"43","fullName":"acme/api","defaultBranch":"main"},
        ]);
        let commit = "A".repeat(40);
        let request = thread_request(
            project,
            thread,
            actor,
            &repositories,
            &json!({"repository":"api","commit":commit}),
        )
        .unwrap();
        assert_eq!(request.repository_id, "43");
        assert_eq!(request.commit.as_deref(), Some("a".repeat(40).as_str()));
        assert_eq!(request.runtime, "standard");
        for bad in [
            json!({"repository":"other","commit":"a".repeat(40)}),
            json!({"repository":"api","commit":"abc"}),
            json!({"repository":"api"}),
            json!({"repository":"api","commit":"a".repeat(40),"runtime":"kata"}),
        ] {
            assert!(
                thread_request(project, thread, actor, &repositories, &bad).is_err(),
                "{bad}"
            );
        }
    }
}

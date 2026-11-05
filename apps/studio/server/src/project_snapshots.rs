//! Studio's record of each project's sandbox snapshot, per sandbox runtime.
//!
//! One row per project and runtime keeps two parts. `current_*` is the last
//! ready snapshot, which threads use. `build_*` is the latest build request or
//! attempt. A requested, running or failed build never replaces `current_*`, so
//! threads keep the last good snapshot until a newer one is ready.
//!
//! Members read the record (project `read`) and request a rebuild (project
//! `approve`). Only the installation's lifecycle owner records build results.
//! Sandbox access, not Studio, decides whether a recorded image may be served.
use crate::{
    AppState, agent_access,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

/// The longest build log tail Studio keeps, in bytes.
const LOG_TAIL_BYTES: usize = 16 * 1024;
/// The longest image reference Studio records.
const MAX_REFERENCE: usize = 512;
/// The most queued build requests one owner read returns.
const REQUEST_PAGE: i64 = 50;
/// How long a claimed build may run before another owner claim may take it
/// over, so a build whose owner restarted is never `building` forever.
const BUILD_LEASE_MINUTES: i32 = 60;

/// A sandbox runtime with its own thread-minion image and snapshots.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotRuntime {
    Standard,
    Docker,
}
impl SnapshotRuntime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Docker => "docker",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "standard" => Some(Self::Standard),
            "docker" => Some(Self::Docker),
            _ => None,
        }
    }
}

/// A build result the owner records.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum RecordedStatus {
    Building,
    Ready,
    Failed,
    /// The default branch has no recipe (or the project no repository): the
    /// project has no snapshot to build.
    None,
}

/// Why a build runs. A member request is `manual`; the builder starts `source`
/// (the recipe or its inputs changed) and `base` (the thread image changed).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum BuildTrigger {
    Manual,
    Source,
    Base,
}
impl BuildTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Source => "source",
            Self::Base => "base",
        }
    }
}

/// The owner's report of one build.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildRecord {
    pub project_id: Uuid,
    pub runtime: SnapshotRuntime,
    pub status: RecordedStatus,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub source_commit: String,
    /// The snapshot, `<repository>@sha256:<64 hex>`; only with `ready`.
    #[serde(default)]
    pub image: Option<String>,
    /// The thread-minion image it was built on; only with `ready`.
    #[serde(default)]
    pub base_image: Option<String>,
    #[serde(default)]
    pub trigger: Option<BuildTrigger>,
    #[serde(default)]
    pub log_tail: Option<String>,
}

/// The ready snapshot sandbox access is offered for a thread placement.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CurrentSnapshot {
    /// The project the snapshot belongs to; access binds the image repository to it.
    pub project: Uuid,
    pub image: String,
    pub base_image: String,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/projects/{project}/snapshots",
            get(list),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/snapshots/rebuild",
            post(rebuild),
        )
        .route("/internal/project-snapshots/record", post(record_route))
        .route("/internal/project-snapshots/requests", get(requests_route))
        .route("/internal/project-snapshots/claim", post(claim_route))
}

fn hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Whether `image` is in the repository `<prefix>/<tenant>/<project UUID>`.
fn bound(image: &str, tenant: &str, project: Uuid) -> bool {
    image
        .rsplit_once("@sha256:")
        .is_some_and(|(repository, _)| {
            repository
                .strip_suffix(&format!("/{tenant}/{}", project.hyphenated()))
                .is_some_and(|prefix| prefix.contains('/'))
        })
}

/// `<repository>@sha256:<64 hex>`.
fn pinned(reference: &str) -> bool {
    reference.len() <= MAX_REFERENCE
        && reference
            .rsplit_once("@sha256:")
            .is_some_and(|(repository, digest)| {
                !repository.is_empty()
                    && !repository.contains("://")
                    && repository
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
                    && hex(digest, &[64])
            })
}

/// A pinned reference, or a local `sha256:<64 hex>` image ID (a developer stack).
fn base_reference(reference: &str) -> bool {
    pinned(reference)
        || reference
            .strip_prefix("sha256:")
            .is_some_and(|id| hex(id, &[64]))
}

/// The last `LOG_TAIL_BYTES` of a log, cut on a character boundary.
fn tail(log: &str) -> &str {
    let mut start = log.len().saturating_sub(LOG_TAIL_BYTES);
    while !log.is_char_boundary(start) {
        start += 1;
    }
    &log[start..]
}

impl BuildRecord {
    fn validate(&self) -> AppResult<()> {
        let invalid = |message: &str| Err(AppError::Invalid(message.into()));
        if self.status == RecordedStatus::None {
            return if self.image.is_none() && self.base_image.is_none() {
                Ok(())
            } else {
                invalid("Only a ready snapshot has an image.")
            };
        }
        if self.fingerprint.is_empty()
            || self.fingerprint.len() > 128
            || !self
                .fingerprint
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b":._-".contains(&b))
        {
            return invalid("Provide a bounded snapshot fingerprint.");
        }
        if !hex(&self.source_commit, &[40, 64]) {
            return invalid("Provide the full source commit.");
        }
        match (self.status, &self.image, &self.base_image) {
            (RecordedStatus::Ready, Some(image), Some(base))
                if pinned(image) && base_reference(base) =>
            {
                Ok(())
            }
            (RecordedStatus::Ready, _, _) => {
                invalid("A ready snapshot needs digest-pinned image and base image references.")
            }
            (_, None, None) => Ok(()),
            _ => invalid("Only a ready snapshot has an image."),
        }
    }
}

/// Record one build result. `ready` makes the image current; `building` and
/// `failed` leave the current snapshot in place.
pub async fn record(pool: &sqlx::PgPool, input: &BuildRecord) -> AppResult<Value> {
    input.validate()?;
    if input.status == RecordedStatus::None {
        return record_none(pool, input).await;
    }
    if let Some(image) = &input.image {
        // Access pushes a tenant's snapshots only to <prefix>/<tenant>/<project>
        // and serves nothing else; Studio records nothing else either.
        let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
            .map_err(|_| AppError::Unavailable("Project snapshots need sandbox access.".into()))?;
        if !bound(image, &tenant, input.project_id) {
            return Err(AppError::Invalid(
                "A snapshot image must be in the tenant's repository for its project.".into(),
            ));
        }
    }
    let log = input.log_tail.as_deref().map(tail);
    let trigger = input.trigger.map(BuildTrigger::as_str);
    let status = match input.status {
        RecordedStatus::Building => "building",
        RecordedStatus::Ready => "ready",
        RecordedStatus::Failed | RecordedStatus::None => "failed",
    };
    let row: Option<Value> = sqlx::query_scalar(
        "INSERT INTO project_snapshots AS s (project_id,runtime,build_status,build_trigger,build_fingerprint,build_source_commit,build_log_tail,build_started_at,build_finished_at,current_image,current_base_image,current_fingerprint,current_source_commit,current_ready_at)
         SELECT p.id,$2,$3,COALESCE($4,'source'),$5,$6,$7,now(),CASE WHEN $3='building' THEN NULL ELSE now() END,
                CASE WHEN $3='ready' THEN $8 END,CASE WHEN $3='ready' THEN $9 END,CASE WHEN $3='ready' THEN $5 END,CASE WHEN $3='ready' THEN $6 END,CASE WHEN $3='ready' THEN now() END
         FROM projects p WHERE p.id=$1
         ON CONFLICT (project_id,runtime) DO UPDATE SET
          build_status=$3,
          build_trigger=COALESCE($4,s.build_trigger),
          build_fingerprint=$5,
          build_source_commit=$6,
          build_log_tail=$7,
          build_started_at=CASE WHEN $3='building' OR s.build_status<>'building' THEN now() ELSE s.build_started_at END,
          build_finished_at=CASE WHEN $3='building' THEN NULL ELSE now() END,
          current_image=CASE WHEN $3='ready' THEN $8 ELSE s.current_image END,
          current_base_image=CASE WHEN $3='ready' THEN $9 ELSE s.current_base_image END,
          current_fingerprint=CASE WHEN $3='ready' THEN $5 ELSE s.current_fingerprint END,
          current_source_commit=CASE WHEN $3='ready' THEN $6 ELSE s.current_source_commit END,
          current_ready_at=CASE WHEN $3='ready' THEN now() ELSE s.current_ready_at END,
          updated_at=now()
         RETURNING to_jsonb(s)",
    )
    .bind(input.project_id)
    .bind(input.runtime.as_str())
    .bind(status)
    .bind(trigger)
    .bind(&input.fingerprint)
    .bind(&input.source_commit)
    .bind(log)
    .bind(&input.image)
    .bind(&input.base_image)
    .fetch_optional(pool)
    .await?;
    row.map(view).ok_or(AppError::NotFound)
}

/// No recipe: a project that never had a snapshot keeps no record (status
/// none); one with an earlier snapshot keeps it, with a failed build that
/// says why.
async fn record_none(pool: &sqlx::PgPool, input: &BuildRecord) -> AppResult<Value> {
    let runtime = input.runtime.as_str();
    sqlx::query(
        "DELETE FROM project_snapshots WHERE project_id=$1 AND runtime=$2 AND current_image IS NULL",
    )
    .bind(input.project_id)
    .bind(runtime)
    .execute(pool)
    .await?;
    let row: Option<Value> = sqlx::query_scalar(
        "UPDATE project_snapshots s SET build_status='failed',build_log_tail=$3,build_finished_at=now(),updated_at=now()
         WHERE project_id=$1 AND runtime=$2 RETURNING to_jsonb(s)",
    )
    .bind(input.project_id)
    .bind(runtime)
    .bind(input.log_tail.as_deref().map(tail).unwrap_or(
        "The default branch has no .system/sandbox.Dockerfile, so there is no snapshot to build.",
    ))
    .fetch_optional(pool)
    .await?;
    Ok(row.map(view).unwrap_or(Value::Null))
}

/// Queue a build for `trigger` unless one is already queued or running, so
/// concurrent triggers coalesce into one build. `None` when the project has
/// no record on `runtime`.
async fn request(
    pool: &sqlx::PgPool,
    project: Uuid,
    runtime: &str,
    trigger: BuildTrigger,
) -> AppResult<bool> {
    let result = sqlx::query(
        "UPDATE project_snapshots SET build_status='requested',build_trigger=$3,build_requested_by=NULL,build_requested_at=now(),
          build_fingerprint=NULL,build_source_commit=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
         WHERE project_id=$1 AND runtime=$2 AND build_status IN ('ready','failed')",
    )
    .bind(project)
    .bind(runtime)
    .bind(trigger.as_str())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// The default branch of `project` is at `commit`. Each of its records whose
/// last build was for another commit gets a `source` build; the builder skips
/// the image build when the snapshot's inputs did not change. A project
/// without a record gets one (on the docker runtime, which every installation
/// has; the owner adds its other runtimes) when `has_recipe`.
pub async fn source_changed(
    pool: &sqlx::PgPool,
    project: Uuid,
    commit: &str,
    has_recipe: bool,
) -> AppResult<usize> {
    let stale: Vec<String> = sqlx::query_scalar(
        "SELECT runtime FROM project_snapshots WHERE project_id=$1 AND build_status IN ('ready','failed')
          AND COALESCE(build_source_commit,current_source_commit,'') <> $2",
    )
    .bind(project)
    .bind(commit)
    .fetch_all(pool)
    .await?;
    let mut queued = 0;
    for runtime in stale {
        queued += usize::from(request(pool, project, &runtime, BuildTrigger::Source).await?);
    }
    if has_recipe {
        let inserted = sqlx::query(
            "INSERT INTO project_snapshots(project_id,runtime,build_status,build_trigger)
             SELECT id,'docker','requested','source' FROM projects WHERE id=$1
               AND NOT EXISTS(SELECT 1 FROM project_snapshots WHERE project_id=$1)
             ON CONFLICT DO NOTHING",
        )
        .bind(project)
        .execute(pool)
        .await?;
        queued += inserted.rows_affected() as usize;
    }
    Ok(queued)
}

/// Daily: every record whose last build finished a day ago is built again;
/// unchanged inputs make that a fingerprint check, not an image build.
pub async fn request_daily(pool: &sqlx::PgPool) -> AppResult<u64> {
    let result = sqlx::query(
        "UPDATE project_snapshots SET build_status='requested',build_trigger='source',build_requested_by=NULL,build_requested_at=now(),
          build_fingerprint=NULL,build_source_commit=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
         WHERE build_status IN ('ready','failed') AND COALESCE(build_finished_at,updated_at) < now() - interval '1 day'",
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// One runtime the owner builds for, with its current thread-minion image.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnerRuntime {
    pub runtime: SnapshotRuntime,
    pub base_image: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaimRequest {
    pub runtimes: Vec<OwnerRuntime>,
}

/// The owner's runtimes changed or were reported: each runtime gets a record
/// for every project that has one on another runtime, and a `base` build for
/// every ready snapshot built on an earlier thread image. A base build that
/// failed is not requested again here (the daily build, a push or a member
/// retries it), so a broken recipe cannot loop.
async fn request_base(pool: &sqlx::PgPool, runtime: &OwnerRuntime) -> AppResult<()> {
    let name = runtime.runtime.as_str();
    sqlx::query(
        "INSERT INTO project_snapshots(project_id,runtime,build_status,build_trigger)
         SELECT DISTINCT project_id,$1,'requested','base' FROM project_snapshots WHERE runtime<>$1
         ON CONFLICT DO NOTHING",
    )
    .bind(name)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE project_snapshots SET build_status='requested',build_trigger='base',build_requested_by=NULL,build_requested_at=now(),
          build_fingerprint=NULL,build_source_commit=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
         WHERE runtime=$1 AND build_status='ready' AND current_base_image IS DISTINCT FROM $2",
    )
    .bind(name)
    .bind(&runtime.base_image)
    .execute(pool)
    .await?;
    Ok(())
}

/// Claim the oldest queued build on one of the owner's runtimes, or a build
/// whose lease expired. The claim is one locked update, so two owners (or an
/// owner and its restart) never run the same build.
pub async fn claim(pool: &sqlx::PgPool, input: &ClaimRequest) -> AppResult<Value> {
    if input.runtimes.is_empty()
        || input.runtimes.len() > 2
        || input
            .runtimes
            .iter()
            .any(|runtime| !base_reference(&runtime.base_image))
    {
        return Err(AppError::Invalid(
            "Report each runtime once with its pinned thread image.".into(),
        ));
    }
    for runtime in &input.runtimes {
        request_base(pool, runtime).await?;
    }
    let runtimes: Vec<&str> = input
        .runtimes
        .iter()
        .map(|runtime| runtime.runtime.as_str())
        .collect();
    let row: Option<Value> = sqlx::query_scalar(
        "UPDATE project_snapshots s SET build_status='building',build_started_at=now(),build_finished_at=NULL,build_log_tail=NULL,updated_at=now()
         FROM (SELECT project_id,runtime FROM project_snapshots
               WHERE runtime = ANY($1) AND (build_status='requested'
                 OR (build_status='building' AND build_started_at < now() - make_interval(mins => $2)))
               ORDER BY build_requested_at LIMIT 1 FOR UPDATE SKIP LOCKED) c
         WHERE s.project_id=c.project_id AND s.runtime=c.runtime
         RETURNING to_jsonb(s)",
    )
    .bind(&runtimes)
    .bind(BUILD_LEASE_MINUTES)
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
    // An unavailable source is a build without a repository: the owner records none.
    let source = crate::source::project_source(pool, project)
        .await
        .ok()
        .flatten();
    Ok(json!({"claim": {
        "snapshot": view(row),
        "organizationId": organization,
        "repository": source.as_ref().map(|source| &source.binding),
        "provider": source.as_ref().map(|source| &source.provider),
    }}))
}

/// Queue a member's rebuild. A queued request is kept; a running build refuses.
pub async fn request_rebuild(
    pool: &sqlx::PgPool,
    project: Uuid,
    runtime: SnapshotRuntime,
    member: Uuid,
) -> AppResult<Value> {
    let row: Option<Value> = sqlx::query_scalar(
        "INSERT INTO project_snapshots AS s (project_id,runtime,build_status,build_trigger,build_requested_by)
         VALUES ($1,$2,'requested','manual',$3)
         ON CONFLICT (project_id,runtime) DO UPDATE SET
          build_status='requested',build_trigger='manual',build_requested_by=$3,build_requested_at=now(),
          build_fingerprint=NULL,build_source_commit=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
         WHERE s.build_status IN ('ready','failed')
         RETURNING to_jsonb(s)",
    )
    .bind(project)
    .bind(runtime.as_str())
    .bind(member)
    .fetch_optional(pool)
    .await?;
    if let Some(row) = row {
        return Ok(view(row));
    }
    let status: Option<String> = sqlx::query_scalar(
        "SELECT build_status FROM project_snapshots WHERE project_id=$1 AND runtime=$2",
    )
    .bind(project)
    .bind(runtime.as_str())
    .fetch_optional(pool)
    .await?;
    match status.as_deref() {
        Some("requested") => snapshots(pool, project).await.map(|rows| {
            rows.into_iter()
                .find(|row| row["runtime"] == runtime.as_str())
                .unwrap_or(Value::Null)
        }),
        _ => Err(AppError::Conflict(
            "A snapshot build is already running for this project.".into(),
        )),
    }
}

/// The ready snapshot of `project` on `runtime`, if any.
pub async fn current(
    pool: &sqlx::PgPool,
    project: Uuid,
    runtime: SnapshotRuntime,
) -> AppResult<Option<CurrentSnapshot>> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT current_image,current_base_image FROM project_snapshots WHERE project_id=$1 AND runtime=$2 AND current_image IS NOT NULL",
    )
    .bind(project)
    .bind(runtime.as_str())
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(image, base_image)| CurrentSnapshot {
        project,
        image,
        base_image,
    }))
}

/// `snap-<first 14 hex digits of the project ID>`, as the owner names a project's template.
pub fn template_for(project: Uuid) -> String {
    format!("snap-{}", &project.simple().to_string()[..14])
}

fn is_project_template(name: &str) -> bool {
    name.strip_prefix("snap-")
        .is_some_and(|rest| hex(rest, &[14]))
}

/// The snapshot field of a thread placement's authorization. Access names only
/// project templates, which must be the thread's own project's.
pub async fn for_placement(
    pool: &sqlx::PgPool,
    project: Uuid,
    template: Option<&str>,
    runtime: Option<&str>,
) -> AppResult<Option<CurrentSnapshot>> {
    let Some(template) = template else {
        return Ok(None);
    };
    if !is_project_template(template) || template != template_for(project) {
        return Err(AppError::Forbidden);
    }
    let runtime = runtime
        .and_then(SnapshotRuntime::parse)
        .ok_or(AppError::Forbidden)?;
    current(pool, project, runtime).await
}

async fn snapshots(pool: &sqlx::PgPool, project: Uuid) -> AppResult<Vec<Value>> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM project_snapshots s WHERE project_id=$1 ORDER BY runtime",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(view).collect())
}

/// The API shape of a row: the current snapshot and the latest build.
fn view(row: Value) -> Value {
    let current = row["current_image"].is_string().then(|| {
        json!({
            "image": row["current_image"], "baseImage": row["current_base_image"],
            "fingerprint": row["current_fingerprint"], "sourceCommit": row["current_source_commit"],
            "readyAt": row["current_ready_at"],
        })
    });
    json!({
        "projectId": row["project_id"],
        "runtime": row["runtime"],
        "current": current,
        "build": {
            "status": row["build_status"], "trigger": row["build_trigger"],
            "requestedBy": row["build_requested_by"], "requestedAt": row["build_requested_at"],
            "fingerprint": row["build_fingerprint"], "sourceCommit": row["build_source_commit"],
            "startedAt": row["build_started_at"], "finishedAt": row["build_finished_at"],
            "logTail": row["build_log_tail"],
        },
        "updatedAt": row["updated_at"],
    })
}

/// The project must belong to the organization in the path.
pub(crate) async fn require_project(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<()> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(pool)
            .await?;
    exists.then_some(()).ok_or(AppError::NotFound)
}

async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "read")
        .await?;
    require_project(&state.pool, org, project).await?;
    // Lets the page offer Rebuild only to members the rebuild route would accept.
    let can_rebuild = match state
        .authz
        .check(user.user_id, org, project, "approve")
        .await
    {
        Ok(()) => true,
        Err(AppError::Forbidden) => false,
        Err(error) => return Err(error),
    };
    Ok(Json(json!({
        "snapshots": snapshots(&state.pool, project).await?,
        "permissions": {"rebuild": can_rebuild},
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rebuild {
    runtime: SnapshotRuntime,
}

async fn rebuild(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Rebuild>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "approve")
        .await?;
    require_project(&state.pool, org, project).await?;
    Ok(Json(json!({
        "snapshot": request_rebuild(&state.pool, project, input.runtime, user.user_id).await?
    })))
}

async fn record_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<BuildRecord>,
) -> AppResult<Json<Value>> {
    agent_access::owner_auth(&state, &headers).await?;
    Ok(Json(
        json!({"snapshot": record(&state.pool, &input).await?}),
    ))
}

async fn claim_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<ClaimRequest>,
) -> AppResult<Json<Value>> {
    agent_access::owner_auth(&state, &headers).await?;
    Ok(Json(claim(&state.pool, &input).await?))
}

/// The polling interval of [`run`]: `STUDIO_SNAPSHOT_POLL_SECONDS`, default 5 minutes.
fn poll_interval() -> std::time::Duration {
    let seconds = studio_core::env::var("STUDIO_SNAPSHOT_POLL_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|seconds| *seconds >= 5)
        .unwrap_or(300);
    std::time::Duration::from_secs(seconds)
}

/// Studio's snapshot triggers. Each tick queues the daily rebuilds and reads
/// the default-branch tip of every project with a repository: a new tip queues
/// a `source` build of the project's records, and a GitHub project without a
/// record gets one when the new tip has a recipe. Only tips that changed since
/// the last tick are checked for a recipe.
pub async fn run(state: AppState) {
    let mut seen = std::collections::HashMap::<Uuid, String>::new();
    let mut ticks = tokio::time::interval(poll_interval());
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        if let Err(error) = request_daily(&state.pool).await {
            tracing::warn!(%error, "snapshot daily rebuilds were not queued");
        }
        let projects: Vec<Uuid> = match sqlx::query_scalar(
            "SELECT DISTINCT project_id FROM project_repositories
             UNION SELECT DISTINCT project_id FROM our_git_repositories WHERE selected",
        )
        .fetch_all(&state.pool)
        .await
        {
            Ok(projects) => projects,
            Err(error) => {
                tracing::warn!(%error, "snapshot source poll unavailable");
                continue;
            }
        };
        for project in projects {
            if let Err(error) = poll_project(&state.pool, project, &mut seen).await {
                tracing::debug!(%error, %project, "snapshot source tip unavailable");
            }
        }
    }
}

async fn poll_project(
    pool: &sqlx::PgPool,
    project: Uuid,
    seen: &mut std::collections::HashMap<Uuid, String>,
) -> AppResult<()> {
    let Some(source) = crate::source::project_source(pool, project).await? else {
        return Ok(());
    };
    let tip = source.tip().await?;
    if seen.get(&project) == Some(&tip) {
        return Ok(());
    }
    let recorded: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM project_snapshots WHERE project_id=$1)")
            .bind(project)
            .fetch_one(pool)
            .await?;
    let has_recipe = !recorded && source.has_recipe(&tip).await?;
    let queued = source_changed(pool, project, &tip, has_recipe).await?;
    if queued > 0 {
        tracing::info!(%project, commit = %tip, queued, "snapshot source changed");
    }
    seen.insert(project, tip);
    Ok(())
}

/// Member requests waiting for the builder, oldest first.
async fn requests_route(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    agent_access::owner_auth(&state, &headers).await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM project_snapshots s WHERE build_status='requested' ORDER BY build_requested_at LIMIT $1",
    )
    .bind(REQUEST_PAGE)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(
        json!({"requests": rows.into_iter().map(view).collect::<Vec<_>>()}),
    ))
}

#[cfg(test)]
#[path = "project_snapshots_tests.rs"]
mod tests;

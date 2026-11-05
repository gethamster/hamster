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
/// How long a `building` record may stay open before a member may request a new
/// build. Longer than any build the owner runs, so a live build is never replaced.
const STALE_BUILD_MINUTES: i32 = 120;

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
    pub fingerprint: String,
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
}

fn hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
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
/// `failed` leave the current snapshot in place. While another build attempt
/// (other fingerprint or commit) is `building`, a late result of an earlier
/// attempt is refused, so it never replaces the newer build. The log tail is
/// stored without credentials, because every project reader sees it.
pub async fn record(pool: &sqlx::PgPool, input: &BuildRecord) -> AppResult<Value> {
    input.validate()?;
    let log = input
        .log_tail
        .as_deref()
        .map(|log| tail(&crate::log_redact::redact(log)).to_owned());
    let trigger = input.trigger.map(BuildTrigger::as_str);
    let status = match input.status {
        RecordedStatus::Building => "building",
        RecordedStatus::Ready => "ready",
        RecordedStatus::Failed => "failed",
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
         WHERE $3='building' OR s.build_status<>'building'
            OR (s.build_fingerprint,s.build_source_commit) IS NOT DISTINCT FROM ($5,$6)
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
    if let Some(row) = row {
        return Ok(view(row));
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1)")
        .bind(input.project_id)
        .fetch_one(pool)
        .await?;
    Err(if exists {
        AppError::Conflict("A newer snapshot build is running for this project.".into())
    } else {
        AppError::NotFound
    })
}

/// Queue a member's rebuild. A queued request is kept; a running build refuses,
/// unless its `building` record is older than [`STALE_BUILD_MINUTES`] (its owner
/// stopped without a result).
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
            OR (s.build_status='building' AND s.build_started_at < now() - make_interval(mins => $4))
         RETURNING to_jsonb(s)",
    )
    .bind(project)
    .bind(runtime.as_str())
    .bind(member)
    .bind(STALE_BUILD_MINUTES)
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
async fn require_project(pool: &sqlx::PgPool, org: Uuid, project: Uuid) -> AppResult<()> {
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
    Ok(Json(
        json!({"snapshots": snapshots(&state.pool, project).await?}),
    ))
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

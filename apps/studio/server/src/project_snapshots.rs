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
pub(crate) const BUILD_LEASE_MINUTES: i32 = 60;
/// How long a `building` record may stay open before a member may request a new
/// build: two leases, so a live build (or its lease takeover) is never replaced.
const STALE_BUILD_MINUTES: i32 = 2 * BUILD_LEASE_MINUTES;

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
    /// The repositories the build used, in stage order.
    #[serde(default)]
    pub sources: Option<Vec<SourceRecord>>,
    /// The `startedAt` the claim returned. When given, only that claim may
    /// record, so a builder whose lease was taken over never overwrites the
    /// later claim's result.
    #[serde(default)]
    pub claimed_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The most repositories one project snapshot chains.
pub const MAX_SOURCES: usize = 10;

/// One repository a snapshot build used: `recipe` is whether it has a recipe
/// (a stage); a repository without one is recorded and skipped.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SourceRecord {
    pub repository_id: String,
    pub full_name: String,
    pub provider: SourceProvider,
    pub commit: String,
    pub recipe: bool,
    #[serde(default)]
    pub recipe_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SourceProvider {
    Github,
    OurGit,
}

impl SourceRecord {
    fn valid(&self) -> bool {
        let name = |value: &str, max: usize| {
            !value.is_empty()
                && value.len() <= max
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        };
        name(&self.repository_id, 64)
            && name(&self.full_name, 255)
            && hex(&self.commit, &[40, 64])
            && match &self.recipe_sha256 {
                Some(sha) => self.recipe && hex(sha, &[64]),
                None => true,
            }
    }
}

/// Validated sources as the JSON Studio stores.
pub(crate) fn sources_json(sources: Option<&[SourceRecord]>) -> AppResult<Option<Value>> {
    let Some(sources) = sources else {
        return Ok(None);
    };
    if sources.len() > MAX_SOURCES || !sources.iter().all(SourceRecord::valid) {
        return Err(AppError::Invalid(
            "Provide at most ten valid snapshot sources.".into(),
        ));
    }
    Ok(Some(json!(sources)))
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
        .merge(crate::snapshot_trials::router())
        .merge(sources::router())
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
        .route(
            "/internal/project-snapshots/candidate",
            post(candidate_route),
        )
}

pub(crate) fn hex(value: &str, lengths: &[usize]) -> bool {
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
pub(crate) fn base_reference(reference: &str) -> bool {
    pinned(reference)
        || reference
            .strip_prefix("sha256:")
            .is_some_and(|id| hex(id, &[64]))
}

/// The last `LOG_TAIL_BYTES` of a log, cut on a character boundary.
pub(crate) fn tail(log: &str) -> &str {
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
/// `failed` leave the current snapshot in place. While another build attempt
/// (other fingerprint or commit) is `building`, a late result of an earlier
/// attempt is refused, so it never replaces the newer build. A result that
/// names its claim (`claimed_at`) is recorded only while that claim is still
/// the running build. The log tail is stored without credentials, because
/// every project reader sees it.
pub async fn record(pool: &sqlx::PgPool, input: &BuildRecord) -> AppResult<Value> {
    input.validate()?;
    let sources = sources_json(input.sources.as_deref())?;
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
    let log = input
        .log_tail
        .as_deref()
        .map(|log| tail(&crate::log_redact::redact(log)).to_owned());
    let trigger = input.trigger.map(BuildTrigger::as_str);
    let status = match input.status {
        RecordedStatus::Building => "building",
        RecordedStatus::Ready => "ready",
        RecordedStatus::Failed | RecordedStatus::None => "failed",
    };
    let row: Option<Value> = sqlx::query_scalar(
        "INSERT INTO project_snapshots AS s (project_id,runtime,build_status,build_trigger,build_fingerprint,build_source_commit,build_log_tail,build_started_at,build_finished_at,current_image,current_base_image,current_fingerprint,current_source_commit,current_ready_at,build_sources,current_sources)
         SELECT p.id,$2,$3,COALESCE($4,'source'),$5,$6,$7,now(),CASE WHEN $3='building' THEN NULL ELSE now() END,
                CASE WHEN $3='ready' THEN $8 END,CASE WHEN $3='ready' THEN $9 END,CASE WHEN $3='ready' THEN $5 END,CASE WHEN $3='ready' THEN $6 END,CASE WHEN $3='ready' THEN now() END,
                $10,CASE WHEN $3='ready' THEN $10 END
         FROM projects p WHERE p.id=$1
          AND ($11::timestamptz IS NULL OR EXISTS(SELECT 1 FROM project_snapshots WHERE project_id=$1 AND runtime=$2))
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
          build_sources=$10,
          build_image=NULL,
          build_base_image=NULL,
          current_sources=CASE WHEN $3='ready' THEN $10 ELSE s.current_sources END,
          updated_at=now()
         WHERE CASE WHEN $11::timestamptz IS NULL
                THEN $3='building' OR s.build_status<>'building'
                  OR (s.build_fingerprint,s.build_source_commit) IS NOT DISTINCT FROM ($5,$6)
                ELSE s.build_status='building' AND s.build_started_at=$11 END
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
    .bind(&sources)
    .bind(input.claimed_at)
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

/// No recipe. The default branches are the same for every runtime, so this
/// ends the project's records without a snapshot on every runtime (a build
/// still running on another runtime records its own result). A project that
/// never had a snapshot keeps no record (status none). When some runtime has a
/// snapshot, each record keeps it, or is kept without one, with a failed build
/// that says why: [`request_base`] then finds a record on every runtime and
/// requests nothing until a source change, the daily build or a member does.
async fn record_none(pool: &sqlx::PgPool, input: &BuildRecord) -> AppResult<Value> {
    let runtime = input.runtime.as_str();
    let sources = sources_json(input.sources.as_deref())?;
    let mut tx = pool.begin().await?;
    if let Some(claimed_at) = input.claimed_at {
        let claimed: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM project_snapshots WHERE project_id=$1 AND runtime=$2
               AND build_status='building' AND build_started_at=$3 FOR UPDATE",
        )
        .bind(input.project_id)
        .bind(runtime)
        .bind(claimed_at)
        .fetch_optional(&mut *tx)
        .await?;
        if claimed.is_none() {
            return Err(AppError::Conflict(
                "A newer snapshot build is running for this project.".into(),
            ));
        }
    }
    sqlx::query(
        "DELETE FROM project_snapshots WHERE project_id=$1 AND current_image IS NULL
           AND (runtime=$2 OR build_status<>'building')
           AND NOT EXISTS(SELECT 1 FROM project_snapshots WHERE project_id=$1 AND current_image IS NOT NULL)",
    )
    .bind(input.project_id)
    .bind(runtime)
    .execute(&mut *tx)
    .await?;
    let rows: Vec<Value> = sqlx::query_scalar(
        "UPDATE project_snapshots s SET build_status='failed',build_log_tail=$3,build_sources=$4,build_image=NULL,build_base_image=NULL,build_finished_at=now(),updated_at=now()
         WHERE project_id=$1 AND (runtime=$2 OR (current_image IS NULL AND build_status<>'building'))
         RETURNING to_jsonb(s)",
    )
    .bind(input.project_id)
    .bind(runtime)
    .bind(
        input
            .log_tail
            .as_deref()
            .map(|log| tail(&crate::log_redact::redact(log)).to_owned())
            .unwrap_or_else(|| {
                "No repository's default branch has a .system/sandbox.Containerfile, so there is no snapshot to build.".to_owned()
            }),
    )
    .bind(&sources)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .find(|row| row["runtime"] == runtime)
        .map(view)
        .unwrap_or(Value::Null))
}

/// Queue a build for `trigger` unless one is already queued or running, so
/// concurrent triggers coalesce into one build. `None` when the project has
/// no record on `runtime`.
pub(crate) async fn request(
    pool: &sqlx::PgPool,
    project: Uuid,
    runtime: &str,
    trigger: BuildTrigger,
) -> AppResult<bool> {
    let result = sqlx::query(
        "UPDATE project_snapshots SET build_status='requested',build_trigger=$3,build_requested_by=NULL,build_requested_at=now(),
          build_fingerprint=NULL,build_source_commit=NULL,build_sources=NULL,build_image=NULL,build_base_image=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
         WHERE project_id=$1 AND runtime=$2 AND build_status IN ('ready','failed')",
    )
    .bind(project)
    .bind(runtime)
    .bind(trigger.as_str())
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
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

impl ClaimRequest {
    pub(crate) fn validate(&self) -> AppResult<()> {
        if self.runtimes.is_empty()
            || self.runtimes.len() > 2
            || self
                .runtimes
                .iter()
                .any(|runtime| !base_reference(&runtime.base_image))
        {
            return Err(AppError::Invalid(
                "Report each runtime once with its pinned thread image.".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn names(&self) -> Vec<&'static str> {
        self.runtimes
            .iter()
            .map(|runtime| runtime.runtime.as_str())
            .collect()
    }
}

/// The owner's runtimes changed or were reported: each runtime gets a record
/// for every project that has a snapshot on another runtime (a request or a
/// failure without one is not copied: it would build a project with no
/// recipe, or one only another runtime asked for), and a `base` build for
/// every ready snapshot built on an earlier thread image. A base build that
/// failed is not requested again here (the daily build, a push or a member
/// retries it), so a broken recipe cannot loop.
async fn request_base(pool: &sqlx::PgPool, runtime: &OwnerRuntime) -> AppResult<()> {
    let name = runtime.runtime.as_str();
    sqlx::query(
        "INSERT INTO project_snapshots(project_id,runtime,build_status,build_trigger)
         SELECT DISTINCT project_id,$1,'requested','base' FROM project_snapshots
          WHERE runtime<>$1 AND current_image IS NOT NULL
         ON CONFLICT DO NOTHING",
    )
    .bind(name)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE project_snapshots SET build_status='requested',build_trigger='base',build_requested_by=NULL,build_requested_at=now(),
          build_fingerprint=NULL,build_source_commit=NULL,build_sources=NULL,build_image=NULL,build_base_image=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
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
    input.validate()?;
    for runtime in &input.runtimes {
        request_base(pool, runtime).await?;
    }
    let runtimes = input.names();
    settle_absent(pool, &runtimes).await?;
    let row: Option<Value> = sqlx::query_scalar(
        "UPDATE project_snapshots s SET build_status='building',build_started_at=now(),build_finished_at=NULL,build_log_tail=NULL,build_image=NULL,build_base_image=NULL,updated_at=now()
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
    let started_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(row["build_started_at"].clone())
            .map_err(|error| AppError::Internal(error.into()))?;
    let organization: Uuid = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_one(pool)
        .await?;
    // An unreadable source is a failed build, not a build without a repository.
    let sources = match crate::source::project_sources(pool, project).await {
        Ok(sources) => sources,
        Err(error) => {
            tracing::warn!(%error, %project, "snapshot sources unreadable at claim");
            sqlx::query(
                "UPDATE project_snapshots SET build_status='failed',build_log_tail=$4,build_finished_at=now(),updated_at=now()
                 WHERE project_id=$1 AND runtime=$2 AND build_status='building' AND build_started_at=$3",
            )
            .bind(project)
            .bind(row["runtime"].as_str())
            .bind(started_at)
            .bind(format!(
                "Could not read this project's repositories: {}. Check Settings → Source, then rebuild.",
                source_error_message(&error)
            ))
            .execute(pool)
            .await?;
            return Ok(json!({"claim": null}));
        }
    };
    Ok(json!({"claim": {
        "snapshot": view(row),
        "organizationId": organization,
        "repositories": sources.iter().map(crate::source::SnapshotSource::claim).collect::<Vec<_>>(),
    }}))
}

/// A source error as a member may read it: internal failures carry no detail.
pub(crate) fn source_error_message(error: &AppError) -> String {
    match error {
        AppError::Database(_) | AppError::Internal(_) => "the source service failed".into(),
        other => other.to_string().trim_end_matches('.').to_owned(),
    }
}

/// Why a request for a runtime the owner does not report never builds.
pub(crate) fn absent_runtime(runtime: &str) -> String {
    format!(
        "This installation has no {runtime} runtime that builds snapshots, so there is no snapshot to build; threads do not run there."
    )
}

/// Builds requested for a runtime the owner does not report (the installation
/// has no such runtime, or it serves no snapshots) would wait forever: they
/// fail and show why nothing was built. A record is never removed here, so a
/// member's request stays visible even when the owner's report briefly lacks
/// a runtime; the member can request it again.
async fn settle_absent(pool: &sqlx::PgPool, reported: &[&'static str]) -> AppResult<()> {
    let absent: Vec<&str> = ["standard", "docker"]
        .into_iter()
        .filter(|runtime| !reported.contains(runtime))
        .collect();
    for runtime in absent {
        sqlx::query(
            "UPDATE project_snapshots SET build_status='failed',build_log_tail=$2,build_finished_at=now(),updated_at=now()
             WHERE runtime=$1 AND build_status='requested'",
        )
        .bind(runtime)
        .bind(absent_runtime(runtime))
        .execute(pool)
        .await?;
    }
    Ok(())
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
          build_fingerprint=NULL,build_source_commit=NULL,build_sources=NULL,build_image=NULL,build_base_image=NULL,build_log_tail=NULL,build_started_at=NULL,build_finished_at=NULL,updated_at=now()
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

/// `sv-<first 14 hex digits of the project ID>`: the template of a build's
/// candidate under verification on its target runtime.
pub fn verify_template_for(project: Uuid) -> String {
    format!("sv-{}", &project.simple().to_string()[..14])
}

/// The candidate of a verification placement: the building record's
/// `build_image` on that runtime. Access places it only from its candidate
/// repository and never serves it to a thread.
pub async fn candidate_for_placement(
    pool: &sqlx::PgPool,
    project: Uuid,
    template: Option<&str>,
    runtime: Option<&str>,
) -> AppResult<Option<CurrentSnapshot>> {
    let Some(template) = template else {
        return Ok(None);
    };
    if template != verify_template_for(project) {
        return Err(AppError::Forbidden);
    }
    let runtime = runtime
        .and_then(SnapshotRuntime::parse)
        .ok_or(AppError::Forbidden)?;
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT build_image,build_base_image FROM project_snapshots WHERE project_id=$1 AND runtime=$2 AND build_status='building' AND build_image IS NOT NULL",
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

/// The owner pushed a building record's candidate (`<repository>/candidate`)
/// and checks it on the target runtime next.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Candidate {
    pub project_id: Uuid,
    pub runtime: SnapshotRuntime,
    pub image: String,
    pub base_image: String,
}

pub async fn record_candidate(pool: &sqlx::PgPool, input: &Candidate) -> AppResult<Value> {
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
        .map_err(|_| AppError::Unavailable("Project snapshots need sandbox access.".into()))?;
    let bound_candidate = input
        .image
        .rsplit_once("@sha256:")
        .is_some_and(|(repository, _)| {
            repository.strip_suffix("/candidate").is_some_and(|served| {
                bound(
                    &format!("{served}@sha256:{}", "0".repeat(64)),
                    &tenant,
                    input.project_id,
                )
            })
        });
    if !pinned(&input.image) || !base_reference(&input.base_image) || !bound_candidate {
        return Err(AppError::Invalid(
            "A candidate must be pinned in the project's candidate repository.".into(),
        ));
    }
    let row: Option<Value> = sqlx::query_scalar(
        "UPDATE project_snapshots s SET build_image=$3,build_base_image=$4,updated_at=now()
         WHERE project_id=$1 AND runtime=$2 AND build_status='building' RETURNING to_jsonb(s)",
    )
    .bind(input.project_id)
    .bind(input.runtime.as_str())
    .bind(&input.image)
    .bind(&input.base_image)
    .fetch_optional(pool)
    .await?;
    row.map(view)
        .ok_or_else(|| AppError::Conflict("The snapshot build is not running.".into()))
}

async fn candidate_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Candidate>,
) -> AppResult<Json<Value>> {
    agent_access::owner_auth(&state, &headers).await?;
    Ok(Json(
        json!({"snapshot": record_candidate(&state.pool, &input).await?}),
    ))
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
            "sources": row["current_sources"], "readyAt": row["current_ready_at"],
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
            "logTail": row["build_log_tail"], "sources": row["build_sources"],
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
    // The runtimes this installation builds for; null until the owner reports them.
    let runtimes = runtimes::reported().map(|runtimes| {
        runtimes
            .into_iter()
            .map(SnapshotRuntime::as_str)
            .collect::<Vec<_>>()
    });
    Ok(Json(json!({
        "snapshots": snapshots(&state.pool, project).await?,
        "runtimes": runtimes,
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
    runtimes::require_reported(input.runtime)?;
    if crate::source::project_sources(&state.pool, project)
        .await?
        .is_empty()
    {
        return Err(AppError::Conflict(
            "Link a repository to this project first: the snapshot is built from its recipe."
                .into(),
        ));
    }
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
    let claimed = claim(&state.pool, &input).await?;
    runtimes::report(
        &input
            .runtimes
            .iter()
            .map(|runtime| runtime.runtime)
            .collect::<Vec<_>>(),
    );
    Ok(Json(claimed))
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

#[path = "project_snapshot_runtimes.rs"]
mod runtimes;
pub(crate) use runtimes::require_reported;

#[path = "project_snapshot_sources.rs"]
mod sources;

#[path = "project_snapshot_triggers.rs"]
mod triggers;
pub use triggers::{request_daily, run, source_changed};

#[cfg(test)]
#[path = "project_snapshots_tests.rs"]
mod tests;

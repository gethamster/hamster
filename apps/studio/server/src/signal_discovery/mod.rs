//! Studio-owned Signals analysis jobs and the links from their evidence to Threads.
mod failure;
pub(crate) mod github;
pub(crate) mod handoff;
#[cfg(test)]
mod handoff_tests;
pub mod incident_reader;
mod retry;
#[cfg(test)]
mod retry_tests;
mod worker;

use crate::{
    AppState, agent_access,
    auth::CurrentUser,
    error::{AppError, AppResult},
    system_mcp::feedback::maintenance,
    workspace,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub(crate) use handoff::CLIENT as HANDOFF_CLIENT;
pub(crate) use retry::retry_feedback;
pub use worker::start;

pub(crate) const CONVERSATION_PREFIX: &str = "signals-discovery:";
const INPUT_LIMIT: usize = 14_000;
const REFERENCE_LIMIT: usize = 2_048;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/github",
            get(github::read).put(github::save),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/suggestions",
            get(suggestions),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/suggestions/{id}/start",
            post(start_suggestion),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/feedback",
            get(list_feedback),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/handoff",
            get(handoff::read)
                .put(handoff::turn_on)
                .delete(handoff::turn_off),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/handoff/start-work",
            put(handoff::set_start_work),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/feedback/{id}/start",
            post(start_feedback),
        )
}

async fn list_feedback(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    Ok(private(
        maintenance::list(&state, user.user_id, org, project).await?,
    ))
}

async fn start_feedback(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Response> {
    Ok(private(
        maintenance::start(&state, user.user_id, org, project, id).await?,
    ))
}

// GitHub deliveries can share a Thread. Keep the ordinary suggestion index
// and the incident worker's thread_id semantics unchanged.
const SUGGESTION: &str = "SELECT id, org_id, project_id, kind, incident_id, title, summary,
    reference, analysis_input, state, conversation_id, dispatched_at, created_at, start_actor_id,
    COALESCE(github_thread_id,thread_id) AS thread_id, analysis_outcome,
    analysis_failure_code, analysis_finished_at FROM signals_discovery_jobs";

/// Discovery's suggested threads from the project's Signals evidence, newest first.
pub(crate) async fn suggestions_for(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "read").await?;
    let jobs = sqlx::query_as::<_, Job>(&format!(
        "WITH recent AS (
            {SUGGESTION} WHERE org_id=$1 AND project_id=$2 AND kind<>'incident'
            ORDER BY created_at DESC,id DESC LIMIT 100
         ), suggested AS (
            {SUGGESTION} WHERE org_id=$1 AND project_id=$2 AND kind<>'incident' AND state='suggested'
            ORDER BY created_at DESC,id DESC LIMIT 100
         )
         SELECT * FROM recent UNION ALL
         SELECT * FROM suggested WHERE NOT EXISTS (SELECT 1 FROM recent WHERE recent.id=suggested.id)
         ORDER BY created_at DESC,id DESC"
    ))
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let retryable = retry::retryable(state, actor, org, project, &jobs).await?;
    let mut items = Vec::with_capacity(jobs.len());
    for job in jobs {
        if job_visible(state, &job).await? {
            let can_retry = retryable.contains(&job.id);
            items.push(projection_for(state, actor, &job, can_retry).await?);
        }
    }
    Ok(json!({"items":items}))
}

async fn suggestions(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    Ok(private(
        suggestions_for(&state, user.user_id, org, project).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    operation_id: Uuid,
}

async fn start_suggestion(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<Start>,
) -> AppResult<Response> {
    if input.operation_id.is_nil() {
        return Err(AppError::Invalid("Provide a Thread operation ID.".into()));
    }
    Ok(private(
        start_suggested(&state, user.user_id, org, project, id).await?,
    ))
}

/// Starts the thread Discovery suggested, as the member's own `create`. Starting a started
/// suggestion returns it unchanged.
pub(crate) async fn start_suggested(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "create").await?;
    // Before the transaction: whether the member may see the evidence is read over connections
    // of its own, and may ask Signals. A suggestion's kind and reference never change.
    let suggested = suggestion(&state.pool, org, project, id, "").await?;
    if !job_visible(state, &suggested).await? {
        return Err(AppError::NotFound);
    }
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .sharing_revision()
        .check_in_tx(&mut tx, actor, org, project, "create")
        .await?;
    let job = suggestion(&mut *tx, org, project, id, "FOR UPDATE").await?;
    if job.analysis_input.is_some() && job.analysis_input != suggested.analysis_input {
        return Err(AppError::Conflict(
            "This evidence changed. Refresh it before starting a Thread.".into(),
        ));
    }
    if job.state == "started" {
        tx.commit().await?;
        return projection_for(state, actor, &job, false).await;
    }
    if job.state != "suggested" {
        return Err(AppError::Conflict(
            "Discovery has not suggested a Thread for this evidence.".into(),
        ));
    }

    // Reserve the actor before asking workspace creation to perform its own durable transaction.
    // A lost response is reconciled under the same actor and operation even on another replica.
    let starter = job.start_actor_id.unwrap_or(actor);
    sqlx::query("UPDATE signals_discovery_jobs SET start_actor_id=$2 WHERE id=$1")
        .bind(id)
        .bind(starter)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if starter != actor {
        return Err(AppError::Conflict(
            "A project member already started this Thread operation.".into(),
        ));
    }
    start_thread(state, &job, starter).await?;
    let completed = load_job(state, id).await?;
    projection_for(state, actor, &completed, false).await
}

/// The suggestion `id` of the project, read with `lock`.
async fn suggestion(
    db: impl sqlx::PgExecutor<'_>,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    lock: &str,
) -> AppResult<Job> {
    sqlx::query_as::<_, Job>(&format!(
        "{SUGGESTION} WHERE id=$1 AND org_id=$2 AND project_id=$3
         AND kind<>'incident' {lock}"
    ))
    .bind(id)
    .bind(org)
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(AppError::NotFound)
}

/// The investigation of the same trace in this project that still waits or runs, so a second
/// click opens it instead of starting another. A job past its age limit does not count: its
/// hand-off may be gone, and then nothing ends it. The lock is held until the caller's
/// transaction ends, so of two clicks at the same moment the later one sees the first one's
/// job. The caller's permission check already locks the organization's row, which puts them in
/// order too; this lock does not depend on that. A request sent again gets its own job back,
/// as before.
async fn running_trace(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    source_key: &str,
    reference: &Value,
) -> AppResult<Option<Job>> {
    let Some(trace) = reference["traceId"].as_str() else {
        return Ok(None);
    };
    let trace = trace.to_ascii_lowercase();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("signals-trace-investigation:{project}:{trace}"))
        .execute(&mut *conn)
        .await?;
    // A project that reads Product telemetry only is never shown a job from before that.
    Ok(sqlx::query_as(&format!(
        "SELECT {JOB_COLUMNS} FROM signals_discovery_jobs job
         WHERE org_id=$1 AND project_id=$2 AND kind='trace' AND state='pending'
           AND lower(reference->>'traceId')=$3 AND created_at>$6
           AND ($4::text IS DISTINCT FROM 'product' OR reference->>'scope'='product')
           AND NOT EXISTS (SELECT 1 FROM signals_discovery_jobs own
               WHERE own.project_id=$2 AND own.source_key=$5)
         ORDER BY created_at,id LIMIT 1"
    ))
    .bind(org)
    .bind(project)
    .bind(trace)
    .bind(reference["scope"].as_str())
    .bind(source_key)
    .bind(chrono::Utc::now() - worker::MAX_JOB_AGE)
    .fetch_optional(conn)
    .await?)
}

fn private(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

/// The connection the project's hand-off runs an investigation on, refused while it is off or
/// blocked: the investigation would only wait until it expires.
async fn running_handoff(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Uuid> {
    let grant_id = worker::grants(state)
        .await?
        .get(&project)
        .copied()
        .ok_or_else(|| {
            AppError::Conflict("Investigate is off for this project. A member who manages this project’s access can turn on “Analyze new incidents” in Telemetry settings.".into())
        })?;
    let stopped = || {
        AppError::Conflict(
            "Investigate has stopped for this project. See why in Telemetry settings.".into(),
        )
    };
    let grant = match agent_access::active_grant(state, grant_id, project).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => {
            return Err(stopped());
        }
        Err(error) => return Err(error),
    };
    if grant.org_id != org || grant.project_id != project {
        return Err(AppError::Forbidden);
    }
    if !handoff::worker_may_run(state, &grant).await? {
        return Err(stopped());
    }
    Ok(grant.id)
}

/// Whether the hand-off runs jobs on this connection: `claim` needs its cursor. The lock makes
/// turning the hand-off off, which deletes the cursor before it ends the waiting jobs, wait for
/// the jobs this transaction adds and end them too.
async fn handoff_held(conn: &mut PgConnection, project: Uuid, grant: Uuid) -> AppResult<bool> {
    let runs: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM signals_discovery_cursors WHERE project_id=$1 AND grant_id=$2 FOR KEY SHARE",
    )
    .bind(project)
    .bind(grant)
    .fetch_optional(conn)
    .await?;
    Ok(runs.is_some())
}

/// [`handoff_held`], for a person who waits for the answer.
async fn hold_handoff(conn: &mut PgConnection, project: Uuid, grant: Uuid) -> AppResult<()> {
    if handoff_held(conn, project, grant).await? {
        return Ok(());
    }
    Err(AppError::Conflict(
        "Investigate is not ready for this project yet. Try again in a minute.".into(),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn investigate(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    operation: Uuid,
    kind: &str,
    reference: Value,
    evidence: Value,
) -> AppResult<Value> {
    if !matches!(kind, "trace" | "metric") || operation.is_nil() {
        return Err(AppError::Invalid(
            "Choose trace or metric evidence to investigate.".into(),
        ));
    }
    state.authz.check(actor, org, project, "execute").await?;
    let grant = running_handoff(state, org, project).await?;
    let title = if kind == "trace" {
        "Investigate trace".to_owned()
    } else {
        format!(
            "Investigate {}",
            clipped(reference["name"].as_str().unwrap_or("metric"), 70)
        )
    };
    let source_key = format!("manual:{actor}:{operation}");
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "execute")
        .await?;
    if kind == "trace"
        && let Some(job) = running_trace(&mut tx, org, project, &source_key, &reference).await?
    {
        tx.commit().await?;
        return projection_for(state, actor, &job, false).await;
    }
    let request = NewJob {
        org,
        project,
        source_key,
        kind,
        incident_id: None,
        title,
        summary: String::new(),
        reference,
        analysis_input: Some(worker::analysis_input(kind, evidence)),
    };
    hold_handoff(&mut tx, project, grant).await?;
    let job = insert_job(&mut tx, &request).await?;
    if job.kind != kind || job.reference != request.reference {
        return Err(AppError::Conflict(
            "This investigation operation already identifies different evidence.".into(),
        ));
    }
    tx.commit().await?;
    projection_for(state, actor, &job, false).await
}

pub(crate) struct IncidentLink {
    pub thread_id: Option<Uuid>,
    pub work_state: Option<String>,
    /// Saved `analysis_outcome`, or `unknown` when this incident has none.
    pub analysis_outcome: &'static str,
    /// Saved `no_start_reason`: why Start work started nothing, when it would have.
    pub no_start_reason: Option<&'static str>,
    /// The summary sentence of Chief's saved analysis, without its observations and
    /// hypotheses, when it recommended work or found insufficient evidence, whether or not
    /// the incident opened a thread.
    pub analysis_summary: Option<String>,
}

/// What a reader may learn of a saved `no_start_reason`: the specific reason goes to the
/// hand-off recipient (and `permission` also to a project admin); everyone else gets `blocked`.
fn reader_no_start_reason(
    stored: Option<&str>,
    recipient: bool,
    manages_access: bool,
) -> Option<&'static str> {
    match stored? {
        "capacity" => Some(if recipient { "capacity" } else { "blocked" }),
        "timed_out" => Some(if recipient { "timed_out" } else { "blocked" }),
        "no_repository" => Some("no_repository"),
        "permission" => Some(if recipient || manages_access {
            "permission"
        } else {
            "blocked"
        }),
        _ => None,
    }
}

pub(crate) async fn incident_link(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    incident: Uuid,
) -> AppResult<IncidentLink> {
    state.authz.check(actor, org, project, "read").await?;
    let row = sqlx::query(
        "SELECT j.thread_id, j.analysis_outcome, j.no_start_reason, j.summary,
                c.actor_id AS handoff_actor, w.state AS work_state
         FROM signals_discovery_jobs j
         LEFT JOIN agent_connections c ON c.id=j.grant_id AND c.org_id=j.org_id
         LEFT JOIN team_work w
           ON w.thread_id=j.thread_id AND w.project_id=j.project_id AND w.org_id=j.org_id
         WHERE j.org_id=$1 AND j.project_id=$2 AND j.incident_id=$3
           AND j.kind='incident'",
    )
    .bind(org)
    .bind(project)
    .bind(incident)
    .fetch_optional(&state.pool)
    .await?;
    let (thread, stored, no_start, summary, handoff_actor, work_state) = match row {
        Some(row) => (
            row.get::<Option<Uuid>, _>("thread_id"),
            row.get::<Option<String>, _>("analysis_outcome"),
            row.get::<Option<String>, _>("no_start_reason"),
            row.get::<Option<String>, _>("summary"),
            row.get::<Option<Uuid>, _>("handoff_actor"),
            row.get::<Option<String>, _>("work_state"),
        ),
        None => (None, None, None, None, None, None),
    };
    let analysis_outcome = match stored.as_deref() {
        Some("suggested") => "suggested",
        Some("insufficient_evidence") => "insufficient_evidence",
        Some("failed") => "failed",
        _ => "unknown",
    };
    let thread_id = visible_thread(state, actor, org, thread).await?;
    let stored_reason = no_start.as_deref().filter(|_| work_state.is_none());
    let recipient = handoff_actor == Some(actor);
    // Only a permission reason read by someone who is not the recipient needs the admin check.
    let manages_access = if stored_reason == Some("permission") && !recipient {
        match state
            .authz
            .check(actor, org, project, "manage_access")
            .await
        {
            Ok(()) => true,
            Err(AppError::Forbidden | AppError::NotFound) => false,
            Err(error) => return Err(error),
        }
    } else {
        false
    };
    let no_start_reason = reader_no_start_reason(stored_reason, recipient, manages_access);
    Ok(IncidentLink {
        thread_id,
        work_state: thread_id.and(work_state),
        analysis_outcome,
        no_start_reason,
        analysis_summary: summary
            .filter(|_| matches!(analysis_outcome, "insufficient_evidence" | "suggested"))
            .and_then(|summary| {
                let text = summary.split("\n\nObservations\n").next()?;
                let text = text.split("\n\nHypotheses\n").next()?;
                let mut paragraphs = text.split("\n\n").map(str::trim);
                paragraphs
                    .find(|paragraph| !paragraph.is_empty())
                    .map(str::to_owned)
            }),
    })
}

pub(crate) async fn incident_for_thread(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT incident_id FROM signals_discovery_jobs
         WHERE org_id=$1 AND project_id=$2 AND thread_id=$3 AND kind='incident'
         ORDER BY (reference->>'observedAt')::timestamptz DESC NULLS LAST,
                  incident_id DESC NULLS LAST LIMIT 1",
    )
    .bind(org)
    .bind(project)
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?
    .flatten())
}

/// `Job`'s columns. Statements name them: after a migration adds a column, PostgreSQL refuses
/// a prepared `SELECT *` on connections that are still open.
const JOB_COLUMNS: &str = "id,org_id,project_id,kind,incident_id,title,summary,reference,\
    analysis_input,state,conversation_id,dispatched_at,created_at,start_actor_id,thread_id,\
    analysis_outcome,analysis_failure_code,analysis_finished_at";

#[derive(sqlx::FromRow)]
struct Job {
    id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    kind: String,
    incident_id: Option<Uuid>,
    title: String,
    summary: String,
    reference: Value,
    analysis_input: Option<Value>,
    state: String,
    conversation_id: Option<Uuid>,
    dispatched_at: Option<chrono::DateTime<chrono::Utc>>,
    created_at: chrono::DateTime<chrono::Utc>,
    start_actor_id: Option<Uuid>,
    thread_id: Option<Uuid>,
    analysis_outcome: Option<String>,
    analysis_failure_code: Option<String>,
    analysis_finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

struct NewJob<'a> {
    org: Uuid,
    project: Uuid,
    source_key: String,
    kind: &'a str,
    incident_id: Option<Uuid>,
    title: String,
    summary: String,
    reference: Value,
    analysis_input: Option<Value>,
}

async fn insert_job(conn: &mut PgConnection, request: &NewJob<'_>) -> AppResult<Job> {
    if serde_json::to_vec(&request.reference).map_or(true, |data| data.len() > REFERENCE_LIMIT) {
        return Err(AppError::Invalid(
            "The Signals evidence reference is too large.".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,incident_id,title,summary,reference,analysis_input)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT (project_id,source_key) DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(request.org)
    .bind(request.project)
    .bind(&request.source_key)
    .bind(request.kind)
    .bind(request.incident_id)
    .bind(&request.title)
    .bind(&request.summary)
    .bind(&request.reference)
    .bind(&request.analysis_input)
    .execute(&mut *conn)
    .await?;
    Ok(sqlx::query_as(&format!(
        "SELECT {JOB_COLUMNS} FROM signals_discovery_jobs
         WHERE org_id=$1 AND project_id=$2 AND source_key=$3"
    ))
    .bind(request.org)
    .bind(request.project)
    .bind(&request.source_key)
    .fetch_one(conn)
    .await?)
}

async fn load_job(state: &AppState, id: Uuid) -> AppResult<Job> {
    Ok(sqlx::query_as(&format!(
        "SELECT {JOB_COLUMNS} FROM signals_discovery_jobs WHERE id=$1"
    ))
    .bind(id)
    .fetch_one(&state.pool)
    .await?)
}

pub(crate) async fn visible_thread(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Option<Uuid>,
) -> AppResult<Option<Uuid>> {
    let Some(thread) = thread else {
        return Ok(None);
    };
    match state.authz.check(actor, org, thread, "read").await {
        Ok(()) => Ok(Some(thread)),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// A job as the page and MCP show it. A failed one says why in place of its summary.
async fn projection_for(
    state: &AppState,
    actor: Uuid,
    job: &Job,
    can_retry: bool,
) -> AppResult<Value> {
    let summary = if job.state == "failed" {
        failure::sentence(job.analysis_failure_code.as_deref())
    } else {
        &job.summary
    };
    Ok(json!({
        "id": job.id,
        "kind": job.kind,
        "title": job.title,
        "summary": summary,
        "status": job.state,
        "created_at": job.created_at,
        "finished_at": job.analysis_finished_at,
        "can_retry": can_retry,
        "thread_id": visible_thread(state, actor, job.org_id, job.thread_id).await?,
        "evidence": job.reference,
    }))
}

async fn start_thread(state: &AppState, job: &Job, actor: Uuid) -> AppResult<()> {
    if !job_visible(state, job).await? {
        return Err(AppError::NotFound);
    }
    let request = thread_request(job);
    let thread =
        workspace::create_thread_in_context(state, actor, request, Some(job.project_id)).await?;
    let thread = workspace::payload_id(&thread, "id")?;
    sqlx::query(
        "UPDATE signals_discovery_jobs SET state='started',thread_id=$2 WHERE id=$1 AND
         (thread_id IS NULL OR thread_id=$2)",
    )
    .bind(job.id)
    .bind(thread)
    .execute(&state.pool)
    .await?;
    Ok(())
}

fn thread_request(job: &Job) -> workspace::CreateThread {
    let reference = if let Some(incident) = job.incident_id {
        format!("Signals incident {incident}")
    } else {
        format!("Signals suggestion {}", job.id)
    };
    let mut idea = format!("{}\n\n{}\n\n{}", job.title, job.summary, reference);
    if let Some(context) = worker::fleet_thread_context(&job.reference) {
        idea.push_str("\n\n");
        idea.push_str(&context);
    }
    if idea.len() > workspace::IDEA_MAX {
        let mut end = workspace::IDEA_MAX;
        while !idea.is_char_boundary(end) {
            end -= 1;
        }
        idea.truncate(end);
    }
    workspace::CreateThread {
        org_id: job.org_id,
        project_id: Some(job.project_id),
        idea,
        operation_id: format!("signals-thread:{}", job.id),
        attachment_ids: vec![],
    }
}

/// The message Start work drafts its scope from: the thread's idea, led for an application
/// incident by a first step the delivery sandbox can take with the project's code alone.
/// Chief's analysis may recommend production traces or logs the sandbox cannot read.
fn work_scope(job: &Job, record: Option<&Value>) -> String {
    let idea = thread_request(job).idea;
    match record {
        Some(record) if worker::application_incident(&job.reference, &record["evidence"]) => {
            format!(
                "Find the reported route and error in the project repositories. Make a bounded \
                 fix only if the code and incident evidence support it. If a fix still needs \
                 production traces or logs, ask for the specific missing evidence.\n\n\
                 Incident analysis (context):\n\n{idea}"
            )
        }
        _ => idea,
    }
}

/// How long after the issue's thread merged its change a recurrence waits on that thread
/// while Signals shows the failing instances still run code from before the merge.
const FIX_HOLD: chrono::TimeDelta = chrono::TimeDelta::hours(24);

/// Most work Start work keeps open in a project at once. A deploy that breaks many routes
/// opens an incident for each, and each would start its own work; past this the member is
/// told and starts the rest themselves. An installation runs three thread sandboxes at once
/// by default, so more open work would only wait in that queue.
const OPEN_WORK_LIMIT: i64 = 3;

pub(crate) async fn is_initial_auto_start(pool: &sqlx::PgPool, thread: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM team_work w JOIN signals_discovery_jobs j ON j.thread_id=w.thread_id
            WHERE w.thread_id=$1 AND j.kind='incident' AND j.incident_id IS NOT NULL
              AND w.start_operation='signals-incident:' || j.id::text
              AND NOT EXISTS (SELECT 1 FROM team_delivery_retries r WHERE r.thread_id=w.thread_id)
              AND NOT EXISTS (
                  SELECT 1 FROM team_deliveries d
                  WHERE d.thread_id=w.thread_id AND d.state='delivered' AND d.sequence > (
                      SELECT min(first.sequence) FROM team_deliveries first
                      WHERE first.thread_id=w.thread_id
                  )
              )
        )",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?)
}

/// Records an incident on its Signals issue's thread and, with the hand-off's Start work on,
/// starts work there. Returns what the hand-off member must be told, if anything.
///
/// The issue's newest thread takes each recurrence. With Start work on, it does so only until
/// that thread's own change merges, since a thread holds one piece of work, unless Signals
/// shows every failing instance on a revision merged before that change: the fix has not
/// reached them, so the recurrence joins the merged thread, for up to [`FIX_HOLD`] after the
/// merge. An incident with no thread to join opens the issue's next thread only when Start
/// work is on and Chief's analysis suggested work, and the member is told when that happens
/// past the hold; otherwise the incident ends with its outcome and no thread, since a thread
/// Start work cannot act on would stay empty.
///
/// Work starts when Chief suggested it, Signals still has the incident open, the incident is
/// not this worker's own failure ([`discovery_failure`]), the thread has no work yet, the
/// project has under [`OPEN_WORK_LIMIT`] incidents' work open, and it has a repository
/// selected in Source ([`source_selected`]). A start held back by that limit or by no
/// repository, refused by the member's rights, or failing until the job's age limit saves
/// its [`NoStart`] reason on the job, tells the member, and leaves the thread without work.
/// A retry reuses the job's thread.
async fn record_incident(
    state: &AppState,
    grant: &agent_access::Grant,
    job: &Job,
) -> AppResult<Option<String>> {
    let start_work: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM signals_discovery_settings
         WHERE project_id=$1 AND grant_id=$2 AND start_work)",
    )
    .bind(job.project_id)
    .bind(grant.id)
    .fetch_one(&state.pool)
    .await?;
    let wants_work = start_work && job.analysis_outcome.as_deref() == Some("suggested");
    let issue = job.reference["findingId"]
        .as_str()
        .filter(|id| !id.is_empty());
    let newest = match (job.thread_id, issue) {
        (None, Some(issue)) if start_work => newest_issue_thread(&state.pool, job, issue).await?,
        _ => None,
    };
    let merged = match newest {
        Some((thread, false)) => crate::team_work::change_merged(&state.pool, thread).await?,
        _ => false,
    };
    let incident = match (wants_work || merged).then_some(()) {
        Some(()) => match worker::incident_record(state, job).await {
            Err(error) if merged && job.created_at + worker::MAX_JOB_AGE > chrono::Utc::now() => {
                return Err(error);
            }
            read => Some(read),
        },
        None => None,
    };
    let fix_merged_at = match (newest.filter(|_| merged), &incident) {
        (Some((thread, false)), Some(Ok(record))) => {
            crate::telemetry::fix_not_deployed(state, job.project_id, thread, record).await?
        }
        _ => None,
    };
    let held = fix_merged_at.is_some_and(|at| chrono::Utc::now() < at + FIX_HOLD);
    let start = wants_work
        && !matches!(&incident, Some(Ok(record))
            if record["status"] != "open" || discovery_failure(record));

    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("signals-issue-thread:{}", job.project_id))
        .execute(&mut *tx)
        .await?;
    let pending: bool = sqlx::query_scalar(
        "SELECT state='thread_pending' FROM signals_discovery_jobs WHERE id=$1 FOR UPDATE",
    )
    .bind(job.id)
    .fetch_one(&mut *tx)
    .await?;
    if !pending {
        return Ok(None);
    }
    let mut notice = None;
    let thread = if let Some(thread) = job.thread_id {
        thread
    } else {
        let current = match issue {
            Some(issue) => newest_issue_thread(&mut *tx, job, issue).await?,
            None => None,
        };
        let join = match current {
            Some((_, true)) => None,
            Some((thread, false)) if current == newest => (!merged || held).then_some(thread),
            Some((thread, false)) if start_work => {
                (!crate::team_work::change_merged(&mut *tx, thread).await?).then_some(thread)
            }
            Some((thread, false)) => Some(thread),
            None => None,
        };
        match join {
            Some(thread) => {
                state
                    .authz
                    .check_in_tx(
                        &mut tx,
                        grant.actor_id,
                        job.org_id,
                        job.project_id,
                        "create",
                    )
                    .await?;
                thread
            }
            None if !wants_work => {
                sqlx::query(
                    "UPDATE signals_discovery_jobs SET state=COALESCE(analysis_outcome,'failed')
                     WHERE id=$1",
                )
                .bind(job.id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Ok(None);
            }
            None => {
                let thread = workspace::create_thread_in_tx(
                    state,
                    &mut tx,
                    grant.actor_id,
                    thread_request(job),
                    Some(job.project_id),
                    Some(&job.title),
                )
                .await?;
                if let Some((predecessor, _)) = current {
                    match state
                        .authz
                        .check_in_tx(&mut tx, grant.actor_id, job.org_id, predecessor, "read")
                        .await
                    {
                        Ok(()) => {
                            workspace::lifecycle::follow_in_tx(
                                state,
                                &mut tx,
                                job.org_id,
                                grant.actor_id,
                                thread,
                                &json!({"threadId":predecessor}),
                            )
                            .await?
                        }
                        Err(AppError::Forbidden | AppError::NotFound) => {}
                        Err(error) => return Err(error),
                    }
                }
                if fix_merged_at.is_some() && current == newest {
                    notice = Some(format!(
                        "The fix merged on the Signals issue's thread {} still had not reached \
                         the failing instances {} hours after it merged, so incident {} opened \
                         the issue's next thread {thread}.",
                        newest.map_or(thread, |(predecessor, _)| predecessor),
                        FIX_HOLD.num_hours(),
                        job.incident_id.unwrap_or(job.id),
                    ));
                }
                thread
            }
        }
    };
    sqlx::query(
        "UPDATE signals_discovery_jobs SET thread_id=$2,
         state=CASE WHEN $3 THEN state ELSE 'started' END WHERE id=$1",
    )
    .bind(job.id)
    .bind(thread)
    .bind(start)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if !start {
        return Ok(notice);
    }

    // Counted and started under one lock, so passes on other workers cannot both take the
    // last place. A retry's own work is not counted against it.
    let mut room = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("signals-start-work:{}", job.project_id))
        .execute(&mut *room)
        .await?;
    let open: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM team_work WHERE project_id=$1 AND thread_id<>$2
         AND start_operation LIKE 'signals-incident:%' AND state NOT IN {}",
        crate::team_work::ENDED
    ))
    .bind(job.project_id)
    .bind(thread)
    .fetch_one(&mut *room)
    .await?;
    let started = match incident {
        _ if open >= OPEN_WORK_LIMIT => Ok(Err(NoStart::Capacity)),
        Some(Err(error)) => Err(error),
        _ => match new_start_without_source(&mut room, state, job, thread).await {
            Ok(true) => Ok(Err(NoStart::NoRepository)),
            Ok(false) => crate::team_work::start_in_thread(
                state,
                grant,
                thread,
                &format!("signals-incident:{}", job.id),
                &job.title,
                &work_scope(job, incident.as_ref().and_then(|read| read.as_ref().ok())),
                job.incident_id,
            )
            .await
            .map(Ok),
            Err(error) => Err(error),
        },
    };
    room.commit().await?;
    let refused = match started {
        Ok(Err(reason)) => Some(reason),
        Ok(Ok(crate::team_work::ThreadStart::MemberLacks(permission))) => {
            Some(NoStart::Permission(permission))
        }
        Ok(Ok(_)) => None,
        Err(error) if job.created_at + worker::MAX_JOB_AGE > chrono::Utc::now() => {
            return Err(error);
        }
        Err(error) => {
            tracing::warn!(job = %job.id, project = %job.project_id, %error,
                "Signals Discovery stopped trying to start this incident's work");
            Some(NoStart::TimedOut)
        }
    };
    sqlx::query(
        "UPDATE signals_discovery_jobs SET state='started',no_start_reason=$2
         WHERE id=$1 AND state='thread_pending'",
    )
    .bind(job.id)
    .bind(refused.map(NoStart::key))
    .execute(&state.pool)
    .await?;
    let refused = refused
        .and_then(|reason| reason.notice(state.config.origin(), job.project_id, job.incident_id?));
    Ok(match (notice, refused) {
        (Some(notice), Some(refused)) => Some(format!("{refused}\n\n{notice}")),
        (notice, refused) => notice.or(refused),
    })
}

/// Why Start work started nothing for an incident whose analysis recommended work. Saved on
/// the job (`no_start_reason`) and shown once in the incident's Activity; for every reason
/// but a missing repository the hand-off member's agents are also told.
#[derive(Clone, Copy)]
enum NoStart {
    Capacity,
    Permission(&'static str),
    TimedOut,
    NoRepository,
}

impl NoStart {
    fn key(self) -> &'static str {
        match self {
            Self::Capacity => "capacity",
            Self::Permission(_) => "permission",
            Self::TimedOut => "timed_out",
            Self::NoRepository => "no_repository",
        }
    }

    fn notice(self, origin: &str, project: Uuid, incident: Uuid) -> Option<String> {
        let reason = match self {
            Self::Capacity => {
                format!("The project already has {OPEN_WORK_LIMIT} incidents' work open.")
            }
            Self::Permission(permission) => format!(
                "You need the project's {permission} permission. Ask a project admin for access."
            ),
            Self::TimedOut => format!(
                "Start work could not start within {} hours of the incident arriving.",
                worker::MAX_JOB_AGE.num_hours()
            ),
            Self::NoRepository => return None,
        };
        Some(format!(
            "Work did not start. {reason} [Open incident](\
             {origin}/projects/{project}/incidents/{incident})"
        ))
    }
}

#[test]
fn signals_no_start_notice_names_the_reason_and_links_the_incident() {
    let origin = "https://studio.example";
    let project = Uuid::new_v4();
    let incident = Uuid::new_v4();
    let investigation = format!("{origin}/projects/{project}/incidents/{incident}");
    for (reason, text) in [
        (
            NoStart::Capacity,
            "The project already has 3 incidents' work open.",
        ),
        (
            NoStart::Permission("approve"),
            "You need the project's approve permission. Ask a project admin for access.",
        ),
        (
            NoStart::TimedOut,
            "Start work could not start within 2 hours of the incident arriving.",
        ),
    ] {
        assert_eq!(
            reason.notice(origin, project, incident),
            Some(format!(
                "Work did not start. {text} [Open incident]({investigation})"
            ))
        );
    }
    assert_eq!(
        NoStart::NoRepository.notice(origin, project, incident),
        None
    );
}

/// Whether the project has a repository selected in Source. Start work needs one to change
/// code. A selection Source cannot bind (an Our Git repository with no remote) still counts
/// as selected: the start then fails as it would without this check.
pub(super) async fn source_selected(state: &AppState, org: Uuid, project: Uuid) -> AppResult<bool> {
    let mut conn = state.pool.acquire().await?;
    match crate::source::project_sources_in(&mut conn, project, org).await {
        Ok(sources) => Ok(!sources.is_empty()),
        Err(AppError::Unavailable(_)) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Whether this would be a new start on a project with no repository selected. A thread
/// that already has work, including this job's own start replayed after it committed, is
/// left to [`crate::team_work::start_in_thread`], which reports it or repairs its binding.
async fn new_start_without_source(
    room: &mut sqlx::PgConnection,
    state: &AppState,
    job: &Job,
    thread: Uuid,
) -> AppResult<bool> {
    let has_work: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1)")
            .bind(thread)
            .fetch_one(room)
            .await?;
    Ok(!has_work && !source_selected(state, job.org_id, job.project_id).await?)
}

/// The newest thread of the incident's Signals issue, if it has one.
async fn newest_issue_thread(
    conn: impl sqlx::PgExecutor<'_>,
    job: &Job,
    issue: &str,
) -> AppResult<Option<(Uuid, bool)>> {
    Ok(sqlx::query_as(
        "SELECT j.thread_id, EXISTS(
             SELECT 1 FROM thread_closures c WHERE c.thread_id=r.id AND c.state='closed'
         ) FROM signals_discovery_jobs j JOIN resources r ON r.id=j.thread_id
         WHERE j.org_id=$1 AND j.project_id=$2 AND j.kind='incident'
             AND j.reference->>'findingId'=$3
         ORDER BY r.created_at DESC,r.id DESC LIMIT 1",
    )
    .bind(job.org_id)
    .bind(job.project_id)
    .bind(issue)
    .fetch_optional(conn)
    .await?)
}

/// Whether a Signals incident record reports this worker's own failure: Studio's platform
/// telemetry under the `discovery` service, on one of the two operations the worker
/// reports failures under (`signals.advance` in `worker::run_one`, `analysis.complete` in
/// `worker::settle`). Other `discovery` operations, such as Chief's own turns, are not.
fn discovery_failure(incident: &Value) -> bool {
    let evidence = &incident["evidence"];
    evidence["service"] == "discovery"
        && matches!(
            evidence["fleet"]["operation"].as_str(),
            Some(worker::ANALYSIS_OPERATION | worker::ADVANCE_OPERATION)
        )
}

/// Recheck stored jobs before exposing evidence or resuming work after a policy change.
async fn job_visible(state: &AppState, job: &Job) -> AppResult<bool> {
    use crate::integrations::clients::{Clients, signals_scope::contains_internal_scope};
    let (tenant, backend) = worker::project_binding(state, job.org_id, job.project_id).await?;
    let client = Clients::configured(job.org_id)?.within_signals_project(job.project_id);
    if !client.product_telemetry(&backend, &tenant)? {
        return Ok(true);
    }
    if contains_internal_scope(&job.reference)
        || job
            .analysis_input
            .as_ref()
            .is_some_and(contains_internal_scope)
    {
        return Ok(false);
    }
    if let Some(incident) = job.incident_id {
        return match client
            .signals_read(
                &backend,
                &tenant,
                &["v1", "incidents", &incident.to_string()],
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(AppError::NotFound) => Ok(false),
            Err(error) => Err(error),
        };
    }
    Ok(matches!(job.kind.as_str(), "feedback" | "github") || job.reference["scope"] == "product")
}

fn clipped(text: &str, max: usize) -> String {
    text.trim()
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .take(max)
        .collect()
}

/// The database names an isolated Signals conversation and its one authorized grant.
pub(crate) async fn confine(
    state: &AppState,
    context: &mut crate::intelligence::ExecutionContext,
    capability: &str,
) -> AppResult<()> {
    let Some(id) = context.conversation_id else {
        return Ok(());
    };
    let row = sqlx::query(
        "SELECT j.id,j.grant_id,j.state,j.dispatched_at,e.grant_id IS NOT NULL AS enrolled
         FROM agent_conversations c
         LEFT JOIN signals_discovery_jobs j ON j.conversation_id=c.id
         LEFT JOIN signals_discovery_cursors e ON e.project_id=j.project_id AND e.grant_id=j.grant_id
         WHERE c.id=$1 AND c.isolated AND starts_with(c.creation_operation,$2)",
    )
    .bind(id)
    .bind(CONVERSATION_PREFIX)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        return Ok(());
    };
    context.capabilities.retain(|cap| cap == "context");
    let job: Option<Uuid> = row.get("id");
    let job = load_job(state, job.ok_or(AppError::Forbidden)?).await?;
    if !job_visible(state, &job).await? {
        return Err(AppError::Forbidden);
    }
    let grant: Option<Uuid> = row.get("grant_id");
    if grant.is_none()
        || !row.get::<bool, _>("enrolled")
        || context.external_grant_id != grant
        || row.get::<Option<String>, _>("state").as_deref() != Some("pending")
        || row
            .get::<Option<chrono::DateTime<chrono::Utc>>, _>("dispatched_at")
            .is_some_and(|started| started + worker::JOB_DEADLINE <= chrono::Utc::now())
        || !matches!(
            capability,
            "context"
                | "model.selection"
                | "telemetry.inference"
                | "telemetry.agent"
                | "budget.policy"
                | "budget.reserve"
                | "budget.settle"
        )
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

#[cfg(test)]
mod no_start_reason_tests {
    use super::reader_no_start_reason;

    #[test]
    fn a_reader_who_is_not_the_recipient_or_an_admin_never_sees_permission() {
        assert_eq!(
            reader_no_start_reason(Some("permission"), false, false),
            Some("blocked")
        );
        assert_eq!(
            reader_no_start_reason(Some("permission"), false, true),
            Some("permission")
        );
        assert_eq!(
            reader_no_start_reason(Some("permission"), true, false),
            Some("permission")
        );
    }

    #[test]
    fn other_reasons_reach_only_the_recipient() {
        for reason in ["capacity", "timed_out"] {
            assert_eq!(
                reader_no_start_reason(Some(reason), false, true),
                Some("blocked")
            );
            assert_eq!(
                reader_no_start_reason(Some(reason), true, false),
                Some(reason)
            );
        }
        assert_eq!(
            reader_no_start_reason(Some("no_repository"), false, false),
            Some("no_repository")
        );
        assert_eq!(reader_no_start_reason(None, true, true), None);
    }
}

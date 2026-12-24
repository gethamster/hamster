//! Team knowledge workspace placement (ADR 0006): one sandbox per project
//! hosting Chief sessions for many members. Same key scheme, owner protocol and
//! no-fallback routing as thread minions, scoped to the project's Chief
//! conversations; thread-work conversations never route here. An idle workspace
//! is stopped by its owner and woken by the next Chief message (ADR 0007).
use super::*;
use hmac::{Hmac, Mac};
use studio_core::PRODUCT_NAME;

const KEY_CONTEXT: &[u8] = b"system-team-workspace:v1:";
pub(super) const WAKING: &str = "The team workspace is waking; retry shortly.";
/// No active generation yet: the sandbox is starting, which can take minutes (the owner
/// gives the sandbox four minutes and its agent 150 s more). A Chief pane message and a
/// bot's new ask stay queued meanwhile; a thread message or a follow-up ask is not
/// delivered and is sent again.
pub(crate) const STARTING: &str = "Chief's workspace is starting. This takes about 10 seconds, or a few minutes if it was stopped.";
const RECOVERING: &str =
    "Chief's workspace is recovering. An automatic start attempt is in progress.";
/// A workspace that has never started: `phase` is `requested` only before the first start,
/// so no message has reached it. People read this in Web Chief while the first start is
/// queued, so it says what they see, not the internal phase.
pub(crate) const REQUESTED: &str = "Starting Chief…";

/// The sandbox budget has no free slot (`capacity::hold_workspaces`).
pub(crate) const NO_ROOM: &str = "All sandboxes are in use. Chief's workspace starts when one is free. This can take some minutes.";
/// The owner keeps retrying a start that finds no free machine capacity. The workspace
/// keeps its sandbox and disk meanwhile (`sandbox_owner/workspace/start_wait.rs`).
pub(crate) const NO_SPACE: &str = "Chief's workspace is waiting for space to start. It starts by itself when space is free. This can take some minutes.";
/// The owner starts the same workspace again after a start that did not finish in time.
pub(crate) const START_SLOW: &str = "Chief's workspace took too long to start. The next attempt starts by itself. This can take some minutes.";
/// Whether a message waits for the workspace to start for a reason people are told.
pub(crate) fn waits_to_start(error: &AppError) -> bool {
    matches!(error, AppError::Unavailable(message)
        if matches!(message.as_str(), NO_ROOM | NO_SPACE | START_SLOW))
}
/// A background copy or an event stream found the workspace asleep and left it asleep.
const SLEEPING: &str = "Chief's workspace is asleep. Send Chief a message to wake it.";

/// A workspace or agent session that is still starting, waking or asleep: background
/// loops retry it, so it is not a platform failure. Other `Unavailable` errors are.
pub fn is_starting(error: &AppError) -> bool {
    match error {
        AppError::AgentSessionStarting => true,
        AppError::Unavailable(message) => {
            matches!(
                message.as_str(),
                WAKING
                    | STARTING
                    | RECOVERING
                    | REQUESTED
                    | SLEEPING
                    | NO_ROOM
                    | NO_SPACE
                    | START_SLOW
            )
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub project: Uuid,
    pub org: Uuid,
    /// The application revision this generation booted with, when its owner reported it.
    pub revision: Option<String>,
}

fn secret() -> AppResult<String> {
    studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .ok()
        .filter(|s| s.len() >= 32)
        .ok_or(AppError::Unauthorized)
}

pub(crate) fn binding_key(secret: &str, binding: Uuid) -> AppResult<String> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| AppError::Unauthorized)?;
    mac.update(KEY_CONTEXT);
    mac.update(binding.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Canonical SQL predicate selecting Chief conversations placed in a project's team workspace
/// (table alias `c` for `agent_conversations`). Excludes `team_work` delivery conversations and
/// non-`system-agent` conversations so workspace placement (`chief_project`) and workspace
/// transcript sync (`transcripts::active_workspace_conversations`) stay locked 1:1.
macro_rules! workspace_conversation_predicate {
    () => {
        "c.application_id = 'system-agent' AND NOT EXISTS (SELECT 1 FROM team_work tw WHERE tw.conversation_id = c.id)"
    };
}
pub(crate) use workspace_conversation_predicate;

/// Chief conversation's project when it is eligible for workspace placement.
async fn chief_project(state: &AppState, conversation: Uuid) -> AppResult<Option<(Uuid, Uuid)>> {
    const QUERY: &str = concat!(
        "SELECT c.project_id, c.org_id FROM agent_conversations c WHERE c.id = $1 AND c.project_id IS NOT NULL AND ",
        workspace_conversation_predicate!()
    );
    Ok(sqlx::query(QUERY)
        .bind(conversation)
        .fetch_optional(&state.pool)
        .await?
        .map(|r| (r.get("project_id"), r.get("org_id"))))
}

pub(crate) async fn placed(state: &AppState, conversation: Uuid) -> AppResult<bool> {
    let Some((project, _)) = chief_project(state, conversation).await? else {
        return Ok(false);
    };
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_workspaces WHERE project_id=$1)")
            .bind(project)
            .fetch_one(&state.pool)
            .await?,
    )
}

/// Best-effort pre-warm of an active project's Chief team workspace (for example when a linked
/// member opens Slack's agent split pane). Wakes a sleeping/stopping workspace or activates an
/// idle one without starting any Chief turn; returns `Ok(true)` when a wake/activation was
/// recorded.
pub(crate) async fn prewarm_project(pool: &sqlx::PgPool, project_id: Uuid) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let Some((phase, archived, has_failure)) = sqlx::query_as::<_, (String, bool, bool)>(
        "SELECT w.phase, p.archived_at IS NOT NULL, w.start_failure_class IS NOT NULL \
         FROM team_workspaces w JOIN projects p ON p.id = w.project_id \
         WHERE w.project_id = $1 FOR UPDATE OF w",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(false);
    };
    if archived || has_failure {
        tx.commit().await?;
        return Ok(false);
    }
    let warmed = match phase.as_str() {
        "idle" => {
            sqlx::query(
                "UPDATE team_workspaces SET phase='active', last_activity_at=now(), updated_at=now() WHERE project_id=$1",
            )
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
            true
        }
        "suspended" | "stopping" => {
            sqlx::query(
                "UPDATE team_workspaces SET wake_requested_at=COALESCE(wake_requested_at,now()), updated_at=now() WHERE project_id=$1",
            )
            .bind(project_id)
            .execute(&mut *tx)
            .await?;
            true
        }
        _ => false,
    };
    tx.commit().await?;
    Ok(warmed)
}

/// Active binding and key for a verified workspace callback.
pub(crate) async fn active(state: &AppState, id: Uuid) -> AppResult<(Binding, String)> {
    let row = sqlx::query("SELECT b.project_id,b.application_revision,w.org_id FROM team_workspace_bindings b JOIN team_workspaces w ON w.project_id=b.project_id AND w.generation=b.generation WHERE b.id=$1 AND b.state='active' AND w.phase IN ('starting','active')")
        .bind(id).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    Ok((
        Binding {
            project: row.get("project_id"),
            org: row.get("org_id"),
            revision: row.get("application_revision"),
        },
        binding_key(&secret()?, id)?,
    ))
}

/// The binding may act only for its own project's Chief conversations.
pub(crate) async fn admits(
    state: &AppState,
    binding: &Binding,
    conversation: Uuid,
) -> AppResult<bool> {
    Ok(chief_project(state, conversation)
        .await?
        .is_some_and(|(p, o)| p == binding.project && o == binding.org))
}

pub(crate) async fn route(
    state: &AppState,
    conversation: Uuid,
) -> AppResult<Option<minion::Route>> {
    routed(state, conversation, true).await
}

/// Required reads count as workspace activity.
pub(crate) async fn read_route(
    state: &AppState,
    conversation: Uuid,
) -> AppResult<Option<minion::Route>> {
    routed(state, conversation, true).await
}

/// Background copies and event streams preserve an active workspace's quiet clock and
/// never wake a sleeping workspace: only a message or a required read does. Without
/// this, an open browser tab keeps every project's sandbox on.
pub(crate) async fn route_without_activity(
    state: &AppState,
    conversation: Uuid,
) -> AppResult<Option<minion::Route>> {
    routed(state, conversation, false).await
}

async fn routed(
    state: &AppState,
    conversation: Uuid,
    activity: bool,
) -> AppResult<Option<minion::Route>> {
    let Some((project, _)) = chief_project(state, conversation).await? else {
        return Ok(None);
    };
    let mut tx = state.pool.begin().await?;
    let Some((phase, archived, failure, retry_at, attempting, lost_reason)) = sqlx::query_as::<_, (String, bool, Option<String>, Option<chrono::DateTime<chrono::Utc>>, bool, Option<String>)>(
        "SELECT w.phase,p.archived_at IS NOT NULL,w.start_failure_class,w.start_retry_at,w.start_attempt_at IS NOT NULL,w.lost_reason FROM team_workspaces w JOIN projects p ON p.id=w.project_id WHERE w.project_id=$1 FOR UPDATE OF w",
    )
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    if archived {
        return Err(AppError::Forbidden);
    }
    if failure.is_some() || (phase == "lost" && !attempting) {
        // This ask is the person's retry: the owner starts a parked workspace again
        // when `resumeRequestedAt` in `desired` appears (see `minion::request_resume`).
        if activity && matches!(phase.as_str(), "requested" | "lost") {
            sqlx::query("UPDATE team_workspaces SET wake_requested_at=COALESCE(wake_requested_at,now()) WHERE project_id=$1")
                .bind(project)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        return Err(start_failed(
            failure.as_deref(),
            retry_at,
            lost_reason.as_deref(),
            super::spend::billed(state),
        ));
    }
    if phase == "lost" && attempting {
        tx.commit().await?;
        return Err(AppError::Unavailable(RECOVERING.into()));
    }
    if phase == "requested" && !attempting {
        let full = super::capacity::room(&mut *tx).await? == Some(0);
        tx.commit().await?;
        return Err(AppError::Unavailable(
            if full { NO_ROOM } else { REQUESTED }.into(),
        ));
    }
    match phase.as_str() {
        "idle" | "suspended" | "stopping" if !activity => {
            tx.commit().await?;
            return Err(AppError::Unavailable(SLEEPING.into()));
        }
        "idle" => {
            sqlx::query("UPDATE team_workspaces SET phase='active',last_activity_at=now(),updated_at=now() WHERE project_id=$1")
                .bind(project).execute(&mut *tx).await?;
        }
        "active" if activity => {
            sqlx::query("UPDATE team_workspaces SET last_activity_at=now() WHERE project_id=$1")
                .bind(project)
                .execute(&mut *tx)
                .await?;
        }
        // Sleeping or stopping: record one wake request; the caller retries.
        "suspended" | "stopping" => {
            sqlx::query("UPDATE team_workspaces SET wake_requested_at=COALESCE(wake_requested_at,now()),updated_at=now() WHERE project_id=$1")
                .bind(project).execute(&mut *tx).await?;
            let full = super::capacity::room(&mut *tx).await? == Some(0);
            tx.commit().await?;
            return Err(AppError::Unavailable(
                if full { NO_ROOM } else { WAKING }.into(),
            ));
        }
        _ => {}
    }
    tx.commit().await?;
    let row = sqlx::query("SELECT b.id,b.route_url,b.application_revision FROM team_workspaces w LEFT JOIN team_workspace_bindings b ON b.project_id=w.project_id AND b.generation=w.generation AND b.state='active' AND w.phase='active' WHERE w.project_id=$1")
        .bind(project).fetch_one(&state.pool).await?;
    let binding: Uuid = row
        .get::<Option<Uuid>, _>("id")
        .ok_or_else(|| AppError::Unavailable(STARTING.into()))?;
    Ok(Some(minion::Route {
        binding,
        url: row.get("route_url"),
        key: binding_key(&secret()?, binding)?,
        revision: row.get("application_revision"),
    }))
}

const SUPPORT_EMAIL: &str = "support@tryhamster.com";

pub(super) fn start_failed(
    class: Option<&str>,
    retry_at: Option<chrono::DateTime<chrono::Utc>>,
    lost_reason: Option<&str>,
    hosted: bool,
) -> AppError {
    // A scheduled attempt keeps accepted messages queued while the owner retries.
    if retry_at.is_some() || class.is_none() {
        let waiting = match class {
            Some("capacity") => NO_SPACE,
            Some("provisioning_timeout") => START_SLOW,
            _ => RECOVERING,
        };
        return AppError::Unavailable(waiting.into());
    }
    // The owner stopped trying: say how often, why, and the one step that can help.
    if let Some((tries, cause)) = super::minion::stopped_restarting(lost_reason.unwrap_or_default())
    {
        return AppError::WorkspaceStartFailed(format!(
            "{PRODUCT_NAME} stopped trying to start Chief's workspace after {tries} tries. The last cause was: {cause}. Ask Chief again to try once more. If it fails again, the people who run the installation must fix it."
        ));
    }
    let reason = match class {
        Some("capacity") => "Workspace capacity is unavailable.",
        Some("access_denied") => "The workspace service refused access.",
        Some("provisioning_timeout") => "Workspace provisioning timed out.",
        Some("unavailable") => "The workspace service is unavailable.",
        _ => "The workspace did not become ready.",
    };
    let next = if hosted {
        format!("Contact the {PRODUCT_NAME} team at {SUPPORT_EMAIL} to restore it.")
    } else {
        "Ask an admin of this instance to restore it.".to_owned()
    };
    AppError::WorkspaceStartFailed(format!(
        "Chief's workspace could not start. {reason} {next}"
    ))
}

/// Request the project's team workspace under its stable Discovery principal.
/// Idempotent; the lifecycle owner provisions a `requested` workspace.
pub(crate) async fn ensure(state: &AppState, project: Uuid) -> AppResult<()> {
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1 AND archived_at IS NULL")
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let principal = crate::auth::agents::ensure(
        state,
        org,
        project,
        project,
        crate::auth::agents::AgentKind::Discovery,
    )
    .await?;
    sqlx::query(
            "INSERT INTO team_workspaces(project_id,org_id,agent_principal_id) SELECT $1,$2,$3 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL ON CONFLICT(project_id) DO UPDATE SET agent_principal_id=excluded.agent_principal_id WHERE team_workspaces.agent_principal_id IS NULL OR team_workspaces.agent_principal_id=excluded.agent_principal_id",
        )
        .bind(project)
        .bind(org)
        .bind(principal.id)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// A linked member opened chat. Ask the normal lifecycle owner to resume a sleeping
/// workspace once, without keeping an active workspace alive on repeated view events.
pub(crate) async fn prewarm(state: &AppState, project: Uuid) -> AppResult<()> {
    // Provisioning and principal registration belong to ensure_all. A view can wake
    // an existing workspace, never create a new principal or extend an active lease.
    sqlx::query(
        "UPDATE team_workspaces w SET
            phase=CASE WHEN w.phase='idle' THEN 'active' ELSE w.phase END,
            last_activity_at=CASE WHEN w.phase='idle' THEN now() ELSE w.last_activity_at END,
            wake_requested_at=CASE WHEN w.phase='idle' THEN NULL ELSE now() END,
            updated_at=now()
         FROM projects p WHERE w.project_id=$1 AND p.id=w.project_id AND p.archived_at IS NULL
           AND (w.phase='idle' OR (w.phase IN ('suspended','stopping') AND w.wake_requested_at IS NULL))",
    )
    .bind(project)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Seconds between sweeps that request ordinary project team workspaces.
pub const ENSURE_INTERVAL_SECONDS: u64 = 10;

/// Request missing project workspaces. Archived projects are excluded.
/// Failed principal registration retries on the next sweep.
pub async fn ensure_all(state: &AppState) -> AppResult<usize> {
    let missing: Vec<Uuid> = sqlx::query_scalar("SELECT p.id FROM projects p JOIN resources r ON r.id=p.id AND r.org_id=p.org_id AND r.kind='project' WHERE p.archived_at IS NULL AND NOT EXISTS(SELECT 1 FROM team_workspaces w WHERE w.project_id=p.id) ORDER BY p.id")
        .fetch_all(&state.pool)
        .await?;
    let mut ensured = 0;
    for project in missing {
        match ensure(state, project).await {
            Ok(()) => ensured += 1,
            Err(error) => tracing::warn!(%project, %error, "team workspace request pending"),
        }
    }
    Ok(ensured)
}

/// Privileged owner actions for workspaces; called from the minion lifecycle API.
/// `workspace_transcripts_sync` copies every transcript and lists what it could not.
/// `workspace_start_status` uses the observed phase and generation, including zero.
/// It records a safe failure class and the next attempt (null requires an operator).
/// Reports change neither placement nor bindings.
pub(crate) async fn lifecycle(state: &AppState, action: &str, input: &Value) -> AppResult<Value> {
    // Before the owner ends a workspace for its image: the harness session store does
    // not move with the workspace, so every transcript is copied first, as sleep does.
    if action == "workspace_transcripts_sync" {
        let project = id(input, "projectId")?;
        let unsynced =
            crate::integrations::conversations::transcripts::sync_project_each(state, project)
                .await?;
        if !unsynced.is_empty() {
            tracing::warn!(%project, unsynced = unsynced.len(), "workspace transcripts could not all be copied before an image update");
        }
        let unsynced: Vec<Value> = unsynced
            .into_iter()
            .map(|(conversation, error)| json!({"conversationId": conversation, "error": error}))
            .collect();
        return Ok(
            json!({"projectId": project, "synced": unsynced.is_empty(), "unsynced": unsynced}),
        );
    }
    if action == "workspace_ensure" {
        let project = id(input, "projectId")?;
        ensure(state, project).await?;
        return Ok(json!({"projectId":project}));
    }
    let project = id(input, "projectId")?;
    let generation = input["generation"]
        .as_i64()
        .filter(|g| *g > 0 || (action == "workspace_start_status" && *g == 0))
        .ok_or_else(|| AppError::Invalid("Provide the provider generation.".into()))?;
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query(
        "SELECT w.phase,w.generation,w.sandbox_id,p.archived_at IS NOT NULL AS archived FROM team_workspaces w JOIN projects p ON p.id=w.project_id WHERE w.project_id=$1 FOR UPDATE OF w",
    )
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if row.get::<bool, _>("archived")
        && !matches!(action, "workspace_acknowledge" | "workspace_stopped")
    {
        // The owner created this workspace's first sandbox while the project was being
        // archived. It never serves, but it is recorded as stopping, so the owner stops
        // it and a restore wakes it.
        if action == "workspace_activate"
            && generation > row.get::<i64, _>("generation")
            && row.get::<Option<String>, _>("sandbox_id").is_none()
        {
            let name = text(input, "sandboxName", 256)?;
            let route = text(input, "routeUrl", 256)?;
            super::minion::owner_route(route, name)?;
            sqlx::query("UPDATE team_workspaces SET phase='stopping',generation=$2,sandbox_id=$3,sandbox_name=$4,route_url=$5,start_attempt_at=NULL,start_failure_class=NULL,start_retry_at=NULL,wake_requested_at=NULL,updated_at=now() WHERE project_id=$1")
                .bind(project).bind(generation).bind(text(input, "sandboxId", 256)?).bind(name).bind(route).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        return Err(AppError::NotFound);
    }
    let phase: String = row.get("phase");
    let current: i64 = row.get("generation");
    let result = match action {
        "workspace_proof_rotation_status" => {
            super::proof_rotation::Rotation::status(&mut tx, true, project, current, input).await?
        }
        "workspace_start_status" => {
            if current != generation || input["phase"].as_str() != Some(phase.as_str()) {
                return Err(AppError::Conflict("Stale workspace start report.".into()));
            }
            if !matches!(
                phase.as_str(),
                "requested" | "starting" | "lost" | "suspended"
            ) {
                return Err(AppError::Conflict(
                    "The workspace is not awaiting a start.".into(),
                ));
            }
            match input["status"].as_str() {
                Some("starting") => {
                    sqlx::query("UPDATE team_workspaces SET start_attempt_at=now(),start_failure_class=NULL,start_retry_at=NULL,updated_at=now() WHERE project_id=$1")
                        .bind(project).execute(&mut *tx).await?;
                }
                Some("failed") => {
                    let class = text(input, "failureClass", 32)?;
                    if !matches!(
                        class,
                        "capacity"
                            | "access_denied"
                            | "provisioning_timeout"
                            | "unavailable"
                            | "startup_failed"
                    ) {
                        return Err(AppError::Invalid(
                            "Provide a safe workspace failure classification.".into(),
                        ));
                    }
                    let retry_at = match &input["nextAttemptAt"] {
                        Value::Null => None,
                        Value::String(value) => Some(
                            chrono::DateTime::parse_from_rfc3339(value)
                                .map_err(|_| {
                                    AppError::Invalid("Provide an RFC3339 retry time.".into())
                                })?
                                .with_timezone(&chrono::Utc),
                        ),
                        _ => {
                            return Err(AppError::Invalid("Provide an RFC3339 retry time.".into()));
                        }
                    };
                    sqlx::query("UPDATE team_workspaces SET start_attempt_at=NULL,start_failure_class=$2,start_retry_at=$3,wake_requested_at=CASE WHEN phase='suspended' THEN wake_requested_at END,updated_at=now() WHERE project_id=$1")
                        .bind(project).bind(class).bind(retry_at).execute(&mut *tx).await?;
                }
                _ => {
                    return Err(AppError::Invalid(
                        "Use starting or failed workspace start status.".into(),
                    ));
                }
            }
            json!({"updated":true,"projectId":project,"generation":generation})
        }
        "workspace_providers_refreshed" => {
            let revision = input["providerRevision"]
                .as_i64()
                .ok_or(AppError::Forbidden)?;
            sqlx::query("UPDATE team_workspaces SET applied_provider_revision=$3 WHERE project_id=$1 AND generation=$2 AND provider_revision=$3")
                .bind(project).bind(generation).bind(revision).execute(&mut *tx).await?;
            json!({"updated":true})
        }
        "workspace_activate" | "workspace_rotate_proof" => {
            let sandbox = text(input, "sandboxId", 256)?;
            let name = text(input, "sandboxName", 256)?;
            let route = text(input, "routeUrl", 256)?;
            super::minion::owner_route(route, name)?;
            let rotation = if action == "workspace_rotate_proof" {
                Some(
                    super::proof_rotation::Rotation::check(
                        &mut tx, true, project, current, &phase, input,
                    )
                    .await?,
                )
            } else {
                None
            };
            if let Some(rotation) = &rotation
                && generation == current
            {
                let binding = rotation.binding;
                // The original transaction committed but its reply was lost.
                tx.commit().await?;
                return minion::activation_identity(state, json!({"bindingId":binding,"key":binding_key(&secret()?, binding)?,"projectId":project,"generation":generation})).await;
            }
            if generation <= current
                || (rotation.is_none()
                    && !matches!(phase.as_str(), "requested" | "lost" | "suspended"))
            {
                return Err(AppError::Conflict(
                    "Stale or concurrent workspace owner.".into(),
                ));
            }
            let prior: Option<String> = row.get("sandbox_id");
            // A lost workspace may be replaced explicitly; drafts restore from checkpoints.
            if !matches!(phase.as_str(), "lost" | "suspended")
                && prior.as_deref().is_some_and(|p| p != sandbox)
            {
                return Err(AppError::Conflict(
                    "Workspace sandbox identity changed.".into(),
                ));
            }
            // The application revision of the execution grant this generation boots
            // with. Its agent accepts no other, so Studio signs for it while the binding
            // is active (`Route::revision`) and a later release needs no new generation.
            // `desired` tells the owner which revision Studio signs for. A revision
            // Studio cannot sign (too long, or with control characters) is stored as
            // none: the workspace still starts and the owner ends its generation when
            // the grant changes, as it did before revisions were reported.
            let revision = text(input, "applicationRevision", 256)
                .ok()
                .filter(|revision| !revision.chars().any(char::is_control));
            let binding = rotation.as_ref().map_or_else(Uuid::new_v4, |r| r.binding);
            let reason = rotation
                .as_ref()
                .map_or("superseded", |r| r.reason.as_str());
            sqlx::query("UPDATE team_workspace_bindings SET state='revoked',revoked_at=now(),revoke_reason=$2 WHERE project_id=$1 AND state='active'")
                .bind(project).bind(reason).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url,application_revision) VALUES($1,$2,$3,$4,$5,$6,$7)")
                .bind(binding).bind(project).bind(generation).bind(sandbox).bind(name).bind(route).bind(revision).execute(&mut *tx).await?;
            sqlx::query("UPDATE team_workspaces SET phase='starting',generation=$2,sandbox_id=$3,sandbox_name=$4,route_url=$5,lost_reason=NULL,start_attempt_at=now(),start_failure_class=NULL,start_retry_at=NULL,wake_requested_at=NULL,last_activity_at=now(),replaced_sandbox_ids=CASE WHEN phase IN ('lost','suspended') AND sandbox_id IS NOT NULL AND sandbox_id<>$3 THEN array_append(replaced_sandbox_ids,sandbox_id) ELSE replaced_sandbox_ids END,updated_at=now() WHERE project_id=$1")
                .bind(project).bind(generation).bind(sandbox).bind(name).bind(route).execute(&mut *tx).await?;
            json!({"bindingId":binding,"key":binding_key(&secret()?, binding)?,"projectId":project,"generation":generation})
        }
        "workspace_ready" => {
            if current != generation || !matches!(phase.as_str(), "starting" | "active") {
                return Err(AppError::Conflict(
                    "Only the starting generation can become ready.".into(),
                ));
            }
            sqlx::query(
                "UPDATE team_workspaces SET phase='active',start_attempt_at=NULL,start_failure_class=NULL,start_retry_at=NULL,updated_at=now() WHERE project_id=$1",
            )
            .bind(project)
            .execute(&mut *tx)
            .await?;
            json!({"ready":true,"projectId":project,"generation":generation})
        }
        // The owner stops an idle generation: no new turns route to it from here.
        "workspace_acknowledge" => {
            // Idempotent: an owner that crashed after acknowledging retries the stop.
            if current != generation || !matches!(phase.as_str(), "idle" | "stopping") {
                return Err(AppError::Conflict(
                    "Only the current idle generation can be stopped.".into(),
                ));
            }
            sqlx::query("UPDATE team_workspace_bindings SET state='revoked',revoked_at=now(),revoke_reason='idle_suspension' WHERE project_id=$1 AND state='active'")
                .bind(project).execute(&mut *tx).await?;
            sqlx::query(
                "UPDATE team_workspaces SET phase='stopping',updated_at=now() WHERE project_id=$1",
            )
            .bind(project)
            .execute(&mut *tx)
            .await?;
            json!({"stopping":true,"projectId":project,"generation":generation})
        }
        "workspace_stopped" => {
            if current != generation || phase != "stopping" {
                return Err(AppError::Conflict(
                    "Only an acknowledged generation can be recorded as stopped.".into(),
                ));
            }
            sqlx::query("UPDATE team_workspaces SET phase='suspended',suspended_at=now(),start_failure_class=NULL,start_retry_at=NULL,start_attempt_at=NULL,updated_at=now() WHERE project_id=$1")
                .bind(project).execute(&mut *tx).await?;
            json!({"suspended":true,"projectId":project,"generation":generation})
        }
        "workspace_lost" => {
            if current != generation || phase == "lost" {
                return Err(AppError::Conflict(
                    "Only the current generation can be recorded lost.".into(),
                ));
            }
            // A stopped idle workspace is asleep, not lost: it wakes on demand.
            if matches!(phase.as_str(), "suspended" | "stopping") {
                return Err(AppError::Conflict(
                    "A suspended workspace is not lost; it wakes on the next message.".into(),
                ));
            }
            sqlx::query("UPDATE team_workspace_bindings SET state='revoked',revoked_at=now(),revoke_reason='provider_lost' WHERE project_id=$1 AND state='active'")
                .bind(project).execute(&mut *tx).await?;
            sqlx::query("UPDATE team_workspaces SET phase='lost',lost_reason=$2,start_attempt_at=NULL,wake_requested_at=NULL,updated_at=now() WHERE project_id=$1")
                .bind(project).bind(text(input, "reason", 200)?).execute(&mut *tx).await?;
            json!({"lost":true,"projectId":project,"generation":generation})
        }
        _ => {
            return Err(AppError::Invalid(
                "Unknown workspace lifecycle action.".into(),
            ));
        }
    };
    tx.commit().await?;
    if phase == "starting" {
        match action {
            "workspace_ready" => crate::platform_telemetry::sandbox(true),
            "workspace_lost" => crate::platform_telemetry::sandbox(false),
            _ => {}
        }
    }
    minion::activation_identity(state, result).await
}

/// Archive compute through the existing stop flow, retaining its files and identity.
/// Called in the archive transaction and by desired-state reconciliation for older archives.
/// The workspace is `stopping`, not `idle`: its binding is revoked, so a message after a quick
/// restore must record a wake and not set it `active` with nothing to serve it.
/// A failed start ends with the wake it belonged to; kept, it would refuse every later message.
pub(crate) async fn archive_in_tx(tx: &mut sqlx::PgConnection, projects: &[Uuid]) -> AppResult<()> {
    sqlx::query("UPDATE team_workspace_bindings b SET state='revoked',revoked_at=now(),revoke_reason='project_archived' FROM projects p WHERE b.project_id=p.id AND p.id=ANY($1) AND p.archived_at IS NOT NULL AND b.state='active'")
        .bind(projects).execute(&mut *tx).await?;
    sqlx::query("UPDATE team_workspaces w SET phase=CASE WHEN w.sandbox_id IS NULL THEN 'suspended' WHEN w.phase='suspended' THEN w.phase ELSE 'stopping' END,wake_requested_at=NULL,start_failure_class=NULL,start_retry_at=NULL,start_attempt_at=NULL,updated_at=now() FROM projects p WHERE w.project_id=p.id AND p.id=ANY($1) AND p.archived_at IS NOT NULL AND (w.wake_requested_at IS NOT NULL OR w.start_failure_class IS NOT NULL OR w.phase NOT IN ('stopping','suspended'))")
        .bind(projects).execute(&mut *tx).await?;
    Ok(())
}

/// The desired state of every team workspace (ADR 0010): `run` serves it (a lost
/// one boots in place first, then is replaced), `stop` keeps an idle or
/// suspended one stopped until a recorded wake. `quietSeconds` is the time since its
/// last activity, the same signal idle stopping uses: the owner moves a running
/// workspace to a newly installed agent only once it has been quiet for a while.
/// `applicationRevision` is the revision Studio signs for the current generation, when
/// its owner reported one: the owner keeps that generation across a release that
/// changes only the revision. An archived project's stopped workspace stays listed as
/// `stop` while it holds a sandbox, so its owner keeps retiring the sandboxes it replaced.
pub(crate) async fn desired(state: &AppState) -> AppResult<Vec<Value>> {
    let mut tx = state.pool.begin().await?;
    let archived: Vec<Uuid> = sqlx::query_scalar("SELECT w.project_id FROM team_workspaces w JOIN projects p ON p.id=w.project_id WHERE p.archived_at IS NOT NULL")
        .fetch_all(&mut *tx).await?;
    archive_in_tx(&mut tx, &archived).await?;
    // A restored project's workspace that was archived before it had a sandbox has nothing
    // to wake: it starts for the first time, on the sandbox its owner created meanwhile if any.
    sqlx::query("UPDATE team_workspaces w SET phase='requested',start_attempt_at=NULL,start_failure_class=NULL,start_retry_at=NULL,updated_at=now() FROM projects p WHERE p.id=w.project_id AND p.archived_at IS NULL AND w.phase='suspended' AND w.sandbox_id IS NULL")
        .execute(&mut *tx).await?;
    tx.commit().await?;
    let mut environments: Vec<Value> = sqlx::query("SELECT w.project_id,w.org_id,w.phase,w.generation,w.provider_revision,w.applied_provider_revision,w.sandbox_id,w.sandbox_name,GREATEST(0,EXTRACT(EPOCH FROM now()-w.last_activity_at))::bigint AS quiet,(SELECT b.application_revision FROM team_workspace_bindings b WHERE b.project_id=w.project_id AND b.generation=w.generation AND b.state='active') AS application_revision,CASE WHEN w.phase IN ('requested','lost') THEN w.wake_requested_at END AS resume,CASE WHEN p.archived_at IS NULL AND (w.phase IN ('requested','starting','active','lost') OR (w.phase='suspended' AND w.wake_requested_at IS NOT NULL)) THEN 'run' ELSE 'stop' END AS want FROM team_workspaces w JOIN projects p ON p.id=w.project_id WHERE p.archived_at IS NULL OR w.phase IN ('idle','stopping') OR (w.phase='suspended' AND w.sandbox_id IS NOT NULL) ORDER BY w.updated_at")
        .fetch_all(&state.pool).await?.iter().map(|r| json!({"kind":"workspace",
            "want":r.get::<String,_>("want"),"phase":r.get::<String,_>("phase"),
            "providerRevision":r.get::<i64,_>("provider_revision"),"appliedProviderRevision":r.get::<i64,_>("applied_provider_revision"),
            "sandboxId":r.get::<Option<String>,_>("sandbox_id"),"sandboxName":r.get::<Option<String>,_>("sandbox_name"),
            "replacing":r.get::<Option<String>,_>("sandbox_id"),
            "projectId":r.get::<Uuid,_>("project_id"),"organizationId":r.get::<Uuid,_>("org_id"),
            "generation":r.get::<i64,_>("generation"),"quietSeconds":r.get::<i64,_>("quiet"),
            "resumeRequestedAt":r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("resume").map(|at| at.to_rfc3339()),
            "applicationRevision":r.get::<Option<String>,_>("application_revision")})).collect();
    super::capacity::hold_workspaces(&state.pool, &mut environments).await?;
    minion::with_model_providers(state, &mut environments).await?;
    Ok(environments)
}

/// External-native admission for Chief sessions in a workspace: the bearer is
/// the binding's derived key. `None` means the caller must use the service bearer.
pub(crate) async fn bearer(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> AppResult<Option<Binding>> {
    let Some(id) = minion::requested_binding(headers)? else {
        return Ok(None);
    };
    minion::authorize_binding(state, headers).await?;
    let (binding, _) = active(state, id).await?;
    Ok(Some(binding))
}

pub(crate) fn require_project(
    binding: &Option<Binding>,
    org: Uuid,
    project: Uuid,
) -> AppResult<()> {
    match binding {
        Some(b) if b.org != org || b.project != project => Err(AppError::Forbidden),
        _ => Ok(()),
    }
}

/// Idle sleep where the installation has a thread sandbox budget and sets no period: a
/// project nobody talks to gives its sandbox's room back to the threads.
const BUDGETED_IDLE_SECONDS: i64 = 30 * 60;

/// When a quiet workspace sleeps.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Idle {
    /// Seconds without Chief traffic.
    seconds: i64,
    /// The workspace used most recently stays on, so an installation with one project
    /// never waits for Chief to wake.
    keep_latest: bool,
}

/// A configured period of at least 5 seconds sleeps every quiet workspace, and any other
/// configured value keeps workspaces always on. With none configured, workspaces sleep
/// only under a sandbox budget, all but the one used most recently.
fn idle_rule(configured: Option<&str>, budgeted: bool) -> Option<Idle> {
    match configured {
        Some(value) => value
            .parse()
            .ok()
            .filter(|seconds: &i64| *seconds >= 5)
            .map(|seconds| Idle {
                seconds,
                keep_latest: false,
            }),
        None => budgeted.then_some(Idle {
            seconds: BUDGETED_IDLE_SECONDS,
            keep_latest: true,
        }),
    }
}

fn idle_after() -> Option<Idle> {
    let configured = studio_core::env::var("STUDIO_WORKSPACE_IDLE_SECONDS")
        .ok()
        .filter(|value| !value.is_empty());
    idle_rule(configured.as_deref(), super::capacity::budgeted())
}

/// The workspace used most recently among those that run or were asked to. `$2` in a
/// query that binds `keep_latest` there.
const NOT_KEPT: &str = "($2::bool IS NOT TRUE OR project_id<>(SELECT project_id FROM team_workspaces WHERE phase IN ('requested','starting','active','lost') ORDER BY last_activity_at DESC,project_id LIMIT 1))";

/// Mark one quiet active workspace idle after copying its transcripts. A current
/// Chief turn protects silent execution only within a fixed ceiling from its start.
///
/// Conversation transcripts are copied into Studio first (ADR 0008), so stopping compute
/// loses no history. A harness that cannot be read delays sleep for up to three idle periods.
pub async fn idle_one(state: &AppState) -> AppResult<bool> {
    let Some(idle) = idle_after() else {
        return Ok(false);
    };
    let quiet = idle.seconds as f64;
    let candidates: Vec<(Uuid, bool)> = sqlx::query_as(&format!("SELECT project_id,last_activity_at<now()-make_interval(secs=>$1*3) FROM team_workspaces WHERE phase='active' AND last_activity_at<now()-make_interval(secs=>$1) AND {NOT_KEPT} ORDER BY last_activity_at"))
        .bind(quiet)
        .bind(idle.keep_latest)
        .fetch_all(&state.pool)
        .await?;
    for (project, overdue) in candidates {
        if let Err(error) =
            crate::integrations::conversations::transcripts::sync_project(state, project).await
        {
            if !overdue {
                tracing::warn!(%project, %error, "workspace stays awake until its transcripts are copied");
                continue;
            }
            tracing::error!(%project, %error, "sleeping a workspace whose transcripts could not be copied");
        }
        if running_chief_turn(state, project).await? {
            continue;
        }
        // Concurrent demand or newly copied events refresh the durable activity clock.
        // Recheck it with the phase atomically, rather than trusting the candidate read.
        let changed = sqlx::query("UPDATE team_workspaces SET phase='idle',wake_requested_at=NULL,updated_at=now() WHERE project_id=$1 AND phase='active' AND last_activity_at<now()-make_interval(secs=>$2)")
            .bind(project)
            .bind(quiet)
            .execute(&state.pool)
            .await?;
        if changed.rows_affected() > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn running_chief_turn(state: &AppState, project: Uuid) -> AppResult<bool> {
    let histories: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('events',jsonb_agg(e.event ORDER BY e.harness_index)) FROM agent_conversations c JOIN conversation_sessions s ON s.conversation_id=c.id AND s.state='active' AND s.harness_session_id=c.harness_session_id JOIN team_workspaces w ON w.project_id=c.project_id AND w.org_id=c.org_id JOIN team_workspace_bindings b ON b.project_id=w.project_id AND b.generation=w.generation AND b.state='active' AND b.id=s.route_binding JOIN LATERAL (SELECT harness_index FROM conversation_events WHERE conversation_id=c.id AND generation=s.generation AND event->>'type'='turn.started' ORDER BY harness_index DESC LIMIT 1) started ON true JOIN conversation_events e ON e.conversation_id=c.id AND e.generation=s.generation AND e.harness_index>=started.harness_index WHERE c.project_id=$1 AND c.application_id='system-agent' AND NOT EXISTS(SELECT 1 FROM team_work t WHERE t.conversation_id=c.id) AND e.event->>'type' IN ('turn.started','turn.completed','turn.failed','session.waiting','session.failed','session.completed') GROUP BY c.id,s.generation")
        .bind(project).fetch_all(&state.pool).await?;
    // Adam has no whole-turn deadline (session expiry waits for the turn to settle).
    // Use the model relay's longest receive/transfer timeout as a bounded idle hold.
    let cutoff = chrono::Utc::now() - chrono::Duration::minutes(30);
    Ok(histories.iter().any(|history| {
        observed_lifecycle(history, 0) == "running"
            && history["events"]
                .as_array()
                .and_then(|events| {
                    events
                        .iter()
                        .rev()
                        .find(|event| event["type"] == "turn.started")
                })
                .and_then(|event| event["meta"]["at"].as_str())
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| at > cutoff)
    }))
}

/// Newly stored Chief events are activity only for their current session and workspace
/// generation. The caller commits this clock update with the copied transcript.
pub(crate) async fn touch_conversation<'e>(
    db: impl sqlx::PgExecutor<'e>,
    conversation: Uuid,
    generation: i64,
    route: Option<Uuid>,
) -> AppResult<()> {
    sqlx::query("UPDATE team_workspaces w SET last_activity_at=now() FROM team_workspace_bindings b,conversation_sessions s,agent_conversations c WHERE c.id=$1 AND c.application_id='system-agent' AND c.project_id=w.project_id AND c.org_id=w.org_id AND NOT EXISTS(SELECT 1 FROM team_work t WHERE t.conversation_id=c.id) AND s.conversation_id=c.id AND s.generation=$2 AND s.state='active' AND s.harness_session_id=c.harness_session_id AND s.route_binding=$3 AND b.id=$3 AND b.project_id=w.project_id AND b.generation=w.generation AND b.state='active' AND w.phase IN ('starting','active')")
        .bind(conversation)
        .bind(generation)
        .bind(route)
        .execute(db)
        .await?;
    Ok(())
}

/// Maximum interval between `last_activity_at` refreshes on workspace callbacks so parallel
/// Chief tool calls do not contend on one `team_workspaces` row lock.
const MAX_TOUCH_THROTTLE_SECONDS: i64 = 30;

fn touch_throttle_seconds(idle: Option<Idle>) -> i64 {
    match idle {
        Some(rule) => (rule.seconds / 2).clamp(1, MAX_TOUCH_THROTTLE_SECONDS),
        None => MAX_TOUCH_THROTTLE_SECONDS,
    }
}

/// A verified workspace callback is activity for idle accounting.
/// Throttled to `min(30s, idle_seconds / 2)` (at least 1s) so parallel Chief callbacks do not
/// contend on one row lock while custom short idle TTLs cannot expire during active callbacks.
pub(crate) async fn touch(state: &AppState, project: Uuid) -> AppResult<()> {
    let throttle = touch_throttle_seconds(idle_after()) as f64;
    sqlx::query(
        "UPDATE team_workspaces SET last_activity_at=now() \
         WHERE project_id=$1 AND phase IN ('active','idle') \
         AND (last_activity_at IS NULL OR last_activity_at < now() - make_interval(secs=>$2))",
    )
    .bind(project)
    .bind(throttle)
    .execute(&state.pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_throttle_respects_short_idle_ttls_and_caps_at_30s() {
        assert_eq!(touch_throttle_seconds(None), 30);
        assert_eq!(
            touch_throttle_seconds(Some(Idle {
                seconds: BUDGETED_IDLE_SECONDS,
                keep_latest: true,
            })),
            30
        );
        assert_eq!(
            touch_throttle_seconds(Some(Idle {
                seconds: 20,
                keep_latest: false,
            })),
            10
        );
        assert_eq!(
            touch_throttle_seconds(Some(Idle {
                seconds: 5,
                keep_latest: false,
            })),
            2
        );
        assert_eq!(
            touch_throttle_seconds(Some(Idle {
                seconds: 1,
                keep_latest: false,
            })),
            1
        );
    }

    #[test]
    fn workspaces_sleep_by_default_only_under_a_sandbox_budget() {
        let all = |seconds| {
            Some(Idle {
                seconds,
                keep_latest: false,
            })
        };
        assert_eq!(idle_rule(None, false), None, "a local stack stays on");
        assert_eq!(
            idle_rule(None, true),
            Some(Idle {
                seconds: BUDGETED_IDLE_SECONDS,
                keep_latest: true
            }),
            "the workspace used most recently stays on"
        );
        assert_eq!(idle_rule(Some("900"), true), all(900));
        assert_eq!(idle_rule(Some("900"), false), all(900));
        // A configured value under 5 seconds keeps workspaces always on, budget or not.
        assert_eq!(idle_rule(Some("0"), true), None);
    }
}

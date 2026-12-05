mod acceptance;
mod cancellation;
mod decisions;
pub(crate) use decisions::{
    AcceptanceCompletionGuard, capture_decision_evidence, committed_decision_acceptance,
    complete_decision_acceptance, recover_decision_release,
};
mod projection;
#[cfg(test)]
mod projectless_message_smoke;
mod public_summary;
mod questions;
#[cfg(test)]
mod retry_native_smoke;
mod revisions;
mod signals;
use acceptance::{accept, release};
pub use projection::{PreloadedThread, project_thread, project_thread_with_preloaded};
use revisions::feedback;
pub use signals::inspect_signals;

use super::{clients::Clients, conversations, operations};
use crate::{
    AppState,
    error::{AppError, AppResult},
    workspace::attachments,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;

struct Scope {
    org: Uuid,
    id: Uuid,
    project: Uuid,
    tenant: String,
    backend_project: String,
}
async fn scope(state: &AppState, actor: Uuid, id: Uuid, action: &str) -> AppResult<Scope> {
    let row=sqlx::query("SELECT r.org_id,r.project_id,p.backend_tenant_id,p.backend_project_id FROM resources r JOIN projects p ON p.id=r.project_id AND p.org_id=r.org_id WHERE r.id=$1").bind(id).fetch_optional(&state.pool).await?.ok_or_else(||AppError::Invalid("Select a provisioned project for this thread.".into()))?;
    let org = row.get("org_id");
    state.authz.check(actor, org, id, action).await?;
    let (tenant, backend_project) = super::required_project_binding(
        row.get("backend_tenant_id"),
        row.get("backend_project_id"),
    )?;
    Ok(Scope {
        org,
        id,
        project: row.get("project_id"),
        tenant,
        backend_project,
    })
}
/// A thread whose work is a native delivery has no legacy Run to resume, and its project may
/// have no legacy backend binding. Refuse after the same `execute` check the scope uses, and
/// name the delivery retry route instead of the misleading repository message.
async fn refuse_native_delivery_retry(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    permission: &str,
) -> AppResult<()> {
    let Some(org) =
        sqlx::query_scalar::<_, Uuid>("SELECT org_id FROM resources WHERE id=$1 AND kind='thread'")
            .bind(id)
            .fetch_optional(&state.pool)
            .await?
    else {
        return Ok(());
    };
    state.authz.check(actor, org, id, permission).await?;
    let latest: Option<Uuid> = sqlx::query_scalar(
        "SELECT d.id FROM team_work w JOIN team_deliveries d ON d.thread_id=w.thread_id WHERE w.thread_id=$1 AND d.state<>'withdrawn' ORDER BY d.sequence DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(delivery) = latest else {
        return Ok(());
    };
    Err(AppError::Conflict(format!(
        "This thread's work is a delivery; retry it with create threads/{id}/deliveries/{delivery}/retries."
    )))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum AnswerOrigin {
    Agent,
    BrowserHuman,
}
impl AnswerOrigin {
    fn key(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::BrowserHuman => "browser_human",
        }
    }
}
pub async fn dispatch(
    state: &AppState,
    actor: Uuid,
    thread: &Value,
    action: &str,
    payload: &Value,
    operation_id: &str,
) -> AppResult<Value> {
    dispatch_as(
        state,
        actor,
        thread,
        action,
        payload,
        operation_id,
        AnswerOrigin::Agent,
    )
    .await
}
pub(crate) async fn dispatch_human(
    state: &AppState,
    actor: Uuid,
    thread: &Value,
    action: &str,
    payload: &Value,
    operation_id: &str,
) -> AppResult<Value> {
    dispatch_as(
        state,
        actor,
        thread,
        action,
        payload,
        operation_id,
        AnswerOrigin::BrowserHuman,
    )
    .await
}
async fn dispatch_as(
    state: &AppState,
    actor: Uuid,
    thread: &Value,
    action: &str,
    payload: &Value,
    operation_id: &str,
    origin: AnswerOrigin,
) -> AppResult<Value> {
    let id = thread["id"]
        .as_str()
        .and_then(|v| v.parse().ok())
        .ok_or(AppError::NotFound)?;
    let permission = match action {
        "message" | "answer_question" => "comment",
        "accept" => "approve",
        "release" => "release",
        _ => "execute",
    };
    if origin == AnswerOrigin::BrowserHuman && state.authz.external_grant_id().is_some() {
        return Err(AppError::Forbidden);
    }
    if action == "message" {
        let resource =
            sqlx::query("SELECT org_id,project_id FROM resources WHERE id=$1 AND kind='thread'")
                .bind(id)
                .fetch_optional(&state.pool)
                .await?
                .ok_or(AppError::NotFound)?;
        let org: Uuid = resource.get("org_id");
        let project: Option<Uuid> = resource.get("project_id");
        state.authz.check(actor, org, id, "comment").await?;
        let context = payload["resourceId"]
            .as_str()
            .map(|v| {
                v.parse::<Uuid>()
                    .map_err(|_| AppError::Invalid("Invalid discussion context.".into()))
            })
            .transpose()?;
        if let Some(context) = context {
            let bound:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2) OR EXISTS(SELECT 1 FROM workspace_discussions WHERE thread_id=$1 AND id=$2)").bind(id).bind(context).fetch_one(&state.pool).await?;
            if !bound {
                return Err(AppError::Forbidden);
            }
            state.authz.check(actor, org, context, "comment").await?;
        }
        // A member's message to a thread whose delivery agent can take one steers that
        // agent (`team_work::takes_composer_message` decides). Discussions, documents and
        // forwarded discussion messages, which carry their provenance, stay with Chief.
        if context.is_none()
            && origin == AnswerOrigin::BrowserHuman
            && payload.get("provenance").is_none()
        {
            let text = payload["text"]
                .as_str()
                .or_else(|| payload["body"].as_str())
                .unwrap_or_default();
            let files = !attachments::payload_ids(payload)?.is_empty()
                || !crate::media::payload_ids(payload)?.is_empty();
            if crate::team_work::takes_composer_message(
                state,
                actor,
                org,
                id,
                text,
                files,
                operation_id,
            )
            .await?
            {
                return Ok(json!({}));
            }
        }
        let conversation = conversations::ensure(
            state,
            actor,
            org,
            Some(context.unwrap_or(id)),
            project,
            operation_id,
        )
        .await?;
        let text = payload["text"]
            .as_str()
            .or_else(|| payload["body"].as_str())
            .ok_or_else(|| AppError::Invalid("Enter a message.".into()))?;
        let attachment_ids = attachments::payload_ids(payload)?;
        let mut files = Vec::new();
        let mut text_budget = attachments::MAX_TEXT_CHARS_PER_MESSAGE;
        if context.is_none() {
            let opening =
                attachments::opening_ids(&mut *state.pool.acquire().await?, org, id).await?;
            let opening = attachments::agent_parts(state, id, &opening, &mut text_budget).await?;
            if !opening.is_empty() {
                files.push(json!({"type":"text","text":"Files attached to this thread's opening message:"}));
                files.extend(opening);
            }
        }
        files.extend(attachments::agent_parts(state, id, &attachment_ids, &mut text_budget).await?);
        // Media previews share the message's file budget with its files, so the request stays
        // under the agent host's 2 MiB cap.
        let mut file_budget = attachments::MAX_MESSAGE_BYTES.saturating_sub(binary_bytes(&files));
        let media_ids = crate::media::payload_ids(payload)?;
        files.extend(crate::media::agent_parts(state, actor, &media_ids, &mut file_budget).await?);
        let receipt = conversations::send_with_provenance(
            state,
            actor,
            conversation,
            operation_id,
            text,
            &files,
            &attachment_ids,
            payload.get("provenance"),
        )
        .await?;
        return Ok(if let Some(context) = context {
            json!({"backend":{"contextAgent":{"resourceId":context,"conversationId":conversation,"receipt":receipt}}})
        } else {
            json!({"conversationId":conversation,"backend":{"agent":receipt}})
        });
    }
    if action == "retry" {
        refuse_native_delivery_retry(state, actor, id, permission).await?;
    }
    // A native delivery has no Run to cancel: stopping it ends its team work.
    // A thread that never had work (and has no legacy Run) is stopped the same way: it has
    // nothing to end, and its stop is recorded with who stopped it and why.
    if action == "stop"
        && let Some(org) = sqlx::query_scalar::<_, Uuid>("SELECT r.org_id FROM resources r WHERE r.id=$1 AND r.kind='thread' AND (EXISTS(SELECT 1 FROM team_work WHERE thread_id=r.id) OR NOT EXISTS(SELECT 1 FROM backend_runs WHERE thread_id=r.id))")
            .bind(id)
            .fetch_optional(&state.pool)
            .await?
    {
        let reason = payload["reason"].as_str().filter(|r| !r.trim().is_empty());
        crate::team_work::member_stop(state, actor, org, id, reason).await?;
        return Ok(json!({}));
    }
    // A native delivery's question is a `team_questions` row, answered by the member it asked.
    if action == "answer_question"
        && origin == AnswerOrigin::BrowserHuman
        && let Some(org) =
            sqlx::query_scalar::<_, Uuid>("SELECT org_id FROM team_work WHERE thread_id=$1")
                .bind(id)
                .fetch_optional(&state.pool)
                .await?
        && crate::team_work::member_answer(state, actor, org, id, payload, operation_id).await?
    {
        return Ok(json!({}));
    }
    let scope = scope(state, actor, id, permission).await?;
    if action == "answer_question" && origin == AnswerOrigin::Agent {
        state.authz.check(actor, scope.org, id, "execute").await?;
    }
    let mut reserved = payload.clone();
    if action == "answer_question" {
        if !payload.is_object() {
            return Err(AppError::Invalid("Provide question arguments.".into()));
        }
        reserved["_studioAnswerOrigin"] = json!(origin.key());
    }
    if action == "build" {
        // Read only: retirement cannot resubmit a lost response or rewrite its receipt.
        let stored = sqlx::query("SELECT request_hash,state,result FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action='build'")
            .bind(scope.org).bind(id).bind(actor).bind(operation_id).fetch_optional(&state.pool).await?;
        let Some(stored) = stored else {
            return Err(AppError::Invalid(
                "Start delivery from an accepted scope.".into(),
            ));
        };
        let hash = hex::encode(Sha256::digest(
            serde_json::to_vec(&(id, action, &reserved)).map_err(anyhow::Error::from)?,
        ));
        if stored.get::<String, _>("request_hash") != hash {
            return Err(AppError::Conflict(
                "This operation ID already names a different request.".into(),
            ));
        }
        if stored.get::<String, _>("state") == "complete" {
            return stored.get::<Option<Value>, _>("result").ok_or_else(|| {
                AppError::Unavailable("The recorded submission result is unavailable.".into())
            });
        }
        return Err(AppError::Unavailable(
            "This work submission is awaiting reconciliation. Inspect the recorded work.".into(),
        ));
    }
    let lease =
        match operations::begin(state, scope.org, id, actor, operation_id, action, &reserved)
            .await?
        {
            operations::Reservation::Complete(receipt) => return Ok(receipt),
            operations::Reservation::Held(lease) => lease,
        };
    let mut guard = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("studio-run-command:{id}"))
        .execute(&mut *guard)
        .await?;
    // Keep authorization revisions fixed throughout nested database work and
    // backend dispatch. Use read-only authz.check below: check_in_tx takes an
    // exclusive organization lock and deadlocks across these nested connections.
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
        .bind(scope.org)
        .fetch_one(&mut *guard)
        .await?;
    state.authz.check(actor, scope.org, id, permission).await?;
    if action == "answer_question" && origin == AnswerOrigin::Agent {
        state.authz.check(actor, scope.org, id, "execute").await?;
    }
    if let Some(evidence) = sqlx::query_scalar::<_, Value>(
        "SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2",
    )
    .bind(id)
    .bind(scope.org)
    .fetch_optional(&mut *guard)
    .await?
    {
        for source in revisions::source_ids(&evidence)? {
            state.authz.check(actor, scope.org, source, "read").await?;
            state
                .authz
                .ensure_audience_subset_in_tx(&mut guard, scope.org, source, id)
                .await?;
        }
    }
    let uncertain:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_operations WHERE resource_id=$1 AND NOT(actor_id=$2 AND (operation_id=$3 OR ($4='accept' AND action='release' AND request->>'acceptanceOperationId'=$3))) AND state IN ('dispatching','unknown'))").bind(id).bind(actor).bind(operation_id).bind(action).fetch_one(&mut *guard).await?;
    if uncertain {
        let error: AppResult<Value> = Err(AppError::Conflict(
            "Reconcile the previous pending Run operation before changing this Run.".into(),
        ));
        operations::finish(state, scope.org, actor, operation_id, &lease, &error).await?;
        return error;
    }
    let result = execute(
        state,
        actor,
        &scope,
        thread,
        action,
        payload,
        operation_id,
        origin,
    )
    .await;
    guard.commit().await?;
    operations::finish(state, scope.org, actor, operation_id, &lease, &result).await?;
    result
}
async fn execute(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    _thread: &Value,
    action: &str,
    payload: &Value,
    operation: &str,
    origin: AnswerOrigin,
) -> AppResult<Value> {
    let clients = Clients::configured(scope.org)?.within_signals_project(scope.project);
    match action {
        "feedback" => feedback(state, actor, scope, &clients, payload, operation).await,
        "stop" => cancellation::stop(state, actor, scope, &clients, operation).await,
        "retry" => {
            let run = run(state, scope).await?;
            let evidence = clients
                .horde(
                    &scope.backend_project,
                    &scope.tenant,
                    "resume",
                    &json!({"task":run,"request_id":upstream_key(actor,operation)}),
                )
                .await?;
            Ok(json!({"backend":{"retry":evidence},"runId":run,"phase":"building"}))
        }
        "answer_question" => {
            questions::answer(state, actor, scope, &clients, payload, operation, origin).await
        }
        "finding" => {
            let text = payload["summary"]
                .as_str()
                .or_else(|| payload["text"].as_str())
                .ok_or_else(|| AppError::Invalid("Describe the finding.".into()))?;
            let run_id = run(state, scope).await.unwrap_or_default();
            let source = if run_id.is_empty() {
                format!("studio:{}", scope.id)
            } else {
                let current = summary(state, scope, &clients).await?;
                match checkpoint(&current) {
                    Ok(cp) => {
                        let inputs: Value = sqlx::query_scalar(
                            "SELECT evidence FROM backend_runs WHERE thread_id=$1",
                        )
                        .bind(scope.id)
                        .fetch_one(&state.pool)
                        .await?;
                        let cp = projection::released_merge_checkpoint(
                            state, scope, &clients, &cp, &inputs, &current,
                        )
                        .await?
                        .map(|(accepted, _, _)| accepted)
                        .unwrap_or(cp);
                        format!(
                            "studio:{}:checkpoint:{}",
                            scope.id,
                            cp["payload"]["validation_id"].as_str().ok_or_else(|| {
                                AppError::Unavailable("Checkpoint identity is missing.".into())
                            })?
                        )
                    }
                    Err(_) => format!("studio:{}:run:{run_id}", scope.id),
                }
            };
            let proposed = json!({"project_id":scope.backend_project,"thread_id":scope.id,"brief_id":scope.id,"run_id":run_id,"kind":payload["kind"].as_str().unwrap_or("bug"),"severity":payload["severity"].as_str().unwrap_or("medium"),"risk":"unknown","summary":text,"source_ref":source});
            let frozen =
                operations::frozen_request(state, scope.org, actor, operation, Some(&proposed))
                    .await?
                    .ok_or_else(|| {
                        AppError::Unavailable("Finding request could not be reserved.".into())
                    })?;
            let evidence = clients
                .signals(
                    &scope.backend_project,
                    &scope.tenant,
                    &["v1", "findings"],
                    operation,
                    &frozen,
                )
                .await?;
            Ok(json!({"backend":{"finding":evidence}}))
        }
        "resolve_finding" => {
            let finding = payload["findingId"]
                .as_str()
                .or_else(|| payload["id"].as_str())
                .ok_or_else(|| AppError::Invalid("Select a finding to resolve.".into()))?;
            let findings = clients
                .signals_read(&scope.backend_project, &scope.tenant, &["v1", "findings"])
                .await?;
            let actual = findings["items"]
                .as_array()
                .and_then(|items| {
                    items.iter().find(|item| {
                        item["id"] == finding
                            && item["thread_id"] == scope.id.to_string()
                            && item["project_id"] == scope.backend_project
                    })
                })
                .ok_or(AppError::NotFound)?;
            let frozen = match operations::frozen_request(state, scope.org, actor, operation, None)
                .await?
            {
                Some(request) => request,
                None => {
                    let stored=sqlx::query_scalar::<_,Value>("SELECT result->'backend'->'release' FROM backend_operations WHERE resource_id=$1 AND action='release' AND state='complete' AND result->'backend'->'release'->>'state'='succeeded' ORDER BY updated_at DESC LIMIT 1").bind(scope.id).fetch_optional(&state.pool).await?.ok_or_else(||AppError::Conflict("Release and verify the repair before resolving this finding.".into()))?;
                    let release_id = stored["idempotency_key"].as_str().ok_or_else(|| {
                        AppError::Conflict("The verified release receipt is missing.".into())
                    })?;
                    let receipt = clients
                        .release_status(&scope.backend_project, &scope.tenant, release_id)
                        .await?;
                    let current = summary(state, scope, &clients).await?;
                    let cp = checkpoint(&current)?;
                    let inputs: Value =
                        sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1")
                            .bind(scope.id)
                            .fetch_one(&state.pool)
                            .await?;
                    let (cp, deployed) = match projection::released_merge_checkpoint(
                        state, scope, &clients, &cp, &inputs, &current,
                    )
                    .await?
                    {
                        Some((accepted, preview, _)) => (accepted, preview),
                        None => (cp.clone(), preview(&clients, scope, &cp).await?),
                    };
                    for key in [
                        "tenant_id",
                        "project_id",
                        "thread_id",
                        "brief_id",
                        "run_id",
                        "branch_ref",
                        "commit_sha",
                        "validation_id",
                    ] {
                        if receipt[key] != cp["payload"][key] {
                            return Err(AppError::Conflict(
                                "Resolve this finding using the current verified repair release."
                                    .into(),
                            ));
                        }
                    }
                    if receipt["state"] != "succeeded"
                        || deployed["state"] != "ready"
                        || receipt["artifact_digest"] != deployed["artifact_digest"]
                    {
                        return Err(AppError::Conflict(
                            "The current repair deployment has not been verified.".into(),
                        ));
                    }
                    let created = actual["created_at"]
                        .as_str()
                        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                        .ok_or_else(|| {
                            AppError::Unavailable("Finding creation evidence is missing.".into())
                        })?;
                    let released = receipt["updated_at"]
                        .as_str()
                        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                        .ok_or_else(|| {
                            AppError::Unavailable("Release verification time is missing.".into())
                        })?;
                    if released <= created {
                        return Err(AppError::Conflict(
                            "Deploy and verify a repair after this finding was reported.".into(),
                        ));
                    }
                    let summary = payload["summary"]
                        .as_str()
                        .or_else(|| payload["text"].as_str())
                        .or_else(|| payload["resolution"].as_str())
                        .unwrap_or("Repair deployed and verified by Releases.");
                    if summary.trim().is_empty() || summary.len() > 4096 {
                        return Err(AppError::Invalid(
                            "Provide resolution evidence under 4,096 bytes.".into(),
                        ));
                    }
                    let request = json!({"release_id":release_id,"run_id":receipt["run_id"],"commit_sha":receipt["commit_sha"],"artifact_digest":receipt["artifact_digest"],"summary":summary});
                    operations::frozen_request(state, scope.org, actor, operation, Some(&request))
                        .await?
                        .ok_or_else(|| {
                            AppError::Unavailable("Repair evidence could not be reserved.".into())
                        })?
                }
            };
            let evidence = clients
                .signals(
                    &scope.backend_project,
                    &scope.tenant,
                    &["v1", "findings", finding, "resolutions"],
                    operation,
                    &frozen,
                )
                .await?;
            Ok(json!({"backend":{"resolution":evidence}}))
        }
        "accept" => accept(state, actor, scope, &clients, payload, operation).await,
        "release" => release(state, actor, scope, &clients, payload, operation).await,
        _ => Err(AppError::Invalid(
            "This backend action is not supported.".into(),
        )),
    }
}
fn upstream_key(actor: Uuid, operation: &str) -> String {
    format!(
        "studio:{}",
        hex::encode(Sha256::digest(format!("{actor}:{operation}")))
    )
}
async fn frozen_submission(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    thread: &Value,
    operation: &str,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("build:{}:{actor}:{operation}", scope.id))
        .execute(&mut *tx)
        .await?;
    if let Some(row)=sqlx::query("SELECT objective,artifact_versions FROM backend_submissions WHERE thread_id=$1 AND actor_id=$2 AND operation_id=$3").bind(scope.id).bind(actor).bind(operation).fetch_optional(&mut *tx).await?{let result=json!({"objective":row.get::<String,_>("objective"),"artifactVersions":row.get::<Value,_>("artifact_versions")});tx.commit().await?;return Ok(result)}
    state
        .authz
        .check(actor, scope.org, scope.id, "execute")
        .await?;
    let docs=sqlx::query("SELECT a.document_id,a.kind,r.version FROM workspace_artifacts a JOIN resources r ON r.id=a.document_id WHERE a.thread_id=$1 ORDER BY a.created_at,a.document_id").bind(scope.id).fetch_all(&mut *tx).await?;
    let mut versions = Vec::new();
    let mut objective = String::new();
    for doc in docs {
        let id: Uuid = doc.get("document_id");
        state.authz.check(actor, scope.org, id, "read").await?;
        state
            .authz
            .ensure_audience_subset_in_tx(&mut tx, scope.org, id, scope.id)
            .await?;
        let version: i64 = doc.get("version");
        let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_reviews WHERE document_id=$1 AND document_version=$2 AND status NOT IN ('approved','cancelled','withdrawn'))").bind(id).bind(version).fetch_one(&mut *tx).await?;
        if blocked {
            return Err(AppError::Conflict(
                "Complete the current artifact reviews before building.".into(),
            ));
        }
        // The checkpoint is the exact published knowledge revision of the OKF file.
        let revision =
            crate::knowledge_files::artifacts::checkpoint_in_transaction(&mut tx, id).await?;
        let body = crate::knowledge_files::artifacts::body_at(state, id, revision).await?;
        objective.push_str(&format!(
            "\n\n{} (immutable version {version}, knowledge revision {revision}):\n{body}",
            doc.get::<String, _>("kind"),
        ));
        versions.push(json!({"documentId":id,"fileId":id,"version":version,"checkpointId":revision,"revision":revision,"sequence":version}));
    }
    if objective.trim().is_empty() {
        objective = thread["brief"].as_str().unwrap_or_default().into()
    }
    if objective.trim().is_empty() || objective.len() > 100_000 {
        return Err(AppError::Invalid(
            "Provide a nonempty implementation brief under 100,000 bytes.".into(),
        ));
    }
    sqlx::query("INSERT INTO backend_submissions(thread_id,actor_id,operation_id,objective,artifact_versions) VALUES($1,$2,$3,$4,$5)").bind(scope.id).bind(actor).bind(operation).bind(&objective).bind(json!(versions)).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"objective":objective,"artifactVersions":versions}))
}
async fn run(state: &AppState, scope: &Scope) -> AppResult<String> {
    sqlx::query_scalar(
        "SELECT run_id FROM backend_runs WHERE thread_id=$1 AND org_id=$2 AND project_id=$3",
    )
    .bind(scope.id)
    .bind(scope.org)
    .bind(scope.project)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::Conflict("Build this thread before performing this action.".into()))
}
async fn summary(state: &AppState, scope: &Scope, clients: &Clients) -> AppResult<Value> {
    let run = run(state, scope).await?;
    let summary = clients
        .horde(
            &scope.backend_project,
            &scope.tenant,
            "summary",
            &json!({"task":run}),
        )
        .await?;
    let backend = &summary["run"];
    if !backend.is_null()
        && [
            ("run_id", run.as_str()),
            ("project_id", scope.backend_project.as_str()),
            ("tenant_id", scope.tenant.as_str()),
            ("thread_id", &scope.id.to_string()),
            ("brief_id", &scope.id.to_string()),
        ]
        .iter()
        .any(|(key, value)| backend[*key].as_str() != Some(*value))
    {
        return Err(AppError::Unavailable(
            "Delivery returned evidence from another scope.".into(),
        ));
    }
    Ok(summary)
}
fn checkpoint(summary: &Value) -> AppResult<Value> {
    let run = &summary["run"];
    let cp = &run["checkpoint"];
    if cp["current"] != true
        || cp["commit_sha"] != run["commit_sha"]
        || cp.pointer("/attestation/algorithm").and_then(Value::as_str) != Some("hmac-sha256")
    {
        return Err(AppError::Conflict(
            "Wait for a current, validated checkpoint.".into(),
        ));
    }
    let raw = cp
        .pointer("/attestation/payload_b64")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::Unavailable("Checkpoint attestation is missing.".into()))?;
    let bytes = STANDARD
        .decode(raw)
        .map_err(|_| AppError::Unavailable("Checkpoint attestation is unreadable.".into()))?;
    let payload: Value = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Unavailable("Checkpoint attestation is unreadable.".into()))?;
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
    ] {
        if payload[key] != run[key] {
            return Err(AppError::Unavailable(
                "Checkpoint scope does not match the Run.".into(),
            ));
        }
    }
    if payload["validation_id"] != cp["validation_id"]
        || payload["passed_checks"]
            .as_array()
            .is_none_or(|checks| checks.is_empty())
    {
        return Err(AppError::Conflict(
            "The checkpoint has not passed its checks.".into(),
        ));
    }
    Ok(
        json!({"payload":payload,"payload_b64":raw,"signature_hex":cp.pointer("/attestation/signature_hex")}),
    )
}
async fn preview(clients: &Clients, scope: &Scope, checkpoint: &Value) -> AppResult<Value> {
    let preview=clients.releases(&scope.backend_project,&scope.tenant,reqwest::Method::POST,&["v1","previews"],Some(&json!({"checkpoint_payload_b64":checkpoint["payload_b64"],"checkpoint_signature_hex":checkpoint["signature_hex"]}))).await?;
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
        "validation_id",
    ] {
        if preview[key] != checkpoint["payload"][key] {
            return Err(AppError::Unavailable(
                "Preview evidence does not match this checkpoint.".into(),
            ));
        }
    }
    Ok(preview)
}

/// All resources whose content may have reached this Run, including pending
/// feedback and sources removed from later input snapshots.
pub fn source_resource_ids(evidence: &Value) -> AppResult<Vec<Uuid>> {
    revisions::source_ids(evidence)
}

/// A dispatcher has already locked its immutable human decision and source
/// snapshot. Reuse that connection for artifact/review locks and proof creation.
/// The lease is present only when this call reserved the operation; the caller finishes it.
pub async fn dispatch_protected_in_connection(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    action: &str,
    payload: &Value,
    operation: &str,
    conn: &mut sqlx::PgConnection,
) -> AppResult<(Option<operations::Lease>, AppResult<Value>)> {
    if !["accept", "release"].contains(&action) {
        return Err(AppError::Forbidden);
    }
    let scope = scope(
        state,
        actor,
        thread,
        if action == "accept" {
            "approve"
        } else {
            "release"
        },
    )
    .await?;
    let clients = Clients::configured(scope.org)?;
    let lease = match operations::begin(state, scope.org, thread, actor, operation, action, payload)
        .await?
    {
        operations::Reservation::Complete(receipt) => return Ok((None, Ok(receipt))),
        operations::Reservation::Held(lease) => lease,
    };
    let outcome = protected_outcome(
        state, actor, &scope, &clients, action, payload, operation, conn,
    )
    .await;
    Ok((Some(lease), outcome))
}

/// Use only the exact persisted operation reserved before entering the proof transaction.
pub(crate) async fn dispatch_reserved_protected_in_connection(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    action: &str,
    payload: &Value,
    operation: &str,
    conn: &mut sqlx::PgConnection,
) -> AppResult<Value> {
    if !["accept", "release"].contains(&action) {
        return Err(AppError::Forbidden);
    }
    let scope = scope(
        state,
        actor,
        thread,
        if action == "accept" {
            "approve"
        } else {
            "release"
        },
    )
    .await?;
    let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action=$5 AND request=$6 AND state='dispatching' AND lease_until>clock_timestamp())").bind(scope.org).bind(thread).bind(actor).bind(operation).bind(action).bind(payload).fetch_one(&mut *conn).await?;
    if !valid {
        return Err(AppError::Unavailable(
            "The owning operation reservation expired or changed.".into(),
        ));
    }
    let clients = Clients::configured(scope.org)?;
    protected_outcome(
        state, actor, &scope, &clients, action, payload, operation, conn,
    )
    .await
}
async fn protected_outcome(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    action: &str,
    payload: &Value,
    operation: &str,
    conn: &mut sqlx::PgConnection,
) -> AppResult<Value> {
    let result = if action == "release" {
        acceptance::release_in_connection(
            state,
            actor,
            scope,
            clients,
            payload,
            operation,
            Some(conn),
        )
        .await
    } else {
        let (evidence, preview) = acceptance::accept_in_connection(
            state,
            actor,
            scope,
            clients,
            payload,
            operation,
            Some(&mut *conn),
        )
        .await?;
        let receipt = json!({"phase":"review","acceptanceOperationId":operation,"backend":{"acceptance":evidence,"preview":preview}});
        Ok(receipt)
    };
    // The caller commits the decision/proof and finishes this exact operation.
    result
}

/// The decoded bytes of the `file` parts among `parts`: what they take of a message's file
/// budget.
fn binary_bytes(parts: &[Value]) -> usize {
    parts
        .iter()
        .filter(|part| part["type"] == "file")
        .filter_map(|part| part["data"].as_str())
        .map(|data| data.len() / 4 * 3)
        .sum()
}

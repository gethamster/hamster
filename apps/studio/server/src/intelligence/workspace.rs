//! Reuse the workspace's owning operations under an issued execution context.
use super::ExecutionContext;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::extract::{Path, Query, State};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
mod delivery;

fn id(args: &Value, key: &str) -> AppResult<Uuid> {
    crate::workspace::payload_id(args, key)
}
fn user(context: &ExecutionContext) -> CurrentUser {
    CurrentUser {
        user_id: context.actor_id,
        session_id: Uuid::nil(),
    }
}

pub async fn audience_read(
    state: &AppState,
    context: &ExecutionContext,
    resource: Uuid,
) -> AppResult<()> {
    let org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1")
        .bind(resource)
        .fetch_optional(&state.pool)
        .await?;
    if org != Some(context.organization_id) {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check(context.actor_id, context.organization_id, resource, "read")
        .await?;
    for recipient in &context.audience {
        state
            .authz
            .check(*recipient, context.organization_id, resource, "read")
            .await?;
    }
    Ok(())
}

/// A shared organizational request may target its exact authorized descendant project.
/// Thread-scoped contexts retain their original parent and project ceiling.
pub(crate) async fn shared_creation_parent(
    state: &AppState,
    context: &ExecutionContext,
    project: Option<Uuid>,
) -> AppResult<Uuid> {
    let parent = context.resource_id.ok_or(AppError::Forbidden)?;
    audience_read(state, context, parent).await?;
    let kind: String = sqlx::query_scalar("SELECT kind FROM resources WHERE id=$1 AND org_id=$2")
        .bind(parent)
        .bind(context.organization_id)
        .fetch_one(&state.pool)
        .await?;
    if matches!(kind.as_str(), "organization" | "business_unit")
        && let Some(project) = project
    {
        let descendant:bool=sqlx::query_scalar("WITH RECURSIVE ancestry AS (SELECT id,parent_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='project' UNION SELECT r.id,r.parent_id FROM resources r JOIN ancestry a ON r.id=a.parent_id WHERE r.org_id=$2) SELECT EXISTS(SELECT 1 FROM ancestry WHERE id=$3)")
                .bind(project).bind(context.organization_id).bind(parent).fetch_one(&state.pool).await?;
        if !descendant {
            return Err(AppError::Forbidden);
        }
        return Ok(project);
    }
    Ok(parent)
}

async fn projected_thread(
    state: &AppState,
    context: &ExecutionContext,
    thread: Uuid,
) -> AppResult<Value> {
    audience_read(state, context, thread).await?;
    // Fail closed before any projection fetches linked private text. The owner
    // projection still controls versions, reviews, execution and release evidence.
    let descendants:Vec<Uuid>=sqlx::query_scalar("WITH RECURSIVE children AS (SELECT id FROM resources WHERE parent_id=$1 AND org_id=$2 UNION SELECT r.id FROM resources r JOIN children c ON r.parent_id=c.id WHERE r.org_id=$2) SELECT id FROM children").bind(thread).bind(context.organization_id).fetch_all(&state.pool).await?;
    for source in descendants {
        if state
            .authz
            .check(context.actor_id, context.organization_id, source, "read")
            .await
            .is_ok()
        {
            audience_read(state, context, source).await?;
        }
    }
    let forwarded:Vec<String>=sqlx::query_scalar("SELECT DISTINCT provenance->>'sourceId' FROM workspace_messages WHERE thread_id=$1 AND provenance->>'sourceId' IS NOT NULL").bind(thread).fetch_all(&state.pool).await?;
    for source in forwarded {
        let source = Uuid::parse_str(&source).map_err(|_| AppError::Forbidden)?;
        if state
            .authz
            .check(context.actor_id, context.organization_id, source, "read")
            .await
            .is_ok()
        {
            audience_read(state, context, source).await?;
        }
    }
    crate::workspace::project_thread(state, context.actor_id, thread).await
}

/// The 100 most recently updated threads the actor may read. `kind='thread'` lets the
/// planner walk `resources_authorized_listing` newest first and stop at the hundredth visible
/// thread. Without it, the policy function ran on every thread of the organization before the
/// sort: about 13 s per orientation on Foundry, 2026-11-25, on a pooled connection.
const ORIENTATION_THREADS: &str = "SELECT r.id FROM resources r WHERE r.org_id=$1 AND r.kind='thread' AND EXISTS(SELECT 1 FROM workspace_threads t WHERE t.id=r.id) AND authz_permission_valid($1,$2,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT 100";

pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "workspace.orient" => {
            let ids: Vec<Uuid> = sqlx::query_scalar(ORIENTATION_THREADS)
                .bind(context.organization_id)
                .bind(context.actor_id)
                .fetch_all(&state.pool)
                .await?;
            let mut work = Vec::new();
            for resource in ids {
                if audience_read(state, context, resource).await.is_err() {
                    continue;
                }
                let row=sqlx::query("SELECT t.title,t.phase,r.version,r.project_id FROM workspace_threads t JOIN resources r ON r.id=t.id WHERE t.id=$1").bind(resource).fetch_one(&state.pool).await?;
                work.push(json!({"id":resource,"title":row.get::<String,_>("title"),"phase":row.get::<String,_>("phase"),"version":row.get::<i64,_>("version"),"projectId":row.get::<Option<Uuid>,_>("project_id")}));
            }
            Ok(json!({"context":context,"work":work}))
        }
        "workspace.context" => {
            let kind = args["kind"]
                .as_str()
                .ok_or_else(|| AppError::Invalid("Select a context type.".into()))?;
            match kind {
                "projects" => {
                    let projects = state.authz.accessible_projects(context.actor_id).await?;
                    let mut visible = Vec::new();
                    for project in projects {
                        if project["orgId"] != context.organization_id.to_string() {
                            continue;
                        }
                        let resource = id(&project, "id")?;
                        if audience_read(state, context, resource).await.is_ok() {
                            visible.push(project);
                        }
                    }
                    Ok(json!(visible))
                }
                "threads" => execute_orientation(state, context).await,
                "thread" => projected_thread(state, context, id(&args, "id")?).await,
                "thread_delivery" => delivery::inspect(state, context, id(&args, "id")?).await,
                "document" => {
                    let document = id(&args, "id")?;
                    audience_read(state, context, document).await?;
                    crate::knowledge_files::artifacts::project(state, context.actor_id, document)
                        .await
                }
                "thread_events" => {
                    let thread = id(&args, "id")?;
                    audience_read(state, context, thread).await?;
                    let query = serde_json::from_value(json!({"cursor":args.get("cursor")}))
                        .map_err(|_| AppError::Invalid("Invalid event cursor.".into()))?;
                    let result = crate::workspace::events(
                        State(state.clone()),
                        user(context),
                        Path(thread),
                        Query(query),
                    )
                    .await?
                    .0;
                    let mut visible = Vec::new();
                    for event in result.as_array().ok_or_else(|| {
                        AppError::Internal(anyhow::anyhow!("Invalid event projection"))
                    })? {
                        let source = event["data"]["artifactId"]
                            .as_str()
                            .or_else(|| event["data"]["resourceId"].as_str())
                            .and_then(|s| s.parse().ok());
                        if let Some(source) = source
                            && audience_read(state, context, source).await.is_err()
                        {
                            continue;
                        }
                        visible.push(event.clone());
                    }
                    Ok(json!(visible))
                }
                "document_revisions" => {
                    let document = id(&args, "id")?;
                    crate::knowledge_files::native_history(state, context, document, None).await
                }
                "document_revision" => {
                    let document = id(&args, "id")?;
                    let revision = id(&args, "revision").or_else(|_| id(&args, "checkpointId"))?;
                    crate::knowledge_files::native_history(state, context, document, Some(revision))
                        .await
                }
                _ => Err(AppError::Invalid("Unknown context type.".into())),
            }
        }
        "workspace.create_thread" => {
            let shared = context
                .audience
                .iter()
                .any(|actor| *actor != context.actor_id);
            let mut request = args;
            request["orgId"] = json!(context.organization_id);
            if request.get("projectId").is_none() {
                request["projectId"] = json!(context.project_id);
            }
            let project = request["projectId"]
                .as_str()
                .map(|project| project.parse::<Uuid>())
                .transpose()
                .map_err(|_| AppError::Invalid("Invalid project.".into()))?;
            if let Some(project) = project {
                audience_read(state, context, project).await?;
            }
            let parent = if shared {
                Some(shared_creation_parent(state, context, project).await?)
            } else {
                None
            };
            let input = serde_json::from_value(request)
                .map_err(|_| AppError::Invalid("Invalid work creation request.".into()))?;
            crate::workspace::create_thread_in_context(state, context.actor_id, input, parent).await
        }
        "workspace.command" => {
            let mut request = args;
            let thread = id(&request, "threadId")?;
            audience_read(state, context, thread).await?;
            let action = request["action"]
                .as_str()
                .ok_or_else(|| AppError::Invalid("Select an action.".into()))?;
            if [
                "accept",
                "review",
                "withdraw_review",
                "release",
                "release_policy",
                "participants",
                "message",
                "forward_message",
            ]
            .contains(&action)
            {
                return Err(AppError::Forbidden);
            }
            if let Some(source) = request["payload"]["resourceId"]
                .as_str()
                .or_else(|| request["payload"]["documentId"].as_str())
            {
                audience_read(
                    state,
                    context,
                    source
                        .parse()
                        .map_err(|_| AppError::Invalid("Invalid resource.".into()))?,
                )
                .await?;
            }
            if action == "build" {
                let operation = request["operationId"]
                    .as_str()
                    .ok_or_else(|| AppError::Invalid("Provide a stable operation ID.".into()))?;
                crate::workspace::commands::require_recorded_build(
                    &state.pool,
                    context.organization_id,
                    context.actor_id,
                    thread,
                    operation,
                )
                .await?;
            }
            request
                .as_object_mut()
                .ok_or_else(|| AppError::Invalid("Invalid command.".into()))?
                .remove("threadId");
            let command = serde_json::from_value(request)
                .map_err(|_| AppError::Invalid("Invalid workspace command.".into()))?;
            let _ =
                crate::workspace::commands::execute_agent(state, context.actor_id, thread, command)
                    .await?;
            projected_thread(state, context, thread).await
        }
        "workspace.read_document" => {
            let document = id(&args, "documentId")?;
            audience_read(state, context, document).await?;
            crate::knowledge_files::artifacts::project(state, context.actor_id, document).await
        }
        _ => Err(AppError::Invalid("Unknown workspace capability.".into())),
    }
}

/// Longest delivery progress excerpt in a thread listing.
const SUMMARY_PROGRESS_CHARS: usize = 280;

/// One row of the `threads` listing: what identifies a thread and where it stands. The full
/// projection carries delivery results, validation runs and accepted knowledge (about 20 kB a
/// thread), and a listing stays in the agent's context on every later model call, so that
/// detail is read for one thread with kind `thread`.
fn thread_summary(thread: &Value) -> Value {
    let mut summary = serde_json::Map::new();
    for key in [
        "id",
        "title",
        "phase",
        "state",
        "stage",
        "projectId",
        "project",
        "version",
    ] {
        if let Some(value) = thread.get(key).filter(|value| !value.is_null()) {
            summary.insert(key.into(), value.clone());
        }
    }
    // Status and brief let Chief tell where new work goes (decision 3b0dca1d): it joins an open
    // or Done thread whose brief it serves, and a Closed thread only gets a new thread after it.
    let status = &thread["teamWork"]["attention"]["status"];
    if status.is_object() {
        summary.insert(
            "status".into(),
            json!({"key": status["key"], "label": status["label"], "detail": status["detail"]}),
        );
    }
    if let Some(brief) = thread["brief"].as_str().filter(|b| !b.is_empty()) {
        summary.insert(
            "brief".into(),
            json!(
                brief
                    .chars()
                    .take(SUMMARY_PROGRESS_CHARS)
                    .collect::<String>()
            ),
        );
    }
    let work = &thread["teamWork"];
    if work.is_object() {
        let mut delivery = json!({"state": work["state"]});
        if let Some(progress) = work["progress"].as_str() {
            let excerpt: String = progress.chars().take(SUMMARY_PROGRESS_CHARS).collect();
            delivery["progressTruncated"] = json!(excerpt.len() < progress.len());
            delivery["progress"] = json!(excerpt);
        }
        summary.insert("teamWork".into(), delivery);
    }
    Value::Object(summary)
}

async fn execute_orientation(state: &AppState, context: &ExecutionContext) -> AppResult<Value> {
    let ids: Vec<Uuid> = sqlx::query_scalar(ORIENTATION_THREADS)
        .bind(context.organization_id)
        .bind(context.actor_id)
        .fetch_all(&state.pool)
        .await?;
    let mut visible = Vec::new();
    for thread in ids {
        match projected_thread(state, context, thread).await {
            Ok(value) => {
                // Chief names each thread with its real link, never one it composes.
                let mut summary = thread_summary(&value);
                summary["studioUrl"] = json!(crate::team_work::actions::thread_link(state, thread));
                visible.push(summary);
            }
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(json!(visible))
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    /// Foundry, 2026-11-10: five full thread projections were a 103 kB tool result that
    /// tripled a Chief ask's context and was resent on each of its later model calls.
    #[test]
    fn a_thread_listing_row_omits_delivery_detail() {
        let thread = json!({
            "id": "b5dd5985-6709-4b2d-8404-8c2228f6af56",
            "title": "Bind checkout",
            "phase": "discovery",
            "state": "Done",
            "stage": "Execution complete",
            "projectId": "6347876f-a50f-4660-8610-786d3694b582",
            "project": "System",
            "version": 1,
            "runId": null,
            "acceptedKnowledge": [{"body": "k".repeat(5_000)}],
            "messages": [{"text": "m".repeat(5_000)}],
            "teamWork": {
                "state": "completed",
                "progress": "é".repeat(1_000),
                "results": [{"validationRuns": [{"outputTail": "v".repeat(10_000)}]}],
            },
        });
        let summary = thread_summary(&thread);
        assert!(summary.to_string().len() < 1_200, "{summary}");
        assert_eq!(summary["id"], thread["id"]);
        assert_eq!(summary["stage"], "Execution complete");
        assert_eq!(summary["teamWork"]["state"], "completed");
        assert_eq!(summary["teamWork"]["progressTruncated"], true);
        assert_eq!(
            summary["teamWork"]["progress"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            SUMMARY_PROGRESS_CHARS
        );
        for omitted in ["acceptedKnowledge", "messages", "runId"] {
            assert!(summary.get(omitted).is_none(), "{omitted}");
        }
        assert!(summary["teamWork"].get("results").is_none());
        // A thread with no delivery has no delivery row, and short progress is kept whole.
        assert!(
            thread_summary(&json!({"id": "t"}))
                .get("teamWork")
                .is_none()
        );
        let short = thread_summary(&json!({"teamWork": {"state": "running", "progress": "ok"}}));
        assert_eq!(short["teamWork"]["progress"], "ok");
        assert_eq!(short["teamWork"]["progressTruncated"], false);
        // Chief sees each thread's status and brief, to tell where new work goes.
        let closed = thread_summary(&json!({
            "brief": "b".repeat(1_000),
            "teamWork": {"attention": {"status": {"key": "closed", "label": "Closed", "detail": "Dropped", "closed": {"note": "n"}}}},
        }));
        assert_eq!(
            closed["status"],
            json!({"key": "closed", "label": "Closed", "detail": "Dropped"})
        );
        assert_eq!(
            closed["brief"].as_str().map(|b| b.chars().count()),
            Some(SUMMARY_PROGRESS_CHARS)
        );
    }
}

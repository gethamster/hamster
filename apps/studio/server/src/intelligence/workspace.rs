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
/// Thread-scoped and automation contexts retain their original parent and project ceiling.
async fn shared_creation_parent(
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
    if matches!(kind.as_str(), "organization" | "business_unit") {
        if let Some(project) = project {
            let descendant:bool=sqlx::query_scalar("WITH RECURSIVE ancestry AS (SELECT id,parent_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='project' UNION SELECT r.id,r.parent_id FROM resources r JOIN ancestry a ON r.id=a.parent_id WHERE r.org_id=$2) SELECT EXISTS(SELECT 1 FROM ancestry WHERE id=$3)")
                .bind(project).bind(context.organization_id).bind(parent).fetch_one(&state.pool).await?;
            if !descendant {
                return Err(AppError::Forbidden);
            }
            return Ok(project);
        }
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

pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "workspace.orient" => {
            let ids:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.org_id=$1 AND authz_permission_valid($1,$2,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT 100").bind(context.organization_id).bind(context.actor_id).fetch_all(&state.pool).await?;
            let mut work = Vec::new();
            for resource in ids {
                if audience_read(state, context, resource).await.is_err() {
                    continue;
                }
                let row=sqlx::query("SELECT t.title,t.thread_kind,t.phase,r.version,r.project_id FROM workspace_threads t JOIN resources r ON r.id=t.id WHERE t.id=$1").bind(resource).fetch_one(&state.pool).await?;
                work.push(json!({"id":resource,"title":row.get::<String,_>("title"),"kind":row.get::<String,_>("thread_kind"),"phase":row.get::<String,_>("phase"),"version":row.get::<i64,_>("version"),"projectId":row.get::<Option<Uuid>,_>("project_id")}));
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
                    crate::documents::project(state, context.actor_id, document).await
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
                        if let Some(source) = source {
                            if audience_read(state, context, source).await.is_err() {
                                continue;
                            }
                        }
                        visible.push(event.clone());
                    }
                    Ok(json!(visible))
                }
                "document_revisions" => {
                    let document = id(&args, "id")?;
                    audience_read(state, context, document).await?;
                    Ok(crate::documents::revisions(
                        State(state.clone()),
                        user(context),
                        Path(document),
                    )
                    .await?
                    .0)
                }
                "document_revision" => {
                    let document = id(&args, "id")?;
                    audience_read(state, context, document).await?;
                    Ok(crate::documents::revision(
                        State(state.clone()),
                        user(context),
                        Path((document, id(&args, "checkpointId")?)),
                    )
                    .await?
                    .0)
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
                "membership",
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
            let maintenance =
                super::upstream_maintenance::for_command(state, context, action).await?;
            request
                .as_object_mut()
                .ok_or_else(|| AppError::Invalid("Invalid command.".into()))?
                .remove("threadId");
            let command = serde_json::from_value(request)
                .map_err(|_| AppError::Invalid("Invalid workspace command.".into()))?;
            let _ = crate::workspace::commands::execute_agent_with_maintenance(
                state,
                context.actor_id,
                thread,
                command,
                maintenance,
            )
            .await?;
            projected_thread(state, context, thread).await
        }
        "workspace.read_document" => {
            let document = id(&args, "documentId")?;
            audience_read(state, context, document).await?;
            crate::documents::project(state, context.actor_id, document).await
        }
        "workspace.edit_document" => {
            let document = id(&args, "documentId")?;
            audience_read(state, context, document).await?;
            let sequence = args["expectedSequence"].as_i64().ok_or_else(|| {
                AppError::Invalid("Read the document sequence before editing.".into())
            })?;
            let text = |key: &str| {
                args[key]
                    .as_str()
                    .ok_or_else(|| AppError::Invalid(format!("Provide {key}.")))
            };
            crate::documents::apply_text_edit_operation(
                state,
                context.actor_id,
                document,
                sequence,
                text("find")?,
                text("replacement")?,
                text("operationId")?,
            )
            .await
        }
        _ => Err(AppError::Invalid("Unknown workspace capability.".into())),
    }
}

async fn execute_orientation(state: &AppState, context: &ExecutionContext) -> AppResult<Value> {
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.org_id=$1 AND authz_permission_valid($1,$2,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT 100").bind(context.organization_id).bind(context.actor_id).fetch_all(&state.pool).await?;
    let mut visible = Vec::new();
    for thread in ids {
        match projected_thread(state, context, thread).await {
            Ok(value) => visible.push(value),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(json!(visible))
}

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
#[cfg(test)]
mod github_warning_smoke;
#[cfg(test)]
mod listing_scale_smoke;
#[cfg(test)]
mod orientation_smoke;
#[cfg(test)]
mod project_scope_smoke;
pub(crate) mod setup_help;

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
    audience_read_checked(state, context, resource, false).await
}

pub(super) async fn audience_read_checked(
    state: &AppState,
    context: &ExecutionContext,
    resource: Uuid,
    require_org_wide: bool,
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
    if require_org_wide {
        let open = super::projects::permitted_by_all_active_members(
            &state.pool,
            context.organization_id,
            &[resource],
            "read",
        )
        .await?;
        if !open.contains(&resource) {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}

/// Resolve the single-project authorization state and execution context for reading `resource`.
///
/// When `resource` belongs to another project in [`super::projects::AllowedProjects`] for this
/// conversation (for example in a Slack DM whose external grant is fenced to the home project),
/// returns that project's `within_project` state and scoped context so cross-project reads
/// succeed under the same audience boundary as `projects.read`. In `fallback = true` channels,
/// sets `require_org_wide = true` for non-home projects so every checked resource (including
/// thread descendants, artifacts, and forwarded sources) must be readable by all active
/// organization members.
///
/// When `missing_falls_back` is true (used by `document_revisions` / `document_revision`, which
/// also serve unlinked OKF files that have no row in `resources`), a missing `resources` row
/// keeps the caller's original `(state, context)` instead of returning `Forbidden`.
async fn resolve_resource_scope(
    state: &AppState,
    context: &ExecutionContext,
    resource: Uuid,
    missing_falls_back: bool,
) -> AppResult<(AppState, ExecutionContext, bool)> {
    let row: Option<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT org_id, project_id FROM resources WHERE id = $1")
            .bind(resource)
            .fetch_optional(&state.pool)
            .await?;
    let Some((org_id, project_id)) = row else {
        return if missing_falls_back {
            Ok((state.clone(), context.clone(), false))
        } else {
            Err(AppError::Forbidden)
        };
    };
    if org_id != context.organization_id {
        return Err(AppError::Forbidden);
    }
    if let Some(target_project) = project_id
        && Some(target_project) != context.project_id
    {
        let allowed = super::projects::AllowedProjects::load(state, context).await?;
        if allowed.contains(target_project) {
            let require_org_wide = allowed.fallback() && Some(target_project) != allowed.home();
            return Ok((
                allowed.state_for(state, target_project)?,
                allowed.context_for(context, target_project)?,
                require_org_wide,
            ));
        }
    }
    Ok((state.clone(), context.clone(), false))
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

pub(super) async fn projected_thread(
    state: &AppState,
    context: &ExecutionContext,
    thread: Uuid,
) -> AppResult<Value> {
    projected_thread_checked(state, context, thread, false).await
}

pub(super) async fn projected_thread_checked(
    state: &AppState,
    context: &ExecutionContext,
    thread: Uuid,
    require_org_wide: bool,
) -> AppResult<Value> {
    audience_read_checked(state, context, thread, require_org_wide).await?;
    // Fail closed before any projection fetches linked private text. The owner
    // projection still controls versions, reviews, execution and release evidence.
    let descendants:Vec<Uuid>=sqlx::query_scalar("WITH RECURSIVE children AS (SELECT id FROM resources WHERE parent_id=$1 AND org_id=$2 UNION SELECT r.id FROM resources r JOIN children c ON r.parent_id=c.id WHERE r.org_id=$2) SELECT id FROM children").bind(thread).bind(context.organization_id).fetch_all(&state.pool).await?;
    for source in descendants.iter().copied() {
        if state
            .authz
            .check(context.actor_id, context.organization_id, source, "read")
            .await
            .is_ok()
        {
            audience_read_checked(state, context, source, require_org_wide).await?;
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
            audience_read_checked(state, context, source, require_org_wide).await?;
        }
    }
    let projected = crate::workspace::project_thread(state, context.actor_id, thread).await?;
    for_audience(state, context, projected, &descendants, require_org_wide).await
}

/// The thread's conversation for everyone Chief answers. What is on the thread (`checked`) was
/// checked for the whole audience above; an entry can also name a document that is not.
async fn for_audience(
    state: &AppState,
    context: &ExecutionContext,
    mut projected: Value,
    checked: &[Uuid],
    require_org_wide: bool,
) -> AppResult<Value> {
    use crate::thread_conversation::readers;
    let Value::Array(entries) = projected["conversation"].take() else {
        return Ok(projected);
    };
    let named = readers::documents(&entries);
    let mut allowed: std::collections::HashSet<Uuid> = named.iter().copied().collect();
    let ids: Vec<Uuid> = named
        .into_iter()
        .filter(|id| !checked.contains(id))
        .collect();
    if !ids.is_empty() {
        let project: Option<Uuid> =
            serde_json::from_value(projected["projectId"].clone()).unwrap_or_default();
        let asked: Vec<Uuid> = ids.iter().copied().chain(project).collect();
        let audience: Vec<Uuid> = context
            .audience
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut conn = state.pool.acquire().await?;
        if !audience.is_empty() {
            let open = sqlx::query_scalar::<_, Uuid>(
                "SELECT r.id FROM unnest($3::uuid[]) AS actor(id) CROSS JOIN LATERAL authz_permitted_resources($1,actor.id,$2::uuid[],'read') AS r(id) GROUP BY r.id HAVING count(DISTINCT actor.id)=$4",
            )
            .bind(context.organization_id)
            .bind(&asked)
            .bind(&audience)
            .bind(audience.len() as i64)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
            let theirs = readers::settled(&mut conn, &ids, project, &open).await;
            allowed.retain(|id| checked.contains(id) || theirs.contains(id));
        }
        if require_org_wide {
            let open = super::projects::permitted_by_all_active_members(
                &mut *conn,
                context.organization_id,
                &asked,
                "read",
            )
            .await?
            .into_iter()
            .collect();
            let theirs = readers::settled(&mut conn, &ids, project, &open).await;
            allowed.retain(|id| checked.contains(id) || theirs.contains(id));
        }
    }
    projected["conversation"] = json!(readers::keep(entries, &allowed));
    Ok(projected)
}

/// How many threads the orientation lists.
const ORIENTATION_LIMIT: usize = 100;
/// How many threads, newest first, one permission check covers.
const ORIENTATION_WINDOW: i64 = 500;

/// The 100 most recently updated threads the actor may read under this request's scope.
/// Threads are read newest first along `resources_authorized_listing`, a window at a time,
/// and each window is checked in one `filter_visible` call. Checking each thread with
/// `authz_permission_valid` took about 20 ms a thread on Foundry, 2026-11-26: a 703-thread
/// organization's list ran past the 30 s callback limit.
async fn orientation_threads(state: &AppState, context: &ExecutionContext) -> AppResult<Vec<Uuid>> {
    let Some(project) = listing_scope(state)? else {
        return Ok(Vec::new());
    };
    let mut visible = Vec::new();
    let mut after: Option<(chrono::DateTime<chrono::Utc>, Uuid)> = None;
    loop {
        let window: Vec<(Uuid, chrono::DateTime<chrono::Utc>)> = sqlx::query_as("SELECT r.id,r.updated_at FROM resources r WHERE r.org_id=$1 AND r.kind='thread' AND ($5::uuid IS NULL OR r.project_id=$5) AND EXISTS(SELECT 1 FROM workspace_threads t WHERE t.id=r.id) AND ($2::timestamptz IS NULL OR r.updated_at<$2 OR (r.updated_at=$2 AND r.id>$3)) ORDER BY r.updated_at DESC,r.id LIMIT $4")
            .bind(context.organization_id)
            .bind(after.map(|(at, _)| at))
            .bind(after.map(|(_, id)| id))
            .bind(ORIENTATION_WINDOW)
            .bind(project)
            .fetch_all(&state.pool)
            .await?;
        let ids: Vec<Uuid> = window.iter().map(|(id, _)| *id).collect();
        visible.extend(readable(state, context, ids).await?);
        if visible.len() >= ORIENTATION_LIMIT || (window.len() as i64) < ORIENTATION_WINDOW {
            visible.truncate(ORIENTATION_LIMIT);
            return Ok(visible);
        }
        after = window.last().map(|(id, at)| (*at, *id));
    }
}

/// The project a listing is confined to: `Some(None)` for none, `None` when this request's
/// scope admits nothing. A Chief ask over an agent connection runs within that connection's
/// project, and every record its result names is checked again under that scope before the
/// result is returned (`sources::capture`). A listing across projects named threads of other
/// projects and refused the whole call (Foundry, 2026-12-02).
fn listing_scope(state: &AppState) -> AppResult<Option<Option<Uuid>>> {
    match state.authz.read_query_scope() {
        Ok(scope) => Ok(Some(scope.project)),
        Err(AppError::Forbidden) => Ok(None),
        Err(error) => Err(error),
    }
}

/// `ids` the actor may read under this request's scope, in order.
pub(super) async fn readable(
    state: &AppState,
    context: &ExecutionContext,
    ids: Vec<Uuid>,
) -> AppResult<Vec<Uuid>> {
    if ids.is_empty() {
        return Ok(ids);
    }
    state
        .authz
        .filter_visible(context.actor_id, context.organization_id, ids, "read")
        .await
}

pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "workspace.orient" => {
            let ids = orientation_threads(state, context).await?;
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
        "workspace.setup_help" => setup_help::execute(state, context, args).await,
        "workspace.context" => {
            let kind = args["kind"]
                .as_str()
                .ok_or_else(|| AppError::Invalid("Select a context type.".into()))?;
            match kind {
                "projects" => {
                    if context.external_grant_id.is_some() {
                        let allowed =
                            super::projects::AllowedProjects::load(state, context).await?;
                        let projects = state
                            .authz
                            .across_projects()
                            .accessible_projects(context.actor_id)
                            .await?;
                        let mut visible = Vec::new();
                        for project in projects {
                            if project["orgId"] != context.organization_id.to_string() {
                                continue;
                            }
                            let resource = id(&project, "id")?;
                            if !allowed.contains(resource) {
                                continue;
                            }
                            let proj_state = allowed.state_for(state, resource)?;
                            if audience_read(&proj_state, context, resource).await.is_ok() {
                                visible.push(project);
                            }
                        }
                        Ok(json!(visible))
                    } else {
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
                }
                "threads" => {
                    threads_for(state, context, args.get("q").and_then(Value::as_str)).await
                }
                "thread" => {
                    Box::pin(async {
                        let thread = id(&args, "id")?;
                        let (scoped_state, scoped_ctx, require_org_wide) =
                            resolve_resource_scope(state, context, thread, false).await?;
                        projected_thread_checked(
                            &scoped_state,
                            &scoped_ctx,
                            thread,
                            require_org_wide,
                        )
                        .await
                    })
                    .await
                }
                "thread_delivery" => {
                    Box::pin(async {
                        let thread = id(&args, "id")?;
                        let (scoped_state, scoped_ctx, require_org_wide) =
                            resolve_resource_scope(state, context, thread, false).await?;
                        delivery::inspect_checked(
                            &scoped_state,
                            &scoped_ctx,
                            thread,
                            require_org_wide,
                        )
                        .await
                    })
                    .await
                }
                "document" => {
                    Box::pin(async {
                        let document = id(&args, "id")?;
                        let (scoped_state, scoped_ctx, require_org_wide) =
                            resolve_resource_scope(state, context, document, false).await?;
                        audience_read_checked(
                            &scoped_state,
                            &scoped_ctx,
                            document,
                            require_org_wide,
                        )
                        .await?;
                        crate::knowledge_files::artifacts::project(
                            &scoped_state,
                            scoped_ctx.actor_id,
                            document,
                        )
                        .await
                    })
                    .await
                }
                "thread_events" => {
                    Box::pin(async {
                        let thread = id(&args, "id")?;
                        let (scoped_state, scoped_ctx, require_org_wide) =
                            resolve_resource_scope(state, context, thread, false).await?;
                        audience_read_checked(&scoped_state, &scoped_ctx, thread, require_org_wide)
                            .await?;
                        let query = serde_json::from_value(json!({"cursor":args.get("cursor")}))
                            .map_err(|_| AppError::Invalid("Invalid event cursor.".into()))?;
                        let result = crate::workspace::events(
                            State(scoped_state.clone()),
                            user(&scoped_ctx),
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
                                && audience_read_checked(
                                    &scoped_state,
                                    &scoped_ctx,
                                    source,
                                    require_org_wide,
                                )
                                .await
                                .is_err()
                            {
                                continue;
                            }
                            visible.push(event.clone());
                        }
                        Ok(json!(visible))
                    })
                    .await
                }
                "document_revisions" => {
                    Box::pin(async {
                        let document = id(&args, "id")?;
                        let (scoped_state, scoped_ctx, require_org_wide) =
                            resolve_resource_scope(state, context, document, true).await?;
                        if require_org_wide {
                            audience_read_checked(&scoped_state, &scoped_ctx, document, true)
                                .await?;
                        }
                        crate::knowledge_files::native_history(
                            &scoped_state,
                            &scoped_ctx,
                            document,
                            None,
                        )
                        .await
                    })
                    .await
                }
                "document_revision" => {
                    Box::pin(async {
                        let document = id(&args, "id")?;
                        let revision =
                            id(&args, "revision").or_else(|_| id(&args, "checkpointId"))?;
                        let (scoped_state, scoped_ctx, require_org_wide) =
                            resolve_resource_scope(state, context, document, true).await?;
                        if require_org_wide {
                            audience_read_checked(&scoped_state, &scoped_ctx, document, true)
                                .await?;
                        }
                        crate::knowledge_files::native_history(
                            &scoped_state,
                            &scoped_ctx,
                            document,
                            Some(revision),
                        )
                        .await
                    })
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
            let mut created =
                crate::workspace::create_thread_in_context(state, context.actor_id, input, parent)
                    .await?;
            if let Some(project) = project {
                add_unlinked_github_warning(state, context, project, &mut created).await;
            }
            Ok(created)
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
                .or_else(|| request["payload"]["replacedBy"].as_str())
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
            let mut command: crate::workspace::Command = serde_json::from_value(request)
                .map_err(|_| AppError::Invalid("Invalid workspace command.".into()))?;
            crate::workspace::from_agent(&command.action, &mut command.payload, None);
            let _ =
                crate::workspace::commands::execute_agent(state, context.actor_id, thread, command)
                    .await?;
            projected_thread(state, context, thread).await
        }
        "workspace.read_document" => {
            let document = id(&args, "documentId")?;
            let (scoped_state, scoped_ctx, require_org_wide) =
                resolve_resource_scope(state, context, document, false).await?;
            audience_read_checked(&scoped_state, &scoped_ctx, document, require_org_wide).await?;
            crate::knowledge_files::artifacts::project(&scoped_state, scoped_ctx.actor_id, document)
                .await
        }
        _ => Err(AppError::Invalid("Unknown workspace capability.".into())),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloseThreadInput {
    thread_id: Uuid,
    operation_id: String,
    reason: String,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    replaced_by: Option<Uuid>,
    #[serde(default)]
    expected_version: Option<i64>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReopenThreadInput {
    thread_id: Uuid,
    operation_id: String,
    reason: String,
    #[serde(default)]
    expected_version: Option<i64>,
}

async fn reject_minion_conversation(state: &AppState, context: &ExecutionContext) -> AppResult<()> {
    if let Some(conversation) = context.conversation_id {
        let managed: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE conversation_id=$1)")
                .bind(conversation)
                .fetch_one(&state.pool)
                .await?;
        if managed {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}

/// Confine thread mutations to the conversation's organization and project scope.
async fn require_thread_in_scope(
    state: &AppState,
    context: &ExecutionContext,
    thread_id: Uuid,
) -> AppResult<()> {
    let scoped: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND ($3::uuid IS NULL OR project_id=$3) AND kind='thread')",
    )
    .bind(thread_id)
    .bind(context.organization_id)
    .bind(context.project_id)
    .fetch_one(&state.pool)
    .await?;
    if !scoped {
        return Err(AppError::NotFound);
    }
    Ok(())
}

fn lifecycle_summary(state: &AppState, thread_id: Uuid, projected: &Value) -> Value {
    let mut summary = thread_summary(projected);
    if let Some(map) = summary.as_object_mut() {
        map.insert(
            "studioUrl".into(),
            json!(crate::team_work::actions::thread_link(state, thread_id)),
        );
        if let Some(closed) = projected["teamWork"]["attention"]["status"]
            .get("closed")
            .filter(|v| !v.is_null())
        {
            map.insert("closed".into(), closed.clone());
        }
    }
    summary
}

/// Close a thread for Chief (`finished`, `replaced`, or `dropped`), enforcing audience read
/// visibility and the owning lifecycle check (thread owner or project admin).
pub(crate) async fn close_thread(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    reject_minion_conversation(state, context).await?;
    let input: CloseThreadInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Provide threadId, operationId and reason (finished, replaced or dropped).".into(),
        )
    })?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    require_thread_in_scope(state, context, input.thread_id).await?;
    audience_read(state, context, input.thread_id).await?;
    if let Some(replaced_by) = input.replaced_by {
        require_thread_in_scope(state, context, replaced_by).await?;
        audience_read(state, context, replaced_by).await?;
    }
    let operation_id = match context.conversation_id {
        Some(conversation) => format!("chief:{conversation}:{}", input.operation_id),
        None => input.operation_id,
    };
    let mut payload = json!({ "reason": input.reason });
    if let Some(note) = input.note {
        payload["note"] = json!(note);
    }
    if let Some(replaced_by) = input.replaced_by {
        payload["replacedBy"] = json!(replaced_by);
    }
    let _ = crate::workspace::commands::execute_agent(
        state,
        context.actor_id,
        input.thread_id,
        crate::workspace::commands::Command {
            operation_id,
            expected_version: input.expected_version,
            action: "close".into(),
            payload,
        },
    )
    .await?;
    let projected = projected_thread(state, context, input.thread_id).await?;
    Ok(lifecycle_summary(state, input.thread_id, &projected))
}

/// Reopen a closed thread for Chief, enforcing audience read visibility and the owning
/// lifecycle check (thread owner or project admin).
pub(crate) async fn reopen_thread(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    reject_minion_conversation(state, context).await?;
    let input: ReopenThreadInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid("Provide threadId, operationId and the reason to reopen.".into())
    })?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    require_thread_in_scope(state, context, input.thread_id).await?;
    audience_read(state, context, input.thread_id).await?;
    let operation_id = match context.conversation_id {
        Some(conversation) => format!("chief:{conversation}:{}", input.operation_id),
        None => input.operation_id,
    };
    let _ = crate::workspace::commands::execute_agent(
        state,
        context.actor_id,
        input.thread_id,
        crate::workspace::commands::Command {
            operation_id,
            expected_version: input.expected_version,
            action: "reopen".into(),
            payload: json!({ "reason": input.reason }),
        },
    )
    .await?;
    let projected = projected_thread(state, context, input.thread_id).await?;
    Ok(lifecycle_summary(state, input.thread_id, &projected))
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

/// How many threads a title or brief search returns. The newest-100 orientation stays the
/// default; a search is how Chief finds an older Done thread without reading every thread.
const SEARCH_THREADS: i64 = 25;
const THREAD_QUERY_MAX: usize = 200;

/// Words of `q` as `LIKE` patterns, with `%`, `_` and `\` escaped. Empty when `q` is blank.
pub(super) fn search_patterns(q: &str) -> AppResult<Vec<String>> {
    if q.chars().count() > THREAD_QUERY_MAX {
        return Err(AppError::Invalid(format!(
            "Give q as words of up to {THREAD_QUERY_MAX} characters."
        )));
    }
    Ok(q.split_whitespace()
        .map(|word| {
            let mut pattern = String::from('%');
            for ch in word.chars() {
                if matches!(ch, '%' | '_' | '\\') {
                    pattern.push('\\');
                }
                pattern.push(ch);
            }
            pattern.push('%');
            pattern
        })
        .collect())
}

/// Thread ids for Chief. With no `q`, the 100 newest the actor may read. With `q`, every
/// thread whose title or brief holds each word, newest first, capped at [`SEARCH_THREADS`].
/// The title filter runs before the permission check, so a search does not read the whole
/// organization the way an uncapped listing did (about 13 s on Foundry, 2026-11-25).
pub(crate) async fn thread_ids(
    state: &AppState,
    context: &ExecutionContext,
    q: Option<&str>,
) -> AppResult<Vec<Uuid>> {
    let patterns = q
        .map(search_patterns)
        .transpose()?
        .filter(|p| !p.is_empty());
    let Some(patterns) = patterns else {
        return orientation_threads(state, context).await;
    };
    let Some(project) = listing_scope(state)? else {
        return Ok(Vec::new());
    };
    let ids = sqlx::query_scalar(
        "SELECT r.id FROM resources r JOIN workspace_threads t ON t.id=r.id \
         WHERE r.org_id=$1 AND r.kind='thread' AND ($5::uuid IS NULL OR r.project_id=$5) \
         AND lower(t.title || ' ' || coalesce(t.brief,'')) LIKE ALL ($3::text[]) \
         AND authz_permission_valid($1,$2,r.id,'read',false,ARRAY[]::uuid[]) \
         ORDER BY r.updated_at DESC, r.id LIMIT $4",
    )
    .bind(context.organization_id)
    .bind(context.actor_id)
    .bind(
        patterns
            .iter()
            .map(|p| p.to_lowercase())
            .collect::<Vec<_>>(),
    )
    .bind(SEARCH_THREADS)
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    readable(state, context, ids).await
}

async fn threads_for(
    state: &AppState,
    context: &ExecutionContext,
    q: Option<&str>,
) -> AppResult<Value> {
    list_threads(state, context, thread_ids(state, context, q).await?).await
}

/// Listing rows for `ids`, newest first, from the thread list's batched summaries: a fixed
/// number of statements however many threads. Each row used to be cut from the thread's full
/// detail, built one thread after another with its live execution refresh, knowledge, guidance,
/// source changes and spend: about 30 s for 100 threads on Foundry, 2026-11-27, past the
/// callback limit. The detail stays with kind `thread`.
async fn list_threads(
    state: &AppState,
    context: &ExecutionContext,
    ids: Vec<Uuid>,
) -> AppResult<Value> {
    let ids = audience_visible(state, context, ids).await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let mut summaries =
        crate::workspace::summaries_in_tx(state, &mut tx, context.actor_id, &ids).await?;
    let work: std::collections::HashMap<Uuid, (String, String)> =
        sqlx::query_as::<_, (Uuid, String, String)>(
            "SELECT thread_id,state,progress FROM team_work WHERE thread_id=ANY($1) AND org_id=$2",
        )
        .bind(&ids)
        .bind(context.organization_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|(thread, state, progress)| (thread, (state, progress)))
        .collect();
    tx.commit().await?;
    crate::team_work::status::add_to_summaries(state, context.actor_id, &mut summaries).await;
    let mut visible = Vec::with_capacity(summaries.len());
    for mut summary in summaries {
        let Some(thread) = summary["id"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            continue;
        };
        // The team work's own state and progress, as the detail's `teamWork` carries them.
        let (work_state, progress) = match work.get(&thread) {
            Some((state, progress)) => (json!(state), Some(progress.clone())),
            None => (Value::Null, None),
        };
        summary["teamWork"]["state"] = work_state;
        if let Some(progress) = progress {
            summary["teamWork"]["progress"] = json!(progress);
        }
        let mut row = thread_summary(&summary);
        // Chief names each thread with its real link, never one it composes.
        row["studioUrl"] = json!(crate::team_work::actions::thread_link(state, thread));
        visible.push(row);
    }
    Ok(json!(visible))
}

/// The threads of `ids` the whole audience may read, as the thread's detail fails closed: every
/// recipient reads the thread, and every resource under it or forwarded into it that the actor
/// reads. A forwarded source that is not an ID hides the thread. Checked in one batch per
/// recipient.
pub(super) async fn audience_visible(
    state: &AppState,
    context: &ExecutionContext,
    ids: Vec<Uuid>,
) -> AppResult<Vec<Uuid>> {
    let org = context.organization_id;
    let mut named: std::collections::HashMap<Uuid, Vec<Uuid>> = std::collections::HashMap::new();
    for (thread, source) in sqlx::query_as::<_, (Uuid, Uuid)>("WITH RECURSIVE children AS (SELECT id,parent_id AS thread FROM resources WHERE parent_id=ANY($1) AND org_id=$2 UNION SELECT r.id,c.thread FROM resources r JOIN children c ON r.parent_id=c.id WHERE r.org_id=$2) SELECT thread,id FROM children")
        .bind(&ids).bind(org).fetch_all(&state.pool).await?
    {
        named.entry(thread).or_default().push(source);
    }
    let mut hidden = std::collections::HashSet::new();
    for (thread, source) in sqlx::query_as::<_, (Uuid, String)>("SELECT DISTINCT thread_id,provenance->>'sourceId' FROM workspace_messages WHERE thread_id=ANY($1) AND provenance->>'sourceId' IS NOT NULL")
        .bind(&ids).fetch_all(&state.pool).await?
    {
        match Uuid::parse_str(&source) {
            Ok(source) => named.entry(thread).or_default().push(source),
            Err(_) => {
                hidden.insert(thread);
            }
        }
    }
    let recipients: Vec<Uuid> = context
        .audience
        .iter()
        .copied()
        .filter(|recipient| *recipient != context.actor_id)
        .collect();
    if !recipients.is_empty() {
        let sources: Vec<Uuid> = named.values().flatten().copied().collect();
        let permitted = |actor: Uuid, resources: Vec<Uuid>| async move {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM authz_permitted_resources($1,$2,$3,'read') id",
            )
            .bind(org)
            .bind(actor)
            .bind(resources)
            .fetch_all(&state.pool)
            .await
            .map(|ids| ids.into_iter().collect::<std::collections::HashSet<Uuid>>())
        };
        let actor_reads = permitted(context.actor_id, sources.clone()).await?;
        let checked: Vec<Uuid> = ids
            .iter()
            .copied()
            .chain(actor_reads.iter().copied())
            .collect();
        for recipient in recipients {
            let reads = permitted(recipient, checked.clone()).await?;
            for thread in &ids {
                let under = named.get(thread).into_iter().flatten();
                if !reads.contains(thread)
                    || under
                        .filter(|source| actor_reads.contains(source))
                        .any(|source| !reads.contains(source))
                {
                    hidden.insert(*thread);
                }
            }
        }
    }
    Ok(ids.into_iter().filter(|id| !hidden.contains(id)).collect())
}

const UNLINKED_GITHUB_WARNING: &str = "Your personal GitHub account is not connected yet. Delivery can start, but opening a pull request on GitHub requires connecting your GitHub account in Settings -> Personal -> Source.";

/// Attaches the non-blocking GitHub connection warning only when authorization is known false.
fn apply_unlinked_github_warning(created: &mut Value, authorized: Option<bool>) {
    if authorized == Some(false)
        && let Some(obj) = created.as_object_mut()
    {
        obj.insert("mustConnectGitHub".into(), json!(true));
        obj.insert("warning".into(), json!(UNLINKED_GITHUB_WARNING));
    }
}

/// Non-blocking pre-flight warning when starting a thread on a GitHub-backed project
/// without a linked personal GitHub account. Uses only the local DB and authority links
/// cache (never the external GitHub API).
async fn add_unlinked_github_warning(
    state: &AppState,
    context: &ExecutionContext,
    project: Uuid,
    created: &mut Value,
) {
    let uses_github: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM project_repositories WHERE project_id=$1 AND org_id=$2)
         AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected)",
    )
    .bind(project)
    .bind(context.organization_id)
    .fetch_one(&state.pool)
    .await
    .unwrap_or(false);
    if !uses_github {
        return;
    }
    let app = crate::github::GitHubApp::current().await.ok();
    if let Ok(authorized) = crate::github::repositories::member_authorized(
        &state.pool,
        app.as_deref(),
        context.actor_id,
    )
    .await
    {
        apply_unlinked_github_warning(created, authorized);
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn a_search_escapes_like_wildcards() {
        let patterns = search_patterns(r"100%_done\now").unwrap();
        assert_eq!(patterns, vec![r"%100\%\_done\\now%"]);
        assert!(search_patterns("").unwrap().is_empty());
        assert!(search_patterns(&"x".repeat(201)).is_err());
    }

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
            "teamWork": {"attention": {"status": {"key": "closed", "label": "Dropped", "detail": "Dropped", "closed": {"note": "n"}}}},
        }));
        assert_eq!(
            closed["status"],
            json!({"key": "closed", "label": "Dropped", "detail": "Dropped"})
        );
        assert_eq!(
            closed["brief"].as_str().map(|b| b.chars().count()),
            Some(SUMMARY_PROGRESS_CHARS)
        );
    }

    #[test]
    fn thread_lifecycle_inputs_reject_unknown_fields() {
        let tid = Uuid::new_v4();
        let valid_close: CloseThreadInput = serde_json::from_value(json!({
            "threadId": tid,
            "operationId": "close-1",
            "reason": "finished",
            "note": "All done"
        }))
        .unwrap();
        assert_eq!(valid_close.thread_id, tid);
        assert_eq!(valid_close.reason, "finished");
        assert!(
            serde_json::from_value::<CloseThreadInput>(json!({
                "threadId": tid,
                "operationId": "close-1",
                "reason": "finished",
                "actorId": Uuid::new_v4()
            }))
            .is_err()
        );
        let valid_reopen: ReopenThreadInput = serde_json::from_value(json!({
            "threadId": tid,
            "operationId": "reopen-1",
            "reason": "Follow-up needed"
        }))
        .unwrap();
        assert_eq!(valid_reopen.thread_id, tid);
        assert!(
            serde_json::from_value::<ReopenThreadInput>(json!({
                "threadId": tid,
                "operationId": "reopen-1",
                "reason": "Follow-up needed",
                "orgId": Uuid::new_v4()
            }))
            .is_err()
        );
    }

    #[test]
    fn unlinked_github_warning_applies_only_when_unauthorized() {
        let mut unauthorized = json!({"id": "t1", "title": "Ship fix"});
        apply_unlinked_github_warning(&mut unauthorized, Some(false));
        assert_eq!(unauthorized["mustConnectGitHub"], json!(true));
        assert_eq!(unauthorized["warning"], json!(UNLINKED_GITHUB_WARNING));

        let mut authorized = json!({"id": "t2", "title": "Ship fix"});
        apply_unlinked_github_warning(&mut authorized, Some(true));
        assert!(authorized.get("mustConnectGitHub").is_none());
        assert!(authorized.get("warning").is_none());

        let mut unknown = json!({"id": "t3", "title": "Ship fix"});
        apply_unlinked_github_warning(&mut unknown, None);
        assert!(unknown.get("mustConnectGitHub").is_none());
        assert!(unknown.get("warning").is_none());
    }
}

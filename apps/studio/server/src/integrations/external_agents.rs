//! External agents act as a current human grant, through the owning workspace APIs.
//! This private adapter never accepts model-selected actor or organization claims.
use crate::{
    AppState,
    agent_access::{self, Grant},
    documents,
    error::{AppError, AppResult},
    workspace,
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new().route("/internal/agent-access/operations", post(operation))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    grant_id: Uuid,
    operation: String,
    arguments: Value,
}

async fn operation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Request>,
) -> AppResult<Json<Value>> {
    agent_access::service_auth(&state, &headers)?;
    if input.operation.len() > 64 {
        return Err(AppError::Invalid("Unsupported agent operation.".into()));
    }
    let guard = agent_access::operation_guard(&state, input.grant_id).await?;
    let grant = agent_access::active_grant(&state, input.grant_id).await?;
    let state = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        )),
        ..state
    };
    if !input.arguments.is_object() {
        return Err(AppError::Invalid(
            "Provide operation arguments as an object.".into(),
        ));
    }
    let result = execute(&state, &grant, &input.operation, &input.arguments).await;
    // Keep invocation provenance separate from shared document/message contents.
    // Neither a token nor arbitrary request text is written into the audit trail.
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'agent.operation',$4)")
        .bind(grant.org_id).bind(grant.actor_id).bind(grant.project_id)
        .bind(json!({"grantId":grant.id,"clientId":grant.client_id,"operation":input.operation,"operationId":input.arguments["operationId"].as_str().filter(|id| super::operations::validate_operation(id).is_ok()),"succeeded":result.is_ok()}))
        .execute(&state.pool).await?;
    guard.commit().await?;
    Ok(Json(result?))
}

fn id(args: &Value, key: &str) -> AppResult<Uuid> {
    workspace::payload_id(args, key)
}
fn text<'a>(args: &'a Value, key: &str) -> AppResult<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| AppError::Invalid(format!("Provide {key}.")))
}
fn operation_id(args: &Value) -> AppResult<&str> {
    let operation = text(args, "operationId")?;
    super::operations::validate_operation(operation)?;
    Ok(operation)
}

async fn scoped(state: &AppState, grant: &Grant, resource: Uuid) -> AppResult<()> {
    let matches: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources WHERE id=$1 AND org_id=$2 AND (project_id=$3 OR (id=$3 AND kind='project')))")
        .bind(resource).bind(grant.org_id).bind(grant.project_id).fetch_one(&state.pool).await?;
    if !matches {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check(grant.actor_id, grant.org_id, resource, "read")
        .await
}

async fn target(state: &AppState, grant: &Grant, args: &Value, key: &str) -> AppResult<Uuid> {
    let resource = id(args, key)?;
    scoped(state, grant, resource).await?;
    Ok(resource)
}

/// Check every resource reference the workspace command accepts, including secondary
/// contexts and parents. Human IDs and backend version IDs are checked by their owners.
async fn command_scope(state: &AppState, grant: &Grant, payload: &Value) -> AppResult<()> {
    if !payload.is_object() {
        return Err(AppError::Invalid(
            "Provide a command payload object.".into(),
        ));
    }
    for key in [
        "resourceId",
        "artifactId",
        "sourceId",
        "destinationId",
        "parentId",
        "childId",
        "projectId",
    ] {
        if payload.get(key).is_some_and(|v| !v.is_null()) {
            target(state, grant, payload, key).await?;
        }
    }
    if let Some(parents) = payload.get("parentThreadIds") {
        for parent in serde_json::from_value::<Vec<Uuid>>(parents.clone())
            .map_err(|_| AppError::Invalid("Provide parent thread IDs.".into()))?
        {
            scoped(state, grant, parent).await?;
        }
    }
    Ok(())
}

pub(crate) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        "decisions.request" => {
            let request = serde_json::from_value(args.clone())
                .map_err(|_| AppError::Invalid("Provide a supported decision proposal.".into()))?;
            super::external_decisions::request(
                state,
                grant,
                request,
                &super::external_decisions::WorkspaceDecisionOwner,
            )
            .await
        }
        "decisions.get" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase", deny_unknown_fields)]
            struct DecisionReference {
                decision_id: Uuid,
            }
            let request: DecisionReference = serde_json::from_value(args.clone())
                .map_err(|_| AppError::Invalid("Provide a decision ID.".into()))?;
            super::external_decisions::get_external(
                state,
                grant,
                request.decision_id,
                &super::external_decisions::WorkspaceDecisionOwner,
            )
            .await
        }
        "projects.list" => {
            let projects = state.authz.accessible_projects(grant.actor_id).await?;
            Ok(json!(
                projects
                    .into_iter()
                    .filter(|p| p["id"].as_str() == Some(&grant.project_id.to_string()))
                    .collect::<Vec<_>>()
            ))
        }
        "threads.list" => {
            workspace::list_threads(
                state,
                grant.actor_id,
                Some(grant.org_id),
                Some(grant.project_id),
            )
            .await
        }
        "threads.get" => {
            let thread = target(state, grant, args, "threadId").await?;
            workspace::project_thread(state, grant.actor_id, thread).await
        }
        "threads.create" => {
            let parents = args
                .get("parentThreadIds")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let parents: Vec<Uuid> = serde_json::from_value(parents)
                .map_err(|_| AppError::Invalid("Provide parent thread IDs.".into()))?;
            for parent in &parents {
                scoped(state, grant, *parent).await?;
            }
            workspace::create_thread_as(
                state,
                grant.actor_id,
                workspace::CreateThread {
                    org_id: grant.org_id,
                    project_id: Some(grant.project_id),
                    idea: text(args, "idea")?.into(),
                    thread_kind: args["threadKind"].as_str().unwrap_or("work").into(),
                    parent_thread_ids: parents,
                    operation_id: operation_id(args)?.into(),
                },
            )
            .await
        }
        "threads.command" => {
            let thread = target(state, grant, args, "threadId").await?;
            let payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));
            command_scope(state, grant, &payload).await?;
            let expected_version = args
                .get("expectedVersion")
                .filter(|v| !v.is_null())
                .map(|v| {
                    v.as_i64().ok_or_else(|| {
                        AppError::Invalid("Provide an integer expectedVersion.".into())
                    })
                })
                .transpose()?;
            workspace::execute_command(
                state,
                grant.actor_id,
                thread,
                workspace::Command {
                    operation_id: operation_id(args)?.into(),
                    expected_version,
                    action: text(args, "action")?.into(),
                    payload,
                },
            )
            .await
        }
        "documents.list" => list_documents(state, grant).await,
        "documents.get" => {
            let document = target(state, grant, args, "documentId").await?;
            documents::project(state, grant.actor_id, document).await
        }
        "documents.edit" => {
            let document = target(state, grant, args, "documentId").await?;
            let sequence = args["expectedSequence"].as_i64().ok_or_else(|| {
                AppError::Invalid("Read the document and provide its expectedSequence.".into())
            })?;
            documents::apply_text_edit_operation(
                state,
                grant.actor_id,
                document,
                sequence,
                text(args, "find")?,
                text(args, "replacement")?,
                operation_id(args)?,
            )
            .await
        }
        "documents.checkpoints" => {
            let document = target(state, grant, args, "documentId").await?;
            documents::list_revisions(state, grant.actor_id, document).await
        }
        "documents.checkpoint" => {
            let document = target(state, grant, args, "documentId").await?;
            if args.get("checkpointId").is_some() {
                documents::get_revision(state, grant.actor_id, document, id(args, "checkpointId")?)
                    .await
            } else {
                checkpoint(state, grant, document, operation_id(args)?).await
            }
        }
        "conversations.get" => {
            let conversation = target(state, grant, args, "conversationId").await?;
            super::conversations::history_as(state, grant.actor_id, conversation).await
        }
        "conversations.create" => {
            let thread = if args.get("threadId").is_some() {
                Some(target(state, grant, args, "threadId").await?)
            } else {
                None
            };
            let conversation = super::conversations::ensure(
                state,
                grant.actor_id,
                grant.org_id,
                thread,
                Some(grant.project_id),
                operation_id(args)?,
            )
            .await?;
            scoped(state, grant, conversation).await?;
            super::conversations::history_as(state, grant.actor_id, conversation).await
        }
        "conversations.message" => {
            let conversation = target(state, grant, args, "conversationId").await?;
            super::conversations::send(
                state,
                grant.actor_id,
                conversation,
                operation_id(args)?,
                text(args, "text")?,
            )
            .await
        }
        _ => Err(AppError::Invalid("Unsupported agent operation.".into())),
    }
}

async fn list_documents(state: &AppState, grant: &Grant) -> AppResult<Value> {
    let rows = sqlx::query("SELECT r.id FROM resources r JOIN documents d ON d.document_id=r.id WHERE r.org_id=$1 AND r.project_id=$2 AND authz_permission_valid(r.org_id,$3,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT 500")
        .bind(grant.org_id).bind(grant.project_id).bind(grant.actor_id).fetch_all(&state.pool).await?;
    let mut items = Vec::new();
    for row in rows {
        match documents::project(state, grant.actor_id, row.get("id")).await {
            Ok(document) => items.push(document),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(json!(items))
}

async fn checkpoint(
    state: &AppState,
    grant: &Grant,
    document: Uuid,
    operation: &str,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, grant.actor_id, grant.org_id, document, "review")
        .await?;
    if let Some(result) = workspace::claim_operation(
        &mut tx,
        grant.org_id,
        grant.actor_id,
        operation,
        "document_checkpoint",
        &json!({"documentId":document}),
    )
    .await?
    {
        tx.commit().await?;
        return Ok(result);
    }
    let checkpoint =
        documents::checkpoint_in_transaction(&mut tx, document, grant.actor_id).await?;
    let result = json!({"id":checkpoint,"documentId":document});
    workspace::finish_operation(&mut tx, grant.org_id, grant.actor_id, operation, &result).await?;
    tx.commit().await?;
    Ok(result)
}

#[cfg(test)]
mod smoke;

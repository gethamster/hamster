use super::*;
use axum::extract::{Path, State};
use serde::Deserialize;
use sqlx::{Postgres, Row, Transaction};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Command {
    pub operation_id: String,
    pub expected_version: Option<i64>,
    pub action: String,
    #[serde(default)]
    pub payload: Value,
}

pub(crate) async fn command(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Command>,
) -> Result<Json<Value>, CommandFailure> {
    let origin = CommandOrigin::BrowserHuman;
    // A message or forward's own request, to recognise its message if an earlier request stored it.
    let message = is_message(&input.action).then(|| {
        (
            command_kind(&input.action),
            command_request(id, &input, origin),
            input.operation_id.clone(),
        )
    });
    let (result, message_committed) =
        execute_tracked(&state, user.user_id, id, input, origin).await;
    let error = match result {
        Ok(view) => return Ok(Json(view)),
        Err(error) => error,
    };
    let stored = match message {
        Some(_) if message_committed => true,
        Some((kind, request, operation)) => {
            match message_stored(&state, user.user_id, id, &operation, &kind, &request).await {
                Ok(stored) => stored,
                Err(lookup) => {
                    tracing::warn!(operation = %operation, %lookup, "could not read whether a thread message is stored");
                    false
                }
            }
        }
        None => false,
    };
    Err(CommandFailure { error, stored })
}

/// A browser command's error answer. When the request's message or forward is in the
/// thread, its body also carries `"stored": true`, so the sender's browser never guesses
/// from the status whether the server kept its message.
pub(crate) struct CommandFailure {
    pub(crate) error: AppError,
    stored: bool,
}
impl axum::response::IntoResponse for CommandFailure {
    fn into_response(self) -> axum::response::Response {
        let (status, mut body) = self.error.answer();
        if self.stored {
            body["stored"] = json!(true);
            // The sender's page sends the same message again until the workspace takes it.
            if crate::team_work::workspace::is_starting(&self.error) {
                body["code"] = json!("workspace_starting");
            }
        }
        (status, Json(body)).into_response()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandOrigin {
    Agent,
    BrowserHuman,
}

pub async fn execute(state: &AppState, actor: Uuid, id: Uuid, input: Command) -> AppResult<Value> {
    execute_agent(state, actor, id, input).await
}
pub(crate) async fn execute_agent(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    input: Command,
) -> AppResult<Value> {
    execute_as(state, actor, id, input, CommandOrigin::Agent).await
}
/// The member's own command, exactly as Studio's composer sends it, from a card in their
/// agent host. `state` must carry the member's unscoped policy (`crate::member_state`): a
/// grant-scoped one is refused, as a browser human's dispatch is.
pub(crate) async fn execute_member(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    input: Command,
) -> AppResult<Value> {
    execute_as(state, actor, id, input, CommandOrigin::BrowserHuman).await
}
/// Retired Build requests may only read an already completed operation.
/// This read-only check must precede both command reservation and upstream I/O.
pub(crate) async fn require_recorded_build(
    db: impl sqlx::PgExecutor<'_>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
) -> AppResult<()> {
    let recorded = sqlx::query("SELECT result FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND kind='external:build' AND request->>'threadId'=$4")
        .bind(org).bind(actor).bind(operation).bind(thread.to_string()).fetch_optional(db).await?;
    let Some(recorded) = recorded else {
        return Err(AppError::Invalid(
            "Start delivery from an accepted scope.".into(),
        ));
    };
    if recorded.get::<Option<Value>, _>("result").is_none() {
        return Err(AppError::Conflict(
            "This work submission is awaiting reconciliation. Inspect the recorded work.".into(),
        ));
    }
    Ok(())
}

async fn execute_as(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    input: Command,
    origin: CommandOrigin,
) -> AppResult<Value> {
    execute_tracked(state, actor, id, input, origin).await.0
}

/// The kind a command's operation is claimed under.
fn command_kind(action: &str) -> String {
    if is_external(action) {
        format!("external:{action}")
    } else {
        action.into()
    }
}

/// The commands that store a thread message.
fn is_message(action: &str) -> bool {
    matches!(action, "message" | "forward_message")
}

/// The request a command's operation is claimed with; its hash is the operation's content.
fn command_request(id: Uuid, input: &Command, origin: CommandOrigin) -> Value {
    let mut request = json!({"threadId":id,"action":input.action,"payload":input.payload,"expectedVersion":input.expected_version});
    if input.action == "answer_question" {
        request["answerOrigin"] = json!(if origin == CommandOrigin::BrowserHuman {
            "browser_human"
        } else {
            "agent"
        });
    }
    request
}

/// Whether a command records where it came from: a comment, or a local session's join.
fn sourced(action: &str) -> bool {
    matches!(action, "comment" | "join")
}

/// The caller cannot claim a human origin. Only Studio knows which connection, if any,
/// issued an agent command. Native agents have no connection.
pub(crate) fn from_agent(action: &str, payload: &mut Value, connection: Option<Uuid>) {
    if !sourced(action) {
        return;
    }
    if let Some(fields) = payload.as_object_mut() {
        fields.remove("via");
        fields.remove("forAgent");
        fields.remove("chatProven");
        fields.remove("connection");
        if let Some(id) = connection {
            fields.insert("connection".into(), json!(id));
        }
    }
}

/// A person's own command from Studio: a comment is marked as written by hand there
/// (`thread_conversation::VIA_STUDIO`), and nothing claims a connection.
fn by_hand(mut input: Command) -> Command {
    if !sourced(&input.action) {
        return input;
    }
    if let Some(fields) = input.payload.as_object_mut() {
        fields.remove("connection");
        fields.remove("forAgent");
        fields.remove("chatProven");
        fields.remove("via");
        if input.action == "comment" {
            fields.insert("via".into(), json!(crate::thread_conversation::VIA_STUDIO));
        }
    }
    input
}

/// The command's result, and whether this request committed its message.
async fn execute_tracked(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    input: Command,
    origin: CommandOrigin,
) -> (AppResult<Value>, bool) {
    let input = if origin == CommandOrigin::BrowserHuman {
        by_hand(input)
    } else {
        input
    };
    let mut message_committed = false;
    let result = async {
        if (origin == CommandOrigin::Agent || state.authz.external_grant_id().is_some())
            && protected_human_action(&input.action)
        {
            if input.action == "steer_comment" {
                return Err(AppError::Forbidden);
            }
            return Err(AppError::Invalid(
                "Request an authenticated Studio review or acceptance decision for this exact version."
                    .into(),
            ));
        }
        let action = permission(&input.action)?;
        let steering = if input.action == "steer_comment"
            || (input.action == "comment" && by_person(&input.payload)) {
            crate::team_work::comments::prepare(state, id).await?
        } else {
            None
        };
        let mut tx = state.pool.begin().await?;
        let org: Uuid =
            sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='thread'")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(AppError::NotFound)?;
        state
            .authz
            .check_in_tx(&mut tx, actor, org, id, action)
            .await
            .map_err(|error| match error {
                AppError::Forbidden if input.action == "message" => AppError::ThreadMessagePermission {
                    permission: Some("comment"),
                    message_committed: false,
                },
                error => error,
            })?;
        if input.action == "answer_question" && origin == CommandOrigin::Agent {
            state
                .authz
                .check_in_tx(&mut tx, actor, org, id, "execute")
                .await?;
        }
        let resource = sqlx::query(
            "SELECT org_id,version FROM resources WHERE id=$1 AND kind='thread' FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
        let request = command_request(id, &input, origin);
        let kind = command_kind(&input.action);
        if input.action == "build" {
            require_recorded_build(&mut *tx, org, actor, id, &input.operation_id).await?;
        }
        let receipt =
            claim_operation(&mut tx, org, actor, &input.operation_id, &kind, &request).await?;
        let replaying = receipt
            .as_ref()
            .is_some_and(|value| value["__pending"] == true);
        if receipt.is_some() && !replaying {
            tx.commit().await?;
            message_committed = is_message(&input.action);
            return project_thread(state, actor, id).await;
        }
        if !replaying
            && input
                .expected_version
                .is_some_and(|v| v != resource.get::<i64, _>("version"))
        {
            return Err(AppError::Conflict(
                "This thread changed. Refresh it before applying your change.".into(),
            ));
        }
        if is_external(&input.action) {
            // Reserve before I/O. Service reconciliation retains this operation identity.
            let dispatched_payload = if input.action == "forward_message" {
                forward_payload(
                    state,
                    &mut tx,
                    actor,
                    org,
                    id,
                    &input.payload,
                    &input.operation_id,
                )
                .await?
            } else {
                let mut payload = input.payload.clone();
                if let Some(object) = payload.as_object_mut() {
                    object.remove("provenance");
                }
                payload
            };
            if is_message(&input.action) {
                let message = Command {
                    action: "message".into(),
                    operation_id: input.operation_id.clone(),
                    expected_version: input.expected_version,
                    payload: dispatched_payload.clone(),
                };
                store_message(state, &mut tx, actor, org, id, &message).await?;
            }
            if input.action == "answer_question" {
                validate_answer(&mut tx, actor, id, &input.payload).await?;
            }
            if input.action == "release" || input.action == "accept" {
                super::reviews::validate_release_reviews(&mut tx, id).await?;
            }
            audit(
                &mut tx,
                org,
                actor,
                id,
                &input.action,
                json!({"operationId":input.operation_id,"state":"pending","resourceId":input.payload.get("resourceId")}),
            )
            .await?;
            tx.commit().await?;
            message_committed = is_message(&input.action);
            // Preserve the pre-dispatch `read` gate that `project_thread` enforced without
            // running a full 15+-query projection before `dispatch` (which only reads `id`).
            state.authz.check(actor, org, id, "read").await?;
            let thread = json!({"id": id});
            let dispatched_action = if input.action == "forward_message" {
                "message"
            } else {
                input.action.as_str()
            };
            let dispatched = if origin == CommandOrigin::BrowserHuman {
                crate::integrations::dispatch_human(
                    state,
                    actor,
                    &thread,
                    dispatched_action,
                    &dispatched_payload,
                    &input.operation_id,
                )
                .await
            } else {
                crate::integrations::delivery::dispatch(
                    state,
                    actor,
                    &thread,
                    dispatched_action,
                    &dispatched_payload,
                    &input.operation_id,
                )
                .await
            };
            let patch = match dispatched {
                Ok(patch) => patch,
                Err(error) => {
                    if dispatched_action == "message" {
                        mark_undelivered(state, org, actor, &input.operation_id).await;
                    }
                    return Err(error);
                }
            };
            projection::record_backend_state(state, org, id, &patch).await?;
            let mut tx = state.pool.begin().await?;
            finish_operation(&mut tx, org, actor, &input.operation_id, &patch).await?;
            audit(
                &mut tx,
                org,
                actor,
                id,
                &input.action,
                json!({"operationId":input.operation_id,"state":"confirmed","resourceId":input.payload.get("resourceId")}),
            )
            .await?;
            tx.commit().await?;
            return project_thread(state, actor, id).await;
        }
        match input.action.as_str() {
            "comment" => comment(state, &mut tx, actor, org, id, &input, steering).await?,
            "steer_comment" => crate::team_work::comments::steer(
                state, &mut tx, steering, id, actor, payload_id(&input.payload, "entryId")?,
                crate::team_work::comments::Source::ApprovedAgent,
            ).await?,
            _ => mutate(state, &mut tx, actor, org, id, &input).await?,
        }
        if !matches!(input.action.as_str(), "pin" | "unpin") {
            if moves_thread(state, &mut tx, org, id, &input).await? {
                sqlx::query("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            audit(
                &mut tx,
                org,
                actor,
                id,
                &input.action,
                json!({"operationId":input.operation_id,"artifactId":input.payload.get("artifactId"),"resourceId":input.payload.get("resourceId")}),
            )
            .await?;
        }
        finish_operation(&mut tx, org, actor, &input.operation_id, &json!({"id":id})).await?;
        tx.commit().await?;
        if matches!(
            input.action.as_str(),
            "close"
                | "reopen"
                | "metadata"
                | "finish"
                | "join"
                | "stop"
                | "answer_question"
                | "accept"
        ) {
            crate::chat::unfurl::mark_dirty(&state.pool, "thread", id).await;
        }
        if input.action == "accept_knowledge"
            && let Some(file_id) = input
                .payload
                .get("fileId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
        {
            crate::chat::unfurl::mark_dirty(&state.pool, "knowledge", file_id).await;
        }
        project_thread(state, actor, id).await
    }
    .await;
    (
        result.map_err(|error| committed_message_error(error, message_committed)),
        message_committed,
    )
}

/// True when the thread holds this request's message: an earlier request claimed the same
/// operation ID with the same content and stored it.
async fn message_stored(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    kind: &str,
    request: &Value,
) -> AppResult<bool> {
    let hash = super::request_hash(request)?;
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_messages m JOIN resources r ON r.id=m.thread_id JOIN commands c ON c.org_id=r.org_id AND c.actor_id=m.author_id AND c.operation_id=m.operation_id WHERE m.thread_id=$1 AND m.author_id=$2 AND m.operation_id=$3 AND c.kind=$4 AND c.payload_hash=$5)")
        .bind(thread).bind(actor).bind(operation).bind(kind).bind(hash).fetch_one(&state.pool).await?)
}

// Only the command owner's successful commit (or completed message receipt) sets
// this fact; later projection failures and best-effort delivery markers cannot erase it.
fn committed_message_error(error: AppError, message_committed: bool) -> AppError {
    match error {
        AppError::Forbidden if message_committed => AppError::ThreadMessagePermission {
            permission: None,
            message_committed: true,
        },
        AppError::ThreadMessagePermission { permission, .. } if message_committed => {
            AppError::ThreadMessagePermission {
                permission,
                message_committed: true,
            }
        }
        error => error,
    }
}

fn permission(action: &str) -> AppResult<&'static str> {
    Ok(match action {
        "message" | "forward_message" | "add_link" | "remove_link" | "answer_question"
        | "comment" => "comment",
        // Joining adds no authority: it lists the reader and records their local session.
        "pin" | "unpin" | "request_review" | "review" | "withdraw_review" | "join" => "read",
        // Marking a record thread finished is a word on the thread, like a comment.
        "finish" => "comment",
        // Close and Reopen also need the thread's owner or a project admin (`lifecycle.rs`).
        "close" | "reopen" => "comment",
        "follow" => "edit",
        "metadata" | "create_artifact" | "create_discussion" | "assign_question"
        | "propose_knowledge" => "edit",
        "add_participant" | "remove_participant" | "release_policy" => "manage_access",
        "accept" | "accept_knowledge" => "approve",
        "steer_comment" | "build" | "feedback" | "stop" | "retry" | "finding"
        | "resolve_finding" => "execute",
        "release" => "release",
        _ => return Err(AppError::Invalid("This command is not supported.".into())),
    })
}
/// Whether a command moves the thread's version and time, which every reader of the thread
/// sees. A discussion opened under a document or a discussion that some of them can't read
/// doesn't: they would learn that something happened there.
async fn moves_thread(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    thread: Uuid,
    c: &Command,
) -> AppResult<bool> {
    if c.action != "create_discussion" || c.payload.get("parentId").is_none_or(Value::is_null) {
        return Ok(true);
    }
    let parent = payload_id(&c.payload, "parentId")?;
    if parent == thread {
        return Ok(true);
    }
    state
        .authz
        .audience_is_subset_in_tx(tx, org, parent, thread)
        .await
}
fn is_external(action: &str) -> bool {
    matches!(
        action,
        "message"
            | "forward_message"
            | "build"
            | "feedback"
            | "stop"
            | "accept"
            | "release"
            | "retry"
            | "answer_question"
            | "finding"
            | "resolve_finding"
    )
}
/// The command state of a thread message that is stored in the thread but that Chief
/// did not receive. Its result stays empty, so the same operation ID resends it.
pub(super) const UNDELIVERED: &str = "undelivered";

/// Records that the agent did not receive a stored thread message (for example, the
/// project workspace was starting or being replaced). The thread then shows the message
/// as not delivered, with a retry, instead of as an ordinary sent message. A failure to
/// record this is logged; the caller still returns the delivery error.
async fn mark_undelivered(state: &AppState, org: Uuid, actor: Uuid, operation: &str) {
    let marked = sqlx::query("UPDATE commands SET state=$4 WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND result IS NULL")
        .bind(org)
        .bind(actor)
        .bind(operation)
        .bind(UNDELIVERED)
        .execute(&state.pool)
        .await;
    if let Err(error) = marked {
        tracing::warn!(%org, %actor, operation, %error, "could not record an undelivered thread message");
    }
}
fn text<'a>(p: &'a Value, key: &str, max: usize) -> AppResult<&'a str> {
    let value = p[key]
        .as_str()
        .ok_or_else(|| AppError::Invalid(format!("Provide {key}.")))?;
    validate_text(
        value,
        max,
        &format!("Provide {key} of up to {max} characters."),
    )?;
    Ok(value.trim())
}
async fn mutate(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    c: &Command,
) -> AppResult<()> {
    let p = &c.payload;
    match c.action.as_str() {
        "accept_knowledge" => {
            crate::knowledge_files::acceptance::accept(
                state,
                tx,
                actor,
                org,
                id,
                &c.operation_id,
                p,
            )
            .await?;
        }
        "propose_knowledge" => {
            crate::knowledge_files::acceptance::propose(state, tx, actor, org, id, p).await?;
        }
        "assign_question" => {
            let question = payload_id(p, "questionId")?;
            let assignee = payload_id(p, "assigneeId")?;
            state
                .authz
                .check_in_tx(tx, assignee, org, id, "read")
                .await?;
            state
                .authz
                .check_in_tx(tx, assignee, org, id, "comment")
                .await?;
            let changed=sqlx::query("UPDATE workspace_questions SET assignee_id=$3 WHERE id=$1 AND thread_id=$2 AND status='open'").bind(question).bind(id).bind(assignee).execute(&mut **tx).await?.rows_affected();
            if changed != 1 {
                return Err(AppError::Conflict(
                    "This question is unavailable or already answered.".into(),
                ));
            }
        }
        "create_discussion" => {
            let title = text(p, "title", 120)?;
            let handoff = p["handoff"].as_str().unwrap_or("");
            if handoff.len() > 20000 {
                return Err(AppError::Invalid(
                    "The discussion handoff is too long.".into(),
                ));
            }
            let parent = p
                .get("parentId")
                .filter(|v| !v.is_null())
                .map(|_| payload_id(p, "parentId"))
                .transpose()?
                .unwrap_or(id);
            if parent != id {
                let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2) OR EXISTS(SELECT 1 FROM workspace_discussions WHERE thread_id=$1 AND id=$2)").bind(id).bind(parent).fetch_one(&mut **tx).await?;
                if !exists {
                    return Err(AppError::NotFound);
                }
                state
                    .authz
                    .check_in_tx(tx, actor, org, parent, "comment")
                    .await?;
            }
            let discussion = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,org_id,project_id,$2,'conversation',$3 FROM resources WHERE id=$2 AND org_id=$4").bind(discussion).bind(parent).bind(actor).bind(org).execute(&mut **tx).await?;
            sqlx::query(
                "INSERT INTO workspace_discussions(id,thread_id,title,handoff) VALUES($1,$2,$3,$4)",
            )
            .bind(discussion)
            .bind(id)
            .bind(title)
            .bind(handoff)
            .execute(&mut **tx)
            .await?;
        }
        "pin" | "unpin" => {
            let resource = p
                .get("resourceId")
                .map(|_| payload_id(p, "resourceId"))
                .transpose()?
                .unwrap_or(id);
            if resource != id {
                let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2) OR EXISTS(SELECT 1 FROM workspace_discussions WHERE thread_id=$1 AND id=$2)").bind(id).bind(resource).fetch_one(&mut **tx).await?;
                if !exists {
                    return Err(AppError::NotFound);
                }
                state
                    .authz
                    .check_in_tx(tx, actor, org, resource, "read")
                    .await?;
            }
            if c.action == "pin" {
                sqlx::query("INSERT INTO workspace_pins(user_id,resource_id,thread_id) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(actor).bind(resource).bind(id).execute(&mut **tx).await?;
            } else {
                sqlx::query("DELETE FROM workspace_pins WHERE user_id=$1 AND resource_id=$2")
                    .bind(actor)
                    .bind(resource)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        "metadata" => {
            if p.get("projectId").is_some() {
                let project = payload_id(p, "projectId")?;
                state
                    .authz
                    .require_delegation_in_tx(
                        tx,
                        actor,
                        org,
                        id,
                        &[
                            "read".into(),
                            "comment".into(),
                            "edit".into(),
                            "execute".into(),
                        ],
                    )
                    .await?;
                state
                    .authz
                    .check_in_tx(tx, actor, org, project, "read")
                    .await?;
                state
                    .authz
                    .check_in_tx(tx, actor, org, project, "create")
                    .await?;
                let matches: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)",
                )
                .bind(project)
                .bind(org)
                .fetch_one(&mut **tx)
                .await?;
                if !matches {
                    return Err(AppError::NotFound);
                }
                let existing: Option<Uuid> =
                    sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
                        .bind(id)
                        .fetch_one(&mut **tx)
                        .await?;
                if existing != Some(project) {
                    let active:bool=sqlx::query_scalar("WITH RECURSIVE tree AS (SELECT id FROM resources WHERE id=$1 UNION ALL SELECT r.id FROM resources r JOIN tree t ON r.parent_id=t.id WHERE r.org_id=$2) SELECT EXISTS(SELECT 1 FROM backend_runs WHERE thread_id=$1) OR EXISTS(SELECT 1 FROM agent_conversations c JOIN tree t ON t.id=c.id)").bind(id).bind(org).fetch_one(&mut **tx).await?;
                    if active {
                        return Err(AppError::Conflict("This thread already has backend work bound to its project. Create a new thread to use another project.".into()));
                    }
                    sqlx::query("WITH RECURSIVE tree AS (SELECT id FROM resources WHERE id=$1 UNION ALL SELECT r.id FROM resources r JOIN tree t ON r.parent_id=t.id WHERE r.org_id=$2) UPDATE resources SET project_id=$3 WHERE id IN(SELECT id FROM tree)").bind(id).bind(org).bind(project).execute(&mut **tx).await?;
                    sqlx::query("UPDATE resources SET parent_id=$2 WHERE id=$1")
                        .bind(id)
                        .bind(project)
                        .execute(&mut **tx)
                        .await?;
                    crate::authz::Authorization::bump_in_tx(
                        tx,
                        org,
                        actor,
                        id,
                        "project.assign",
                        json!({"projectId":project}),
                    )
                    .await?;
                }
            }
            if let Some(title) = p.get("title") {
                let title = title
                    .as_str()
                    .ok_or_else(|| AppError::Invalid("Provide a title.".into()))?;
                validate_text(title, 120, "Provide a title up to 120 characters.")?;
                sqlx::query("UPDATE workspace_threads SET title=$2 WHERE id=$1")
                    .bind(id)
                    .bind(title.trim())
                    .execute(&mut **tx)
                    .await?;
            }
            if p.get("brief").is_some() {
                return Err(AppError::Invalid(
                    "The brief is fixed at creation; agents author documents as OKF files.".into(),
                ));
            }
        }
        "join" => super::join::join_in_tx(tx, org, actor, id, &c.operation_id, p).await?,
        "finish" => {
            super::join::finish_in_tx(tx, org, actor, id, &c.operation_id, p["reason"].as_str())
                .await?
        }
        "close" => {
            super::lifecycle::close_in_tx(state, tx, org, actor, id, &c.operation_id, p).await?
        }
        "reopen" => {
            super::lifecycle::reopen_in_tx(state, tx, org, actor, id, &c.operation_id, p).await?
        }
        "follow" => super::lifecycle::follow_in_tx(state, tx, org, actor, id, p).await?,
        "add_participant" => {
            let target = payload_id(p, "userId")?;
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.user_id=$2 AND m.active AND u.active)").bind(org).bind(target).fetch_one(&mut **tx).await?;
            if !exists {
                return Err(AppError::Invalid(
                    "Invite this person to the organization first.".into(),
                ));
            }
            let role = p["role"].as_str().unwrap_or("member");
            if !["member", "reviewer"].contains(&role) {
                return Err(AppError::Invalid(
                    "Select a member or reviewer role.".into(),
                ));
            }
            // Replacing a participant role must revoke the former role's grants.
            state
                .authz
                .grant_participant(tx, org, id, actor, target, true)
                .await?;
            state
                .authz
                .grant_participant(tx, org, id, actor, target, false)
                .await?;
            // A member and a reviewer both hold the Contributor role on the thread, which
            // includes review and approve; `role` records how the thread lists them.
            sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,$3) ON CONFLICT(thread_id,user_id) DO UPDATE SET role=CASE WHEN workspace_thread_members.role='owner' THEN 'owner' ELSE excluded.role END").bind(id).bind(target).bind(role).execute(&mut **tx).await?;
            participant_entry(
                tx,
                org,
                id,
                actor,
                target,
                "participant_added",
                &c.operation_id,
                json!({"role": role}),
            )
            .await?;
            crate::thread_conversation::subscribe(
                tx,
                org,
                id,
                &[target],
                crate::thread_conversation::Reason::Added,
            )
            .await?;
        }
        "remove_participant" => {
            let target = payload_id(p, "userId")?;
            let role: Option<String> = sqlx::query_scalar(
                "SELECT role FROM workspace_thread_members WHERE thread_id=$1 AND user_id=$2",
            )
            .bind(id)
            .bind(target)
            .fetch_optional(&mut **tx)
            .await?;
            if role.as_deref() == Some("owner") {
                return Err(AppError::Invalid(
                    "The thread owner cannot be removed.".into(),
                ));
            }
            state
                .authz
                .grant_participant(tx, org, id, actor, target, true)
                .await?;
            sqlx::query("DELETE FROM workspace_thread_members WHERE thread_id=$1 AND user_id=$2")
                .bind(id)
                .bind(target)
                .execute(&mut **tx)
                .await?;
            participant_entry(
                tx,
                org,
                id,
                actor,
                target,
                "participant_removed",
                &c.operation_id,
                json!({}),
            )
            .await?;
            // Removal is a record, not access control: it ends their following the thread.
            crate::thread_conversation::unsubscribe(tx, org, id, target, "removed").await?;
        }
        "add_link" => {
            let label = text(p, "label", 120)?;
            let url = text(p, "url", 2000)?;
            let parsed = url::Url::parse(url)
                .map_err(|_| AppError::Invalid("Add a valid HTTP or HTTPS link.".into()))?;
            if !["http", "https"].contains(&parsed.scheme())
                || !parsed.username().is_empty()
                || parsed.password().is_some()
            {
                return Err(AppError::Invalid("Add a valid HTTP or HTTPS link.".into()));
            }
            sqlx::query("INSERT INTO workspace_links(id,thread_id,label,url) VALUES($1,$2,$3,$4)")
                .bind(Uuid::new_v4())
                .bind(id)
                .bind(label)
                .bind(url)
                .execute(&mut **tx)
                .await?;
        }
        "remove_link" => {
            sqlx::query("DELETE FROM workspace_links WHERE id=$1 AND thread_id=$2")
                .bind(payload_id(p, "id")?)
                .bind(id)
                .execute(&mut **tx)
                .await?;
        }
        "create_artifact" | "link_artifact" => {
            // Artifacts are agent-authored OKF files; Studio only binds an exact file.
            if p.get("body").is_some() || p.get("document").is_some() {
                return Err(AppError::Invalid(
                    "Documents are authored as OKF files by agents; link a published file ID."
                        .into(),
                ));
            }
            let kind = p["kind"].as_str().unwrap_or("document");
            let file = payload_id(p, "fileId")?;
            crate::knowledge_files::artifacts::link_in_transaction(
                state, tx, actor, org, id, file, kind,
            )
            .await?;
        }
        "request_review" => {
            let document = artifact(state, tx, actor, org, id, p, "edit").await?;
            let reviewer = payload_id(p, "reviewerId")?;
            state
                .authz
                .check_in_tx(tx, reviewer, org, document, "approve")
                .await?;
            let before: i64 =
                sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 FOR UPDATE")
                    .bind(document)
                    .fetch_one(&mut **tx)
                    .await?;
            if p["version"]
                .as_i64()
                .is_some_and(|version| version != before)
            {
                return Err(AppError::Conflict(
                    "The document changed. Refresh it before requesting review.".into(),
                ));
            }
            let checkpoint =
                crate::knowledge_files::artifacts::checkpoint_in_transaction(tx, document).await?;
            let version: i64 =
                sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 FOR UPDATE")
                    .bind(document)
                    .fetch_one(&mut **tx)
                    .await?;
            let existing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_reviews WHERE document_id=$1 AND document_version=$2 AND reviewer_id=$3 AND status<>'cancelled')").bind(document).bind(version).bind(reviewer).fetch_one(&mut **tx).await?;
            if existing {
                return Err(AppError::Conflict(
                    "This person already has a review for this document version.".into(),
                ));
            }
            sqlx::query("INSERT INTO workspace_reviews(id,thread_id,document_id,checkpoint_id,document_version,reviewer_id,requested_by) VALUES($1,$2,$3,$4,$5,$6,$7)").bind(Uuid::new_v4()).bind(id).bind(document).bind(checkpoint).bind(version).bind(reviewer).bind(actor).execute(&mut **tx).await?;
        }
        "review" | "withdraw_review" => {
            super::reviews::review(state, tx, actor, org, id, &c.action, &c.payload).await?
        }
        "release_policy" => {
            let mode = text(p, "mode", 10)?;
            if !["auto", "hold", "manual"].contains(&mode) {
                return Err(AppError::Invalid("Select auto, hold, or manual.".into()));
            }
            state
                .authz
                .check_in_tx(tx, actor, org, id, "release")
                .await?;
            sqlx::query("UPDATE workspace_threads SET release_policy=$2 WHERE id=$1")
                .bind(id)
                .bind(mode)
                .execute(&mut **tx)
                .await?;
        }
        _ => return Err(AppError::Invalid("Unsupported local command.".into())),
    }
    Ok(())
}

pub(super) async fn artifact(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    p: &Value,
    action: &str,
) -> AppResult<Uuid> {
    let id = payload_id(p, "artifactId")?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2)",
    )
    .bind(thread)
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    state.authz.check_in_tx(tx, actor, org, id, action).await?;
    Ok(id)
}
/// The operation key a thread comment is recorded under, so a caller can read it back.
pub(crate) fn comment_operation(actor: Uuid, operation: &str) -> String {
    format!("thread-comment:{actor}:{operation}")
}

/// Parses optional explicit `recipientIds` from a comment payload.
fn comment_recipients(p: &Value) -> AppResult<Vec<Uuid>> {
    let Some(value) = p.get("recipientIds").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let list = value
        .as_array()
        .ok_or_else(|| AppError::Invalid("recipientIds must be a list of member ids.".into()))?;
    if list.len() > crate::team_messages::MAX_RECIPIENTS {
        return Err(AppError::Invalid(format!(
            "Target at most {} members on one comment.",
            crate::team_messages::MAX_RECIPIENTS
        )));
    }
    let mut ids = Vec::with_capacity(list.len());
    for item in list {
        let id = item
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or_else(|| {
                AppError::Invalid("Each recipientId must be a valid member id.".into())
            })?;
        ids.push(id);
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Normalizes a member's display name for `@mention` matching (trimmed, collapsed whitespace).
fn normalized_name(name: &str) -> String {
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extracts member IDs explicitly `@mentioned` in `text` by matching active org member names.
///
/// Mirrors the Studio web mention matcher (`mentions.mjs`): `@` must appear at the start of text
/// or after whitespace (so emails like `sam@example.com` do not match), names match longest-first
/// case-insensitively, and a match must end at a non-word boundary.
pub(crate) fn parse_mentions(text: &str, members: &[(Uuid, String)]) -> Vec<Uuid> {
    let mut candidates: Vec<(Uuid, String)> = members
        .iter()
        .filter_map(|(id, name)| {
            let norm = normalized_name(name).to_lowercase();
            (!norm.is_empty()).then_some((*id, norm))
        })
        .collect();
    if candidates.is_empty() || !text.contains('@') {
        return Vec::new();
    }
    // Longest name first so `@Sam Lee` wins over `@Sam`.
    candidates.sort_by(|a, b| {
        b.1.chars()
            .count()
            .cmp(&a.1.chars().count())
            .then_with(|| a.0.cmp(&b.0))
    });
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().flat_map(|c| c.to_lowercase()).collect();
    // Map char-indexed scanning when lowercasing preserves char count; fall back to per-char
    // matching on the original string when Unicode case-folding expands a character.
    let same_len = lower.len() == chars.len();
    let mut matched = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '@' || (i > 0 && !chars[i - 1].is_whitespace()) {
            i += 1;
            continue;
        }
        let mut best_len: Option<usize> = None;
        for (id, name_lower) in &candidates {
            let name_chars: Vec<char> = name_lower.chars().collect();
            let nlen = name_chars.len();
            if let Some(best) = best_len
                && nlen < best
            {
                break;
            }
            let end = i + 1 + nlen;
            if end > chars.len() {
                continue;
            }
            let name_matches = if same_len {
                lower[i + 1..end] == name_chars[..]
            } else {
                chars[i + 1..end].iter().collect::<String>().to_lowercase() == *name_lower
            };
            if !name_matches {
                continue;
            }
            let boundary =
                end == chars.len() || (!chars[end].is_alphanumeric() && chars[end] != '_');
            if !boundary {
                continue;
            }
            best_len = Some(nlen);
            matched.push(*id);
        }
        if let Some(len) = best_len {
            i += 1 + len;
        } else {
            i += 1;
        }
    }
    matched.sort_unstable();
    matched.dedup();
    matched
}

/// Stores a comment as an attributed entry of the thread's conversation, with its images and
/// videos put on the thread; the author follows the thread. Explicit recipients (`recipientIds`
/// and `@Name` mentions in `text`) are recorded in `addressed` when they can read the thread.
async fn comment(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    input: &Command,
    owner: Option<crate::team_work::OwnerRecheck>,
) -> AppResult<()> {
    let operation = &input.operation_id;
    let p = &input.payload;
    use crate::thread_conversation::{self as conversation, Reason};
    let text = p["text"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let media = crate::media::payload_ids(p)?;
    if text.is_none() && media.is_empty() {
        return Err(AppError::Invalid(
            "Write a comment, or add an image or video.".into(),
        ));
    }
    if text.is_some_and(|text| text.chars().count() > conversation::BODY_MAX) {
        return Err(AppError::Invalid(format!(
            "Keep a comment to {} characters.",
            conversation::BODY_MAX
        )));
    }
    let _milestone = comment_milestone(p)?;
    let explicit = comment_recipients(p)?;
    let mut self_mentioned = false;
    let needs_members = !explicit.is_empty() || text.is_some_and(|t| t.contains('@'));
    let mut addressed = Vec::new();
    if needs_members {
        let members: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT u.id,u.name FROM users u JOIN memberships m ON m.user_id=u.id \
             WHERE m.org_id=$1 AND m.active AND u.active",
        )
        .bind(org)
        .fetch_all(&mut **tx)
        .await?;
        if !explicit.is_empty() {
            let member_ids: std::collections::HashSet<Uuid> =
                members.iter().map(|(id, _)| *id).collect();
            if explicit.iter().any(|id| !member_ids.contains(id)) {
                return Err(AppError::Invalid(
                    "Choose active members of this organization in to.".into(),
                ));
            }
            addressed.extend(explicit);
        }
        if let Some(text) = text {
            addressed.extend(parse_mentions(text, &members));
        }
        // Naming yourself reads as calling your own agent, as `@agent` does.
        self_mentioned = addressed.contains(&actor);
        addressed.sort_unstable();
        addressed.dedup();
        addressed.retain(|id| *id != actor);
        if !addressed.is_empty() {
            addressed = state
                .authz
                .filter_actors_in_tx(tx, org, thread, addressed, "read")
                .await?;
        }
    }
    crate::media::attach_to_message(state, tx, actor, thread, &media).await?;
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&mut **tx)
        .await?;
    let mut data = comment_data(&media, p);
    // Only a person's own hand (Studio, or a chat reply whose sender the chat proved) can call
    // their agent: a comment an agent connection writes ("Ready for @Max") is never the member's
    // instruction.
    if by_person(&data) && (self_mentioned || text.is_some_and(mentions_agent)) {
        data["forAgent"] = json!(true);
    }
    if let Some(answered) = reply_to(tx, org, thread, p).await? {
        data["replyTo"] = answered;
    }
    let steer = owner.is_some()
        && by_person(&data)
        && text.is_some()
        && data["kind"].is_null()
        && (addressed.is_empty() || data["forAgent"] == true);
    if data["via"].is_null() && data["kind"].is_null() && text.is_some() {
        data["agentComment"] = json!(true);
    }
    let entry = conversation::record(
        tx,
        conversation::Entry {
            org,
            project,
            thread: Some(thread),
            actor: Some(actor),
            kind: "comment",
            subject: None,
            addressed,
            body: text,
            data,
            operation: comment_operation(actor, operation),
        },
    )
    .await?;
    if steer {
        crate::team_work::comments::steer(
            state,
            tx,
            owner,
            thread,
            actor,
            entry,
            crate::team_work::comments::Source::Written,
        )
        .await?;
    }
    conversation::take_part(tx, org, thread, actor, Reason::Commented).await
}

/// Whether a comment's data says a person wrote it by hand, as the server recorded it when it
/// was written: Studio's composer, or a chat reply whose sender the chat proved.
pub(crate) fn by_person(data: &Value) -> bool {
    data["via"] == crate::thread_conversation::VIA_STUDIO
        || (data["via"] == "slack" && data["chatProven"] == true)
}

/// Whether a comment calls the writer's own agent by name: `@agent`.
fn mentions_agent(text: &str) -> bool {
    !parse_mentions(text, &[(Uuid::nil(), "agent".to_owned())]).is_empty()
}

/// The comment a reply answers (`replyTo`, an entry on the same thread), as
/// `{entryId, via}`: an answer to a Slack reply goes back to that Slack thread
/// (`chat::origin_mirror`).
async fn reply_to(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    thread: Uuid,
    p: &Value,
) -> AppResult<Option<Value>> {
    let Some(raw) = p.get("replyTo").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let entry = raw
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or_else(|| {
            AppError::Invalid("Give replyTo as the entryId of a comment on this thread.".into())
        })?;
    let via: Option<Option<String>> = sqlx::query_scalar(
        "SELECT data->>'via' FROM thread_activity WHERE id=$1 AND org_id=$2 AND thread_id=$3 AND kind IN ('comment','message')",
    )
    .bind(entry)
    .bind(org)
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(via) = via else {
        return Err(AppError::Invalid(
            "replyTo names no comment on this thread. Read threads/<threadId>/conversation for its entryId.".into(),
        ));
    };
    Ok(Some(json!({"entryId": entry, "via": via})))
}

/// Validates an optional explicit `milestone` field on a comment payload.
fn comment_milestone(p: &Value) -> AppResult<Option<&'static str>> {
    let Some(value) = p.get("milestone").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let raw = value.as_str().ok_or_else(|| {
        AppError::Invalid(format!(
            "milestone must be one of: {}. Nothing was posted.",
            crate::thread_conversation::MILESTONES.join(", ")
        ))
    })?;
    crate::thread_conversation::parse_milestone(Some(raw))
}

/// A well-formed `{install, channel, ts}` Slack message location, kept to those fields.
fn slack_message(at: &Value) -> Option<Value> {
    let install = at["install"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())?;
    let short = |key: &str| {
        at[key]
            .as_str()
            .filter(|value| !value.is_empty() && value.len() <= 64)
            .map(str::to_owned)
    };
    Some(json!({"install": install, "channel": short("channel")?, "ts": short("ts")?}))
}

/// A comment's data: its media; `via` when a person wrote it by hand, in Studio or as a chat
/// reply (a chat reply is not posted back into the chat it came from, `chat::origin_mirror`);
/// and the agent connection it came over, which never hears it back.
fn comment_data(media: &[Uuid], p: &Value) -> Value {
    let mut data = match p["via"].as_str() {
        Some(via @ ("slack" | crate::thread_conversation::VIA_STUDIO)) => {
            json!({"mediaIds": media, "via": via})
        }
        _ => json!({"mediaIds": media}),
    };
    if let Some(connection) = p["connection"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    {
        data["connection"] = json!(connection);
    }
    // Set only by Studio's own chat worker after the chat proved who replied (`chat::worker`).
    if data["via"] == "slack" && p["chatProven"] == true {
        data["chatProven"] = json!(true);
    }
    // Also set only by the chat worker: the Slack message a running build's receipt reacts to.
    if data["via"] == "slack"
        && let Some(at) = slack_message(&p["slackMessage"])
    {
        data["slackMessage"] = at;
    }
    // A help entry (`thread_conversation::help`); a plain comment's data is unchanged.
    if p["kind"] == crate::thread_conversation::help::KIND {
        data["kind"] = json!(crate::thread_conversation::help::KIND);
    }
    // A claim on an item of the thread's remaining work (`thread_conversation::remaining`):
    // the caller read the item from the thread's own list.
    if p["kind"] == crate::thread_conversation::remaining::KIND && p["item"].is_object() {
        data["kind"] = json!(crate::thread_conversation::remaining::KIND);
        data["item"] = p["item"].clone();
    }
    if let Some(milestone) = p.get("milestone").and_then(Value::as_str).and_then(|raw| {
        crate::thread_conversation::parse_milestone(Some(raw))
            .ok()
            .flatten()
    }) {
        data["milestone"] = json!(milestone);
    }
    data
}

/// Records that `actor` added or removed `target` on the thread, addressed to `target`.
#[allow(clippy::too_many_arguments)]
async fn participant_entry(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    thread: Uuid,
    actor: Uuid,
    target: Uuid,
    kind: &'static str,
    operation: &str,
    data: Value,
) -> AppResult<()> {
    use crate::thread_conversation::{self as conversation, Subject};
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&mut **tx)
        .await?;
    conversation::record(
        tx,
        conversation::Entry {
            org,
            project,
            thread: Some(thread),
            actor: Some(actor),
            kind,
            subject: Some(Subject::Member(target)),
            addressed: vec![target],
            body: None,
            data,
            operation: format!("{kind}:{thread}:{actor}:{operation}"),
        },
    )
    .await?;
    Ok(())
}
async fn store_message(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    c: &Command,
) -> AppResult<()> {
    let attachment_ids = super::attachments::payload_ids(&c.payload)?;
    let media_ids = crate::media::payload_ids(&c.payload)?;
    // A message may be only files or media; its text is then empty.
    let content = if (attachment_ids.is_empty() && media_ids.is_empty())
        || !c.payload["text"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .is_empty()
    {
        text(&c.payload, "text", 32000)?
    } else {
        ""
    };
    let context = c
        .payload
        .get("resourceId")
        .map(|_| payload_id(&c.payload, "resourceId"))
        .transpose()?;
    if let Some(id) = context {
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2) OR EXISTS(SELECT 1 FROM workspace_discussions WHERE thread_id=$1 AND id=$2)").bind(thread).bind(id).fetch_one(&mut **tx).await?;
        if !exists {
            return Err(AppError::NotFound);
        }
        state
            .authz
            .check_in_tx(tx, actor, org, id, "comment")
            .await?;
    }
    // The media a message refers to are part of its record, so every read of the message
    // names them (`mediaIds`); the items themselves show on the thread's timeline.
    let mut provenance = c
        .payload
        .get("provenance")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !media_ids.is_empty() && provenance.is_object() {
        provenance["mediaIds"] = json!(media_ids);
    }
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,context_id,provenance) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(thread_id,author_id,operation_id) DO NOTHING").bind(Uuid::new_v4()).bind(thread).bind(actor).bind(content).bind(&c.operation_id).bind(context).bind(provenance).execute(&mut **tx).await?;
    crate::media::attach_to_message(state, tx, actor, thread, &media_ids).await?;
    // Posting on a thread follows it.
    crate::thread_conversation::subscribe(
        tx,
        org,
        thread,
        &[actor],
        crate::thread_conversation::Reason::Posted,
    )
    .await?;
    if !attachment_ids.is_empty() {
        let message: Uuid = sqlx::query_scalar("SELECT id FROM workspace_messages WHERE thread_id=$1 AND author_id=$2 AND operation_id=$3")
            .bind(thread).bind(actor).bind(&c.operation_id).fetch_one(&mut **tx).await?;
        super::attachments::link(
            tx,
            org,
            thread,
            actor,
            message,
            &attachment_ids,
            context.is_none(),
        )
        .await?;
    }
    Ok(())
}
async fn forward_payload(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    p: &Value,
    operation: &str,
) -> AppResult<Value> {
    let source = payload_id(p, "sourceId")?;
    let destination = payload_id(p, "destinationId")?;
    if source == destination {
        return Err(AppError::Invalid("Choose another discussion.".into()));
    }
    state
        .authz
        .check_in_tx(tx, actor, org, source, "read")
        .await?;
    state
        .authz
        .check_in_tx(tx, actor, org, destination, "comment")
        .await?;
    state
        .authz
        .ensure_audience_subset_in_tx(tx, org, source, destination)
        .await?;
    if destination != thread {
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2) OR EXISTS(SELECT 1 FROM workspace_discussions WHERE thread_id=$1 AND id=$2)").bind(thread).bind(destination).fetch_one(&mut **tx).await?;
        if !exists {
            return Err(AppError::Invalid(
                "The destination belongs to another thread.".into(),
            ));
        }
    }
    let content = text(p, "text", 32000)?;
    let mut payload = json!({"text":content,"provenance":{"sourceId":source,"destinationId":destination,"deliveryId":operation}});
    if destination != thread {
        payload["resourceId"] = json!(destination)
    }
    Ok(payload)
}
async fn validate_answer(
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    thread: Uuid,
    p: &Value,
) -> AppResult<()> {
    let question = payload_id(p, "questionId")?;
    text(p, "answer", 10000)?;
    let Some(row)=sqlx::query("SELECT assignee_id,status,answer FROM workspace_questions WHERE thread_id=$1 AND id=$2 FOR UPDATE").bind(thread).bind(question).fetch_optional(&mut **tx).await? else {
        // A native delivery's question: `team_work::member_answer` checks its respondent.
        let native:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_questions WHERE thread_id=$1 AND id=$2)").bind(thread).bind(question).fetch_one(&mut **tx).await?;
        return if native { Ok(()) } else { Err(AppError::NotFound) };
    };
    if row.get::<Option<Uuid>, _>("assignee_id") != Some(actor) {
        return Err(AppError::Forbidden);
    }
    if row.get::<String, _>("status") != "open"
        && row.get::<Option<String>, _>("answer").as_deref() != p["answer"].as_str()
    {
        return Err(AppError::Conflict(
            "This question was already answered.".into(),
        ));
    }
    Ok(())
}
fn protected_human_action(action: &str) -> bool {
    matches!(
        action,
        "steer_comment"
            | "review"
            | "withdraw_review"
            | "accept"
            | "accept_knowledge"
            | "release"
            | "release_policy"
    )
}

/// Execute an already authenticated human review using the caller's proof transaction.
/// External agent commands continue to use execute_agent and its protected-action gate.
pub(crate) async fn review_in_transaction(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    human: CurrentUser,
    org: Uuid,
    thread: Uuid,
    expected_version: i64,
    operation: &str,
    payload: &Value,
) -> AppResult<Value> {
    crate::integrations::operations::validate_operation(operation)?;
    state
        .authz
        .check_in_tx(tx, human.user_id, org, thread, "read")
        .await?;
    let request = json!({"threadId":thread,"action":"review","payload":payload,"expectedVersion":expected_version});
    if let Some(receipt) =
        claim_operation(tx, org, human.user_id, operation, "review", &request).await?
    {
        return Ok(receipt);
    }
    let version: i64 = sqlx::query_scalar(
        "SELECT version FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread' FOR UPDATE",
    )
    .bind(thread)
    .bind(org)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if version != expected_version {
        return Err(AppError::Conflict(
            "The review thread changed. Reload the page and try again.".into(),
        ));
    }
    super::reviews::review(state, tx, human.user_id, org, thread, "review", payload).await?;
    let version:i64=sqlx::query_scalar("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1 AND org_id=$2 RETURNING version").bind(thread).bind(org).fetch_one(&mut **tx).await?;
    let document = payload_id(payload, "artifactId")?;
    let review=sqlx::query("SELECT id,document_version,status,comment FROM workspace_reviews WHERE thread_id=$1 AND document_id=$2 AND document_version=$3 AND reviewer_id=$4 AND status<>'cancelled' ORDER BY created_at DESC LIMIT 1").bind(thread).bind(document).bind(payload["version"].as_i64()).bind(human.user_id).fetch_one(&mut **tx).await?;
    let receipt = json!({"id":thread,"version":version,"operationId":operation,"reviewId":review.get::<Uuid,_>("id"),"artifactId":document,"documentVersion":review.get::<i64,_>("document_version"),"decision":review.get::<String,_>("status"),"comment":review.get::<String,_>("comment")});
    audit(
        tx,
        org,
        human.user_id,
        thread,
        "review",
        json!({"operationId":operation,"artifactId":document}),
    )
    .await?;
    finish_operation(tx, org, human.user_id, operation, &receipt).await?;
    Ok(receipt)
}
#[cfg(test)]
mod external_human_tests {
    #[test]
    fn an_agent_command_cannot_claim_a_human_comment_origin() {
        use super::{Uuid, by_person, comment_data, from_agent, json};

        for connection in [None, Some(Uuid::new_v4())] {
            for via in ["studio", "slack"] {
                let mut payload = json!({
                    "text": "@agent please review", "via": via, "chatProven": true,
                    "forAgent": true, "connection": Uuid::new_v4()
                });
                from_agent("comment", &mut payload, connection);
                let data = comment_data(&[], &payload);
                assert!(!by_person(&data), "{data}");
                assert_eq!(data["connection"], json!(connection));
            }
        }
    }

    #[test]
    fn committed_message_permission_does_not_depend_on_delivery_marker() {
        use super::{AppError, committed_message_error};

        for permission in [Some("comment"), Some("execute"), None] {
            for message_committed in [false, true] {
                let error = committed_message_error(
                    AppError::ThreadMessagePermission {
                        permission,
                        message_committed,
                    },
                    true,
                );
                assert!(matches!(
                    error,
                    AppError::ThreadMessagePermission {
                        permission: actual,
                        message_committed: true,
                    } if actual == permission
                ));
                assert!(matches!(
                    committed_message_error(
                        AppError::ThreadMessagePermission {
                            permission,
                            message_committed,
                        },
                        false,
                    ),
                    AppError::ThreadMessagePermission {
                        permission: actual,
                        message_committed: actual_committed,
                    } if actual == permission && actual_committed == message_committed
                ));
            }
        }
        assert!(matches!(
            committed_message_error(AppError::Forbidden, true),
            AppError::ThreadMessagePermission {
                permission: None,
                message_committed: true,
            }
        ));
        // The command owner leaves this fact false before commit and for other actions.
        assert!(matches!(
            committed_message_error(AppError::Forbidden, false),
            AppError::Forbidden
        ));
        assert!(matches!(
            committed_message_error(AppError::NotFound, true),
            AppError::NotFound
        ));
        assert!(matches!(
            committed_message_error(AppError::Conflict("unchanged".into()), true),
            AppError::Conflict(message) if message == "unchanged"
        ));
    }

    #[test]
    fn execution_commands_do_not_require_comment_permission() {
        for action in [
            "retry",
            "stop",
            "build",
            "feedback",
            "finding",
            "resolve_finding",
        ] {
            assert_eq!(super::permission(action).unwrap(), "execute", "{action}");
        }
        for action in [
            "message",
            "forward_message",
            "add_link",
            "remove_link",
            "answer_question",
        ] {
            assert_eq!(super::permission(action).unwrap(), "comment", "{action}");
        }
    }

    #[test]
    fn external_permission_never_records_human_approval() {
        for action in [
            "review",
            "withdraw_review",
            "accept",
            "release",
            "release_policy",
        ] {
            assert!(super::protected_human_action(action));
        }
        assert!(!super::protected_human_action("request_review"));
        assert!(!super::protected_human_action("build"));
    }

    #[test]
    fn parse_mentions_matches_longest_name_case_insensitively_and_ignores_emails() {
        let sam = uuid::Uuid::new_v4();
        let sam_lee = uuid::Uuid::new_v4();
        let alex = uuid::Uuid::new_v4();
        let members = vec![
            (sam, "Sam".to_owned()),
            (sam_lee, "  Sam   Lee ".to_owned()),
            (alex, "Alex".to_owned()),
        ];
        // Longest name wins over prefix name.
        assert_eq!(
            super::parse_mentions("Hey @Sam Lee, can you check?", &members),
            vec![sam_lee]
        );
        // Case-insensitive + punctuation boundary + deduplication.
        let mut both = super::parse_mentions("@alex please ask @ALEX and @sam!", &members);
        both.sort_unstable();
        let mut expected = vec![alex, sam];
        expected.sort_unstable();
        assert_eq!(both, expected);
        // Email address and mid-word @ do not match; partial word after name does not match.
        assert!(super::parse_mentions("email sam@example.com or @Samuel", &members).is_empty());
    }

    #[test]
    fn a_slack_reply_keeps_where_it_sits_and_nothing_else() {
        use super::{comment_data, json};
        let install = uuid::Uuid::new_v4();
        let at = json!({"install": install, "channel": "C1", "ts": "1700.0002", "extra": "x"});
        let data = comment_data(
            &[],
            &json!({"text": "t", "via": "slack", "slackMessage": at}),
        );
        assert_eq!(
            data["slackMessage"],
            json!({"install": install, "channel": "C1", "ts": "1700.0002"})
        );
        let studio = comment_data(&[], &json!({"text": "t", "slackMessage": at}));
        assert!(studio.get("slackMessage").is_none());
        let broken = json!({"text": "t", "via": "slack", "slackMessage": {"channel": "C1"}});
        assert!(comment_data(&[], &broken).get("slackMessage").is_none());
    }

    #[test]
    fn comment_milestone_validates_allowlist_and_persists_in_comment_data() {
        use super::{AppError, comment_data, comment_milestone, json};

        for allowed in ["proposed_ux", "as_built_ux", "review", "decision"] {
            let payload = json!({"text": "Milestone note", "milestone": allowed});
            assert_eq!(comment_milestone(&payload).unwrap(), Some(allowed));
            let data = comment_data(&[], &payload);
            assert_eq!(data["milestone"], json!(allowed));
        }
        // Omitted or null milestone leaves data["milestone"] absent.
        let plain = json!({"text": "Routine update"});
        assert_eq!(comment_milestone(&plain).unwrap(), None);
        assert!(comment_data(&[], &plain).get("milestone").is_none());

        // Unknown values are rejected with AppError::Invalid naming all 4 allowed values.
        let err = comment_milestone(&json!({"text": "x", "milestone": "bogus"})).unwrap_err();
        match err {
            AppError::Invalid(msg) => {
                for allowed in ["proposed_ux", "as_built_ux", "review", "decision"] {
                    assert!(msg.contains(allowed), "missing {allowed} in {msg}");
                }
            }
            other => panic!("expected AppError::Invalid, got {other:?}"),
        }
    }
}

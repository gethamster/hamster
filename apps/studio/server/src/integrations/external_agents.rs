//! External agents act as a current human grant, through the owning workspace APIs.
//! This private adapter never accepts model-selected actor or organization claims.
use crate::{
    AppState,
    agent_access::{self, Grant, OperationGuard},
    error::{AppError, AppResult},
    workspace,
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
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
    agent_access::service_auth(&state, &headers).await?;
    if input.operation.len() > 64 {
        return Err(AppError::Invalid("Unsupported agent operation.".into()));
    }
    let guard = agent_access::operation_guard(&state, input.grant_id).await?;
    // This adapter names no project: it acts in the connection's home project.
    let grant = agent_access::home_grant(&state, input.grant_id).await?;
    perform(&state, guard, &grant, &input.operation, &input.arguments)
        .await
        .map(Json)
}

/// Run one operation as a live grant: project-scoped authorization, the owning operation,
/// then its audit record. `guard` is the grant's revocation guard the caller already holds
/// (from `operation_guard` or `authenticate_token`); taking a second one for the same grant
/// could queue behind a waiting revocation and deadlock the call on itself.
pub(crate) async fn perform(
    state: &AppState,
    guard: OperationGuard,
    grant: &Grant,
    operation: &str,
    arguments: &Value,
) -> AppResult<Value> {
    let state = scoped_state(state, grant);
    if !arguments.is_object() {
        return Err(AppError::Invalid(
            "Provide operation arguments as an object.".into(),
        ));
    }
    let result = execute(&state, grant, operation, arguments).await;
    agent_access::audit_operation(&state, grant, operation, arguments, result.is_ok()).await?;
    guard.commit().await?;
    result
}

/// Run one MCP tool operation. A Discovery ask (`chief.start`), and a read of a working ask the
/// caller started (`chief.get`), then hold the call until the turn completes, fails or asks for
/// input, up to `wait` (`chief::ASK_WAIT` over MCP, whether or not the client receives
/// progress). Every common MCP client gives up on a call within minutes however much progress
/// arrives, so a longer hold can lose the ask: an ask still working returns with `follow`, and
/// each read of it waits again.
///
/// The wait reads the ask's session as it runs (`transcripts::Live`): events are stored as they
/// arrive and the ask is re-read only when one can change its status. Each re-read is its own
/// admitted `chief.get` call with a fresh revocation guard and grant, exactly as
/// `read discovery/<invocationId>` is: a held ask pins no guard slot, and a revocation takes effect at
/// the next re-read (at most `chief::ASK_REVALIDATE` apart). `report(elapsed, activity)` sends
/// progress with the tool the agent is running, if any.
pub(crate) async fn call<P, PF>(
    state: &AppState,
    guard: OperationGuard,
    grant: &Grant,
    operation: &str,
    arguments: &Value,
    wait: std::time::Duration,
    mut report: P,
) -> AppResult<Value>
where
    P: FnMut(std::time::Duration, Option<String>) -> PF,
    PF: std::future::Future<Output = ()>,
{
    let started = tokio::time::Instant::now();
    let settle_deadline = started + wait;
    let confirm_deadline = started + wait.max(CHIEF_START_CONFIRM_MIN);
    let new_ask = operation == "chief.start" && chief::new_ask(arguments);
    let confirm_timeout_error = || {
        AppError::Unavailable(
            concat!(
                studio_core::product_name!(),
                " could not confirm in time that Chief has the ask. \
                 Send it again with the same key: it applies once."
            )
            .into(),
        )
    };
    // The first send and read have their own bounded retries, but nothing else bounds them:
    // hold them to the confirmation deadline (at least `CHIEF_START_CONFIRM_MIN` so short
    // settle holds like Slack's `ASK_HOLD` still confirm delivery). A retry with the same key
    // applies once.
    let mut first = if operation == "chief.start" {
        tokio::time::timeout_at(
            confirm_deadline,
            Box::pin(perform(state, guard, grant, operation, arguments)),
        )
        .await
        .unwrap_or_else(|_| Err(confirm_timeout_error()))
    } else {
        perform(state, guard, grant, operation, arguments).await
    };
    // Readiness rejections certify that no input was delivered. Each retry uses the
    // same operation and releases its revocation guard before waiting again.
    while operation == "chief.start"
        && first
            .as_ref()
            .is_err_and(crate::team_work::workspace::is_starting)
    {
        let remaining = settle_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        report(started.elapsed(), Some("Chief is starting.".into())).await;
        tokio::time::sleep(remaining.min(std::time::Duration::from_secs(1))).await;
        if tokio::time::Instant::now() >= settle_deadline {
            break;
        }
        let guard = agent_access::operation_guard(state, grant.id).await?;
        let current = agent_access::active_grant(state, grant.id, grant.project_id).await?;
        first = tokio::time::timeout_at(
            confirm_deadline,
            Box::pin(perform(state, guard, &current, operation, arguments)),
        )
        .await
        .unwrap_or_else(|_| Err(confirm_timeout_error()));
    }
    // A new ask the workspace refused at every try while starting is kept, not dropped:
    // Studio's Chief message dispatcher sends it once the route is up. One it did not
    // queue keeps its refusal.
    if new_ask
        && first.as_ref().is_err_and(|error| {
            matches!(error, AppError::Unavailable(_))
                && crate::team_work::workspace::is_starting(error)
        })
    {
        let guard = agent_access::operation_guard(state, grant.id).await?;
        let current = agent_access::active_grant(state, grant.id, grant.project_id).await?;
        let scoped = scoped_state(state, &current);
        if let Some(queued) = chief::queue(&scoped, &current, arguments).await.transpose() {
            first = queued;
            agent_access::audit_operation(&scoped, &current, operation, arguments, first.is_ok())
                .await?;
        }
        guard.commit().await?;
    }
    let first = first?;
    if wait.is_zero()
        || tokio::time::Instant::now() >= settle_deadline
        || !holds(operation, arguments)
        || first["status"] != "working"
        || first["teammateAsk"] == true
    {
        return Ok(first);
    }
    let Some(id) = first["invocationId"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
    else {
        return Ok(first);
    };
    let scoped = scoped_state(state, grant);
    let open = async {
        let conversation = super::conversations::load(&scoped, grant.actor_id, id, "read").await?;
        super::conversations::transcripts::Live::open(&scoped, &conversation, grant.actor_id).await
    };
    let live = match tokio::time::timeout_at(settle_deadline, open).await {
        Ok(Ok(Some(live))) => tokio::sync::Mutex::new(live),
        Ok(Ok(None)) | Err(_) => return Ok(follow(state, grant, first).await),
        Ok(Err(error)) => {
            tracing::warn!(%error, "returning a working Discovery ask for the client to poll");
            return Ok(follow(state, grant, first).await);
        }
    };
    let invocation = json!({ "invocationId": first["invocationId"] });
    let reread = || async {
        let guard = agent_access::operation_guard(state, grant.id).await?;
        let grant = agent_access::active_grant(state, grant.id, grant.project_id).await?;
        perform(state, guard, &grant, "chief.get", &invocation).await
    };
    let next = || async {
        use super::conversations::transcripts::Read;
        Ok(match live.lock().await.next(settle_deadline).await? {
            Read::Events(events) => chief::signal(&events),
            Read::Quiet => chief::Signal::Quiet,
            Read::Lost => chief::Signal::Lost,
        })
    };
    let settled = chief::settle(first, settle_deadline, next, &reread, |activity| {
        report(started.elapsed(), activity)
    })
    .await;
    // The last re-read can be up to `ASK_REVALIDATE` old: progress for the person is read now.
    let settled = if settled["status"] == "working" {
        match tokio::time::timeout(FRESH_READ, reread()).await {
            Ok(Ok(now)) => now,
            _ => settled,
        }
    } else {
        settled
    };
    Ok(follow(state, grant, settled).await)
}

/// Minimum budget for `chief.start` delivery confirmation, decoupled from the settle hold `wait`
/// so short holds (such as Slack's `ASK_HOLD`) still confirm delivery to Chief.
const CHIEF_START_CONFIRM_MIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Longest the last progress read before a held call returns may take.
const FRESH_READ: std::time::Duration = std::time::Duration::from_secs(3);

/// `chief::with_follow` for this connection: its receivers are read only for an ask still
/// working.
async fn follow(state: &AppState, grant: &Grant, value: Value) -> Value {
    if value["status"] != "working" {
        return value;
    }
    let receiving = chief::receives_updates(state, grant).await;
    chief::with_follow(value, receiving)
}

/// Whether `operation` holds for the ask to settle: a new ask or follow-up, or a plain read of
/// an ask (not of one question, nor of question outcomes).
fn holds(operation: &str, arguments: &Value) -> bool {
    match operation {
        "chief.start" => true,
        "chief.get" => {
            arguments.get("requestId").is_none() && arguments["questionOutcomes"] != true
        }
        _ => false,
    }
}

/// The application state an operation runs under: authorization scoped to the grant's project.
pub(crate) fn scoped_state(state: &AppState, grant: &Grant) -> AppState {
    AppState {
        authz: std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        )),
        ..state.clone()
    }
}

/// The authority a queued `create discovery` ask is sent under, checked again at dispatch
/// exactly as the create checked it (`perform`, then `chief.start`): the connection is live
/// and covers the ask's project, and its member may still read the ask's conversation.
/// Studio then loads the conversation for `comment` under the returned state. The guard is
/// held until the send ends, so a revocation waits for it.
pub(crate) async fn queued_authority(
    state: &AppState,
    grant: Uuid,
    conversation: Uuid,
) -> AppResult<(AppState, OperationGuard)> {
    let project: Uuid =
        sqlx::query_scalar("SELECT project_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_optional(&state.pool)
            .await?
            .flatten()
            .ok_or(AppError::NotFound)?;
    let guard = agent_access::operation_guard(state, grant).await?;
    let grant = agent_access::active_grant(state, grant, project).await?;
    let authorized = scoped_state(state, &grant);
    scoped(&authorized, &grant, conversation).await?;
    Ok((authorized, guard))
}

fn id(args: &Value, key: &str) -> AppResult<Uuid> {
    workspace::payload_id(args, key)
}
fn text<'a>(args: &'a Value, key: &str) -> AppResult<&'a str> {
    args[key]
        .as_str()
        .ok_or_else(|| AppError::Invalid(format!("Provide {key}.")))
}
/// `read threads?state=&limit=&offset=`: the listing narrowed to one attention state, then
/// paged. The route's schema has already checked the values; no query keeps the whole list.
/// ponytail: filters after loading every thread; page in SQL if a project's list gets large.
/// The longest `q` a thread listing takes.
const THREAD_QUERY_MAX: usize = 200;

/// Whether every word of `q` is in the thread's title or brief, ignoring case.
fn matches_words(item: &Value, words: &[String]) -> bool {
    let text = format!(
        "{} {}",
        item["title"].as_str().unwrap_or_default(),
        item["brief"].as_str().unwrap_or_default()
    )
    .to_lowercase();
    words.iter().all(|word| text.contains(word.as_str()))
}

/// Whether a listed thread passes `q` and `state`, as `select_threads` keeps it.
fn keeps_thread(item: &Value, args: &Value) -> bool {
    let words: Vec<String> = args["q"]
        .as_str()
        .map(|q| q.split_whitespace().map(str::to_lowercase).collect())
        .unwrap_or_default();
    let wanted = args["state"].as_str().map(|state| match state {
        "needsYou" => "Needs you",
        "working" => "Working",
        "open" => crate::workspace::OPEN,
        "closed" => "Closed",
        _ => "Done",
    });
    // Closed (a stopped delivery included) is its own state, not Done.
    let closed = |item: &Value| item["teamWork"]["attention"]["status"]["key"] == "closed";
    wanted.is_none_or(|state| match state {
        "Closed" => closed(item),
        "Done" => item["state"] == state && !closed(item),
        _ => item["state"] == state,
    }) && matches_words(item, &words)
}

fn select_threads(threads: Value, args: &Value) -> Value {
    let Value::Array(items) = threads else {
        return threads;
    };
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let limit = args["limit"]
        .as_u64()
        .map_or(usize::MAX, |limit| limit as usize);
    Value::Array(
        items
            .into_iter()
            .filter(|item| keeps_thread(item, args))
            .skip(offset)
            .take(limit)
            .map(with_new_work)
            .collect(),
    )
}

/// What new related work does with a listed thread (decision 3b0dca1d): it joins an open thread,
/// joins and reopens a Done one, and starts a new thread that follows from a Closed one.
fn with_new_work(mut item: Value) -> Value {
    item["newWork"] = json!(
        match item["teamWork"]["attention"]["status"]["key"].as_str() {
            Some("closed") => "new_thread_follows_from",
            Some("done") => "join_reopens",
            _ => "join",
        }
    );
    item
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

pub(crate) async fn target(
    state: &AppState,
    grant: &Grant,
    args: &Value,
    key: &str,
) -> AppResult<Uuid> {
    let resource = id(args, key)?;
    scoped(state, grant, resource).await?;
    Ok(resource)
}

/// Check every resource reference the workspace command accepts, including secondary
/// contexts. Human IDs and backend version IDs are checked by their owners.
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
        "projectId",
    ] {
        if payload.get(key).is_some_and(|v| !v.is_null()) {
            target(state, grant, payload, key).await?;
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
    let started = std::time::Instant::now();
    let result = execute_observed(state, grant, operation, args).await;
    let component = if operation.starts_with("team.") {
        "delivery"
    } else if operation.starts_with("chief.") {
        "discovery"
    } else {
        "studio"
    };
    crate::platform_telemetry::result(component, operation, started.elapsed(), &result);
    result
}

async fn execute_observed(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        crate::system_mcp::decision_documents::READ => crate::system_mcp::decision_documents::read(state, grant, args).await,
        "collaboration.decisions" => decisions::read(state, grant, args).await,
        "collaboration.feature" => features::read(state, grant, args).await,
        "team.start" | "team.get" | "team.answer" | "team.message" | "team.retry" | "team.stop" => {
            crate::team_work::external(state, grant, operation, args).await
        }
        "knowledge.publish"
        | "knowledge.create"
        | "knowledge.attach"
        | "knowledge.revise"
        | "knowledge.amend"
        | "knowledge.lesson_topics"
        | "knowledge.read"
        | "knowledge.accepted"
        | "knowledge.search"
        | "knowledge.list"
        | "knowledge.lesson_index"
        | "knowledge.neighbors"
        | "knowledge.context"
        | "vocabulary.glossary"
        | "vocabulary.terms"
        | "vocabulary.term"
        | "vocabulary.status"
        | "vocabulary.changes" => crate::knowledge_files::execute(state, grant, operation, args).await,
        // A lesson's read carries its measure, and counts as opened on the thread whose
        // guidance served it to this member (`knowledge_files::lesson_uses`).
        "knowledge.get" => {
            let found = crate::knowledge_files::execute(state, grant, operation, args).await?;
            let found =
                crate::knowledge_files::lesson_uses::with_measure(state, grant.project_id, found)
                    .await;
            if found.get("measure").is_some()
                && let Some(id) = found["document"]["id"]
                    .as_str()
                    .and_then(|id| id.parse::<Uuid>().ok())
            {
                crate::knowledge_files::lesson_uses::read_locally(
                    state,
                    grant.actor_id,
                    grant.project_id,
                    id,
                )
                .await;
            }
            Ok(found)
        }
        "teammates.list" | "messages.send" | "messages.list" | "messages.get"
        | "messages.respond" => crate::team_messages::execute(state, grant, operation, args).await,
        operation if crate::thread_conversation::operations::OPERATIONS.contains(&operation) => {
            Box::pin(crate::thread_conversation::operations::execute(state, grant, operation, args)).await
        }
        "threads.holds" | "threads.holds.place" | "threads.holds.renew" | "threads.holds.lift" => {
            crate::managed_releases::thread_holds::execute(state, grant, operation, args).await
        }
        "help.get" => crate::system_mcp::events::settings::help(state, grant).await,
        "webhook.get" | "webhook.save" | "webhook.remove" | "notifications.get"
        | "notifications.save" => {
            crate::system_mcp::events::settings::execute(state, grant, operation, args).await
        }
        "updates.get" | "updates.choose" | "updates.decline" | "updates.test" => {
            Box::pin(crate::system_mcp::events::updates::execute(state, grant, operation, args)).await
        }
        "memory.recall" | "memory.search" | "memory.remember" | "memory.forget" => {
            crate::intelligence::memory::execute_client(state, grant, operation, args).await
        }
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
        "chief.start" | "chief.get" | "chief.waiting" | "chief.update" | "chief.cancel"
        | "chief.list" | "chief.dismiss" | "chief.fallback" | "chief.fallback_answer" => {
            chief::execute(state, grant, operation, args).await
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
            if args["q"]
                .as_str()
                .is_some_and(|q| q.len() > THREAD_QUERY_MAX)
            {
                return Err(AppError::Invalid(format!(
                    "Give q as words of up to {THREAD_QUERY_MAX} characters."
                )));
            }
            // A search or a state filter reads every thread, not only the newest page: Done and
            // Closed threads are usually older, and finding them is how new work joins or
            // follows from them (decision 3b0dca1d). A search's words narrow the threads in the
            // database before any is summarized, as `matches_words` would select them.
            let every = args["q"].is_string() || args["state"].is_string();
            let words: Option<Vec<String>> = args["q"]
                .as_str()
                .map(|q| q.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>())
                .filter(|words| !words.is_empty());
            // With a `limit`, reading stops once `offset + limit` threads pass the filters:
            // `select_threads` keeps only the first `offset + limit` of them, so later pages
            // cannot change the answer. Without filters the first page is only that long.
            // Without a `limit` every page is read as before.
            let wanted = args["limit"].as_u64().map(|limit| {
                (args["offset"].as_u64().unwrap_or(0)).saturating_add(limit) as usize
            });
            let first = match wanted {
                Some(wanted) if !every => {
                    (wanted.min(workspace::MAX_PAGE as usize) as i64).max(1)
                }
                _ => workspace::MAX_PAGE,
            };
            let mut threads = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let size = if cursor.is_none() { first } else { workspace::MAX_PAGE };
                let (page, next) = workspace::list_matching_page(
                    state,
                    grant.actor_id,
                    Some(grant.org_id),
                    Some(grant.project_id),
                    cursor.as_deref(),
                    size,
                    words.as_deref(),
                )
                .await?;
                threads.extend(page);
                let enough = wanted.is_some_and(|wanted| {
                    threads.iter().filter(|item| keeps_thread(item, args)).count() >= wanted
                });
                match next {
                    Some(next) if every && !enough => cursor = Some(next),
                    _ => break,
                }
            }
            Ok(select_threads(Value::Array(threads), args))
        }
        "threads.get" => {
            let thread = target(state, grant, args, "threadId").await?;
            workspace::project_thread(state, grant.actor_id, thread).await
        }
        // What the thread really follows (`knowledge_files::guidance`): a delivery's binding,
        // or a selection seeded from the thread, with lessons' text.
        "threads.guidance" => {
            let thread = target(state, grant, args, "threadId").await?;
            let guidance = crate::knowledge_files::guidance::for_thread(
                state,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                thread,
            )
            .await?;
            // A local session is served the thread's lessons (`knowledge_files::lesson_uses`).
            if let Some(guidance) = &guidance {
                crate::knowledge_files::lesson_uses::served_quietly(
                    state,
                    thread,
                    crate::knowledge_files::lesson_uses::Served::Guidance,
                    Some(grant.actor_id),
                    guidance,
                )
                .await;
            }
            Ok(json!({
                "threadId": thread,
                "guidance": guidance.unwrap_or_else(|| json!({"basis":"selection","revision":null,"decisions":[],"method":[],"lessons":[],"vocabulary":[],"detail":"This project has no published knowledge yet."})),
                "use": "decisions and method bind the work. lessons are what earlier work learned that matches this thread, best match first: they apply without an accept; know each one and apply it where it fits. The strongest come with their text; a lesson with full false comes with one line: read it when it fits. Name each lesson you applied on the change's \"Lessons applied:\" line by the first 8 characters of its fileId. vocabulary names the words to use.",
            }))
        }
        // Records lessons injected by local session hooks and post-trigger recoveries on a thread.
        "threads.lesson_uses" => {
            let thread = target(state, grant, args, "threadId").await?;
            let body = args["body"].as_str().unwrap_or_default();
            let records = crate::knowledge_files::lesson_uses::TriggerRecord::parse_local_body(body)?;
            let recorded = crate::knowledge_files::lesson_uses::record_triggers(
                state,
                thread,
                Some(grant.actor_id),
                &records,
                true,
            )
            .await?;
            Ok(json!({
                "threadId": thread,
                "recorded": recorded,
            }))
        }
        // A member joins a thread they can read from a local session (`workspace/join.rs`).
        "threads.join" => {
            let thread = target(state, grant, args, "threadId").await?;
            let mut session = serde_json::Map::new();
            for key in ["repository", "branch", "note"] {
                if let Some(value) = args.get(key).filter(|value| !value.is_null()) {
                    session.insert(key.into(), value.clone());
                }
            }
            // The member's own comments on the thread reach this connection while it is live.
            session.insert("connection".into(), json!(grant.id));
            workspace::execute_command(
                state,
                grant.actor_id,
                thread,
                workspace::Command {
                    operation_id: operation_id(args)?.into(),
                    expected_version: None,
                    action: "join".into(),
                    payload: Value::Object(session),
                },
            )
            .await?;
            let mut joined =
                workspace::join::joined(state, grant.actor_id, grant.org_id, thread).await?;
            // The overlap check (decision 144ffc24) runs on every join, with what the session
            // said it works on, before any code.
            joined["overlap"] = Box::pin(workspace::overlap::check_thread(
                state,
                grant.actor_id,
                grant.org_id,
                thread,
            ))
            .await;
            // A session that joins inside another active thread's scope links the two threads
            // and reads the other's progress, help and holds (`workspace/scope.rs`).
            if let Some(scope) = workspace::scope::on_join(
                state,
                grant.actor_id,
                grant.org_id,
                thread,
                args["repository"].as_str(),
            )
            .await
            {
                joined["scope"] = scope;
            }
            Ok(joined)
        }
        // The overlap check on demand, before a thread is opened or joined.
        "threads.overlaps" => {
            let idea = args["idea"].as_str().map(str::trim).unwrap_or_default();
            if idea.is_empty() || idea.chars().count() > 4000 {
                return Err(AppError::Invalid(
                    "Describe the idea in body: its title and what it changes, up to 4000 characters.".into(),
                ));
            }
            Ok(Box::pin(workspace::overlap::check(
                state,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                idea,
                None,
            ))
            .await
            .json())
        }
        // The session that built a record thread says its work is finished.
        "threads.finish" => {
            let thread = target(state, grant, args, "threadId").await?;
            workspace::execute_command(
                state,
                grant.actor_id,
                thread,
                workspace::Command {
                    operation_id: operation_id(args)?.into(),
                    expected_version: None,
                    action: "finish".into(),
                    // "More coming, because X": the thread stays out of Done and shows X.
                    payload: json!({"reason": args.get("reason").filter(|v| !v.is_null())}),
                },
            )
            .await?;
            Ok(json!({"threadId": thread, "finished": args.get("reason").is_none_or(Value::is_null)}))
        }
        // Close and Reopen (`workspace::lifecycle`): the thread's owner or a project admin, with a reason.
        "threads.close" | "threads.reopen" => {
            let thread = target(state, grant, args, "threadId").await?;
            let close = operation == "threads.close";
            let payload = if close {
                json!({"reason": args.get("reason"), "replacedBy": args.get("replacedBy"), "note": args.get("note")})
            } else {
                json!({"reason": args.get("reason")})
            };
            workspace::execute_command(
                state,
                grant.actor_id,
                thread,
                workspace::Command {
                    operation_id: operation_id(args)?.into(),
                    expected_version: None,
                    action: if close { "close" } else { "reopen" }.into(),
                    payload,
                },
            )
            .await?;
            let detail = workspace::project_thread(state, grant.actor_id, thread).await?;
            Ok(json!({"threadId": thread, "status": detail["teamWork"]["attention"]["status"], "studioUrl": crate::team_work::actions::thread_link(state, thread)}))
        }
        // The thread this one follows from (`workspace::lifecycle::follow_in_tx`).
        "threads.follow" => {
            let thread = target(state, grant, args, "threadId").await?;
            let from = id(args, "followsFrom")?;
            workspace::execute_command(
                state,
                grant.actor_id,
                thread,
                workspace::Command {
                    operation_id: format!("follow:{thread}:{from}"),
                    expected_version: None,
                    action: "follow".into(),
                    payload: json!({"threadId": from}),
                },
            )
            .await?;
            Ok(json!({"threadId": thread, "followsFrom": workspace::lifecycle::follows_from(state, grant.actor_id, thread).await?}))
        }
        // Threads start only from Chief (decision ee25dd77, rule 4): an old client is told
        // where the idea goes instead of opening a bare thread record.
        "threads.create" => Err(AppError::Invalid(
            "Threads start from Chief. Send the idea with chief.start, and Chief decides whether to start a thread.".into(),
        )),
        "threads.command" => {
            let thread = target(state, grant, args, "threadId").await?;
            let mut payload = args.get("payload").cloned().unwrap_or_else(|| json!({}));
            command_scope(state, grant, &payload).await?;
            workspace::from_agent(text(args, "action")?, &mut payload, Some(grant.id));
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
        "changes.get" => {
            let change_id = text(args, "changeId")?.to_owned();
            Box::pin(crate::source::change_as_member(state, grant, &change_id)).await
        }
        "changes.approve" => {
            let change_id = text(args, "changeId")?.to_owned();
            let head_sha = text(args, "headSha")?.to_owned();
            let op_key = text(args, "operationId")?;
            let operation =
                crate::system_mcp::change_operation("changes.approve", grant, op_key);
            let base_sha = args
                .get("baseSha")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let merge_method = args
                .get("mergeMethod")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Box::pin(crate::source::approve_as_member(
                state,
                grant,
                &change_id,
                head_sha,
                base_sha,
                merge_method,
                operation,
            ))
            .await
        }
        "changes.reject" => {
            let change_id = text(args, "changeId")?.to_owned();
            let head_sha = text(args, "headSha")?.to_owned();
            let op_key = text(args, "operationId")?;
            let operation =
                crate::system_mcp::change_operation("changes.reject", grant, op_key);
            Box::pin(crate::source::reject_as_member(
                state, grant, &change_id, head_sha, operation,
            ))
            .await
        }
        _ => Err(AppError::Invalid("Unsupported agent operation.".into())),
    }
}

mod chief;
pub(crate) use chief::activity_for as tool_activity;
#[cfg(test)]
pub(crate) use chief::followed;
#[cfg(test)]
pub(crate) use chief::{created_media as chief_created_media, observed_threads};
pub(crate) mod decisions;
pub(crate) mod features;
#[cfg(test)]
pub(crate) use chief::studio_ask;
#[cfg(test)]
pub(crate) use chief::{Continuing, ContinuingTimesForTest};
pub(crate) use chief::{
    ASK_WAIT, LOST_AFTER, NOT_DELIVERED, NOT_SENT, SILENT_AFTER, UNCONFIRMED, cancel_ask,
    creation_operation as ask_creation_operation, invocation as discovery_invocation, keep_alive,
    sweep_discovery,
};
#[cfg(test)]
mod held_ask_smoke;
#[cfg(test)]
mod smoke;

#[cfg(test)]
mod select_threads_tests {
    use super::select_threads;
    use serde_json::json;

    #[test]
    fn a_state_filters_and_limit_with_offset_pages() {
        let threads = json!([
            {"id":"a","state":"Done"},
            {"id":"b","state":"Needs you"},
            {"id":"c","state":"Working"},
            {"id":"d","state":"Needs you"},
        ]);
        let ids = |got: serde_json::Value| -> Vec<String> {
            got.as_array()
                .unwrap()
                .iter()
                .map(|t| t["id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            ids(select_threads(threads.clone(), &json!({}))),
            ["a", "b", "c", "d"]
        );
        assert_eq!(
            ids(select_threads(
                threads.clone(),
                &json!({"state":"needsYou"})
            )),
            ["b", "d"]
        );
        // Closed is its own state; Done leaves it out. Each row says what new work does with it.
        let status = |key: &str| json!({"attention":{"status":{"key":key}}});
        let ended = json!([
            {"id":"done","state":"Done","teamWork":status("done")},
            {"id":"closed","state":"Done","teamWork":status("closed")},
            {"id":"busy","state":"Working","teamWork":status("in_progress")},
        ]);
        assert_eq!(
            ids(select_threads(ended.clone(), &json!({"state":"done"}))),
            ["done"]
        );
        assert_eq!(
            ids(select_threads(ended.clone(), &json!({"state":"closed"}))),
            ["closed"]
        );
        let all = select_threads(ended, &json!({}));
        let work: Vec<&str> = all
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["newWork"].as_str().unwrap())
            .collect();
        assert_eq!(work, ["join_reopens", "new_thread_follows_from", "join"]);
        // A record thread with nothing under way and nothing waiting is open, not "Needs you".
        let with_open = json!([{"id":"a","state":"Needs you"},{"id":"e","state":"Open"}]);
        assert_eq!(
            ids(select_threads(with_open, &json!({"state":"open"}))),
            ["e"]
        );
        assert_eq!(
            ids(select_threads(
                threads.clone(),
                &json!({"limit":2,"offset":1})
            )),
            ["b", "c"]
        );
        assert_eq!(
            ids(select_threads(threads, &json!({"state":"done","offset":1}))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn q_keeps_threads_whose_title_or_brief_has_every_word() {
        let threads = json!([
            {"id":"a","state":"Working","title":"Checkout retries","brief":"Retry a failed card payment."},
            {"id":"b","state":"Needs you","title":"Cart badge","brief":"Show the CHECKOUT count."},
            {"id":"c","state":"Working","title":"Search","brief":"Index products."},
            {"id":"d","state":"Working","title":"Checkout copy","brief":"Plain words."},
        ]);
        let ids = |got: serde_json::Value| -> Vec<String> {
            got.as_array()
                .unwrap()
                .iter()
                .map(|t| t["id"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            ids(select_threads(threads.clone(), &json!({"q":"checkout"}))),
            ["a", "b", "d"]
        );
        assert_eq!(
            ids(select_threads(
                threads.clone(),
                &json!({"q":"Checkout  CARD"})
            )),
            ["a"]
        );
        assert_eq!(
            ids(select_threads(
                threads.clone(),
                &json!({"q":"checkout","state":"working","limit":1,"offset":1})
            )),
            ["d"]
        );
        assert_eq!(
            ids(select_threads(threads.clone(), &json!({"q":"   "}))),
            ["a", "b", "c", "d"]
        );
        assert_eq!(
            ids(select_threads(threads, &json!({"q":"refund"}))),
            Vec::<String>::new()
        );
    }
}

use super::{
    clients::{self, Clients, json_response},
    operations,
};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::StreamExt;
use send_lock::SendLock;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::time::Duration;
use system_service_lifecycle::wait::{Backoff, Wait, proxy_unreached};
use transcripts::CarryOver;
use uuid::Uuid;

pub(super) mod admission;
#[cfg(test)]
mod admission_tests;
#[cfg(test)]
mod delivery_lock_smoke;
#[cfg(test)]
pub(crate) mod fake_harness;
mod followed;
pub(crate) mod host_context;
pub(crate) mod own_words;
pub(crate) mod questions;
pub(crate) mod reader_tool;
pub(crate) mod readers;
#[cfg(test)]
mod readers_smoke;
pub(crate) mod send_lock;
#[cfg(test)]
mod send_pool_smoke;
mod speaker;
pub(crate) mod summary;
#[cfg(test)]
mod summary_smoke;
#[cfg(test)]
mod sync_order_smoke;
pub mod transcripts;
pub(crate) mod turns;
#[cfg(test)]
mod workspace_reads_smoke;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/conversations", get(list).post(create))
        .route("/api/v1/conversations/{id}", get(history))
        .route("/api/v1/conversations/{id}/metadata", get(metadata))
        .route("/api/v1/conversations/{id}/messages", post(message))
        .route(
            "/api/v1/conversations/{id}/messages/{operation}",
            get(admission::observe),
        )
        .route("/api/v1/conversations/{id}/stream", get(stream))
        .route("/api/v1/conversations/{id}/cancellation", post(cancel))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cancel {
    operation_id: String,
}

pub(crate) enum StopOutcome {
    Requested,
    Gone,
}

/// Asks the harness to cancel the conversation's running turn and the tasks it owns. A turn
/// that already ended makes this a no-op on the harness side.
pub(crate) async fn stop_turn(state: &AppState, asker: Uuid, id: Uuid) -> AppResult<StopOutcome> {
    let conversation = load(state, asker, id, "comment").await?;
    let Some(session) = conversation.session.clone() else {
        // Delivered, but no session holds it: nothing runs.
        return Ok(StopOutcome::Gone);
    };
    let request = Clients::configured(conversation.org)?
        .conversation_request(
            reqwest::Method::POST,
            &["eve", "v1", "session", session.as_str(), "cancel"],
            &conversation,
            asker,
            state.authz.external_grant_id(),
        )?
        .timeout(Duration::from_secs(20))
        .json(&json!({"tasks": true}));
    let response = request.send().await.map_err(|error| {
        tracing::warn!(conversation_id=%id, %error, "Chief cancel did not reach the harness");
        AppError::Unavailable("Chief's workspace did not receive the cancel. Cancel again.".into())
    })?;
    let status = response.status();
    // A session the harness no longer holds runs nothing either.
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(StopOutcome::Gone);
    }
    if status.is_success() {
        return Ok(StopOutcome::Requested);
    }
    tracing::warn!(conversation_id=%id, %status, "Chief cancel refused by the harness");
    Err(AppError::Unavailable(
        "Chief's workspace did not accept the cancel. Cancel again.".into(),
    ))
}

/// Stop in the Chief view: cancels the person's running ask in their own Chief conversation,
/// as `update discovery/<invocationId>/cancellation` does over MCP. A thread's conversation
/// has its own stop.
async fn cancel(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Cancel>,
) -> AppResult<Json<Value>> {
    let conversation = authorized(&state, user.user_id, id, "comment")
        .await
        .map_err(|error| match error {
            AppError::Forbidden => AppError::NotFound,
            other => other,
        })?;
    let chief: bool = sqlx::query_scalar("SELECT NOT isolated AND creation_operation NOT LIKE 'team:%' FROM agent_conversations WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    if conversation.thread.is_some() || !chief || (conversation.reader && !conversation.steers) {
        return Err(AppError::NotFound);
    }
    let asker = crate::agent_access::Grant {
        id: Uuid::nil(),
        actor_id: user.user_id,
        org_id: conversation.org,
        project_id: conversation.project.unwrap_or(conversation.org),
        client_id: "studio".into(),
    };
    super::external_agents::cancel_ask(&state, &asker, user.user_id, id, Some(&input.operation_id))
        .await
        .map(Json)
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ChiefScope {
    Personal,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    org_id: Uuid,
    thread_id: Option<Uuid>,
    project_id: Option<Uuid>,
    operation_id: String,
    scope: Option<ChiefScope>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    operation_id: String,
    text: String,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct HistoryQuery {
    before: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct StreamQuery {
    start_index: Option<i64>,
    session_id: Option<String>,
    include_tail_index: Option<u8>,
}

#[derive(Clone)]
pub struct Conversation {
    pub id: Uuid,
    pub org: Uuid,
    /// The member who started it; the agent session is theirs.
    pub creator: Uuid,
    pub thread: Option<Uuid>,
    pub project: Option<Uuid>,
    pub session: Option<String>,
    pub tenant: String,
    pub backend_project: String,
    pub application_id: String,
    pub runtime_url: String,
    pub application_revision: Option<String>,
    pub native_external_grant: Option<Uuid>,
    /// The kind of dreaming run this isolated conversation exists for, if any. Signed into
    /// the agent assertion so the agent lists only that run's tools, and no other
    /// conversation lists any run tool (`dreaming::confine` enforces the same calls).
    pub dream_run: Option<&'static str>,
    /// Present for minion-placed work: route and sign for its current generation.
    pub minion: Option<crate::team_work::minion::Route>,
    /// Opened by a member who did not start this Chief conversation ([`readers`]).
    pub reader: bool,
    /// A reader who takes part in its Slack thread, so may also send turns in it
    /// ([`readers::steers`]); a member the starter added only reads it.
    pub steers: bool,
}
impl Conversation {
    /// Whom the agent's session belongs to when `sender` sends a turn: the starter of a
    /// Chief conversation, whoever sends in it (a participant's turn also carries them as
    /// its signed speaker); the sender in a thread conversation. The agent namespaces each
    /// delivery by it.
    pub(crate) fn session_actor(&self, sender: Uuid) -> Uuid {
        if self.thread.is_none() {
            self.creator
        } else {
            sender
        }
    }

    /// Whether a thread's page shows it, and not Chief's own page.
    fn on_thread(&self) -> bool {
        self.thread.is_some_and(|thread| thread != self.org)
    }

    fn projection(&self) -> Value {
        let scope = match self.thread {
            None => Some("personal"),
            _ => None,
        };
        json!({"id":self.id,"orgId":self.org,"threadId":self.thread,"projectId":self.project,"scope":scope,"agentSessionId":self.session,"applicationId":self.application_id,"applicationRevision":self.application_revision,"access":match (self.reader, self.steers) {
            (false, _) => "owner",
            (true, true) => "participant",
            (true, false) => "reader",
        }})
    }
}
pub async fn load(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    action: &str,
) -> AppResult<Conversation> {
    let mut conversation = authorized(state, actor, id, action).await?;
    conversation.minion = route(state, id, action == "comment", true).await?;
    transcripts::recover_workspace_session(state, &mut conversation, actor).await?;
    Ok(conversation)
}
/// [`load`] for Studio's background copies and a viewer's event stream: neither
/// demands diagnostic compute nor refreshes an active workspace's quiet clock.
pub(crate) async fn load_without_activity(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    action: &str,
) -> AppResult<Conversation> {
    let mut conversation = authorized(state, actor, id, action).await?;
    conversation.minion = route(state, id, false, false).await?;
    transcripts::recover_workspace_session(state, &mut conversation, actor).await?;
    Ok(conversation)
}
/// [`load`] for the read that an open page repeats, with what the page may follow now
/// ([`thread_agent`]; `None` on Chief's own page). A thread names its conversation also while
/// the agent sleeps, so on a thread this read neither wakes a workspace nor counts as its use:
/// an open tab would keep it on. Without an agent to follow the conversation has no route, and
/// the caller answers from Studio's records. Chief's own page asks for Chief, as [`load`] does.
pub(crate) async fn load_for_page(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
) -> AppResult<(Conversation, Option<PageAgent>)> {
    let mut conversation = authorized(state, actor, id, "read").await?;
    let agent = if conversation.on_thread() {
        let (agent, route) = thread_agent(state, id).await?;
        conversation.minion = route;
        if !agent.live {
            return Ok((conversation, Some(agent)));
        }
        Some(agent)
    } else {
        conversation.minion = route(state, id, false, true).await?;
        None
    };
    transcripts::recover_workspace_session(state, &mut conversation, actor).await?;
    Ok((conversation, agent))
}

/// Whether an open thread page can follow the conversation's agent now. While it cannot, only
/// Studio's copy can change, and `stored_through` says how far that goes: a page that has read
/// so far has nothing to ask for.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageAgent {
    /// The page may show several conversations; this one is meant.
    id: Uuid,
    pub(crate) live: bool,
    stored_through: Option<String>,
}

/// Finds the agent of a thread's conversation without waking it. The caller has authorized
/// the reader.
async fn thread_agent(
    state: &AppState,
    id: Uuid,
) -> AppResult<(PageAgent, Option<crate::team_work::minion::Route>)> {
    let found = match route(state, id, false, false).await {
        Ok(route) => Some(route),
        // Asleep, starting, lost, unable to start, or in an archived project.
        Err(AppError::Unavailable(_) | AppError::WorkspaceStartFailed(_) | AppError::Forbidden) => {
            None
        }
        Err(error) => return Err(error),
    };
    let live = found.is_some();
    let stored_through = if live {
        None
    } else {
        transcripts::stored_through(&state.pool, id).await?
    };
    Ok((
        PageAgent {
            id,
            live,
            stored_through,
        },
        found.flatten(),
    ))
}
/// The sandbox route of a minion-placed conversation: its thread minion, else its
/// project's team workspace. The binding and key are those of the current generation.
async fn route(
    state: &AppState,
    id: Uuid,
    demand: bool,
    activity: bool,
) -> AppResult<Option<crate::team_work::minion::Route>> {
    Ok(match crate::team_work::minion::route(state, id).await? {
        Some(route) => Some(route),
        None if demand => crate::team_work::workspace::route(state, id).await?,
        None if activity => crate::team_work::workspace::read_route(state, id).await?,
        None => crate::team_work::workspace::route_without_activity(state, id).await?,
    })
}

/// The access checks of `load` without a route to the agent: for reads Studio serves
/// from its own records, which a starting, recovering or sleeping workspace must not
/// hide. Never use the result to contact the agent.
/// Authorize persisted metadata without resolving or refreshing the runtime route.
pub(crate) async fn authorized(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    action: &str,
) -> AppResult<Conversation> {
    let row=sqlx::query("SELECT c.id,c.org_id,c.creator_id,c.thread_id,c.project_id,c.harness_session_id,c.isolated,c.creation_operation,c.application_id,c.runtime_url,c.application_revision,c.execution_tenant,c.execution_project,p.backend_tenant_id,p.backend_project_id,b.external_grant_id AS native_external_grant,b.root_session_id AS native_external_root,b.actor_id AS native_external_actor FROM agent_conversations c LEFT JOIN projects p ON p.id=c.project_id AND p.org_id=c.org_id LEFT JOIN intelligence_external_native_sessions b ON b.conversation_id=c.id WHERE c.id=$1").bind(id).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let org = row.get("org_id");
    let creator: Uuid = row.get("creator_id");
    let thread: Option<Uuid> = row.get("thread_id");
    // Chief belongs to its user. Team participation belongs to thread conversations. One
    // started in a shared Slack conversation, or shared by its starter, its other members
    // may read and message (`readers`): each message is a turn that acts with its sender's
    // own permissions. Each sender may stop their own turn.
    let reader = (thread.is_none() || thread == Some(org)) && creator != actor;
    let mut steers = false;
    if reader {
        if !matches!(action, "read" | "comment") || thread == Some(org) {
            return Err(AppError::Forbidden);
        }
        // Anyone who may open it reads it; only a member of its Slack thread, whose
        // messages carry their name, sends turns in it. A member the starter added reads.
        let project = row.get("project_id");
        steers = readers::steers(state, actor, org, id, project)
            .await?
            .is_ok();
        let allowed = steers
            || (action == "read"
                && readers::access(state, actor, org, id, project)
                    .await?
                    .is_ok());
        if !allowed {
            return Err(AppError::Forbidden);
        }
    }
    // Shared participation never grants access to the coordinating transcript.
    if let Some(owner) =
        sqlx::query_scalar::<_, Uuid>("SELECT actor_id FROM team_work WHERE conversation_id=$1")
            .bind(id)
            .fetch_optional(&state.pool)
            .await?
        && owner != actor
    {
        return Err(AppError::Forbidden);
    }
    // A reader holds no grant on the private conversation: `readers` stood in for it.
    if !reader {
        state.authz.check(actor, org, id, action).await?;
    }
    if thread == Some(org) {
        make_chief_private(state, actor, org, id).await?;
    }
    let native_external_grant: Option<Uuid> = row.get("native_external_grant");
    if let Some(grant) = native_external_grant {
        if row.get::<Uuid, _>("native_external_actor") != actor
            || state
                .authz
                .external_grant_id()
                .is_some_and(|caller_grant| caller_grant != grant)
        {
            return Err(AppError::Forbidden);
        }
        crate::intelligence::external_native::validate_binding(
            state,
            id,
            &row.get::<String, _>("native_external_root"),
            Some(grant),
            actor,
            org,
        )
        .await?;
    }
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT request->'provenance'->>'sourceId' FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' AND request->'provenance'->>'sourceId' IS NOT NULL",
    )
    .bind(org)
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    if !sources.is_empty() {
        let unique: Vec<Uuid> = sources
            .into_iter()
            .map(|source| source.parse::<Uuid>().map_err(|_| AppError::Forbidden))
            .collect::<AppResult<std::collections::HashSet<_>>>()?
            .into_iter()
            .collect();
        for chunk in unique.chunks(500) {
            let visible = state
                .authz
                .filter_visible(actor, org, chunk.to_vec(), "read")
                .await?;
            if visible.len() != chunk.len() {
                return Err(AppError::Forbidden);
            }
        }
    }
    crate::intelligence::sources::revalidate_conversation(state, actor, id).await?;
    let application_id: String = row.get("application_id");
    let (tenant, backend_project) = if application_id == "branch-agent" {
        super::required_project_binding(
            row.get("backend_tenant_id"),
            row.get("backend_project_id"),
        )?
    } else {
        super::required_project_binding(row.get("execution_tenant"), row.get("execution_project"))?
    };
    let runtime_url = match row.get::<Option<String>, _>("runtime_url") {
        Some(runtime) => runtime,
        None if application_id == "branch-agent" => {
            let runtime = Clients::configured(org)?.harness.to_string();
            // Pin legacy history before an operator configures a different default.
            sqlx::query(
                "UPDATE agent_conversations SET runtime_url=$2 WHERE id=$1 AND runtime_url IS NULL",
            )
            .bind(id)
            .bind(&runtime)
            .execute(&state.pool)
            .await?;
            runtime
        }
        None => {
            return Err(AppError::Unavailable(
                "Conversation runtime is unavailable.".into(),
            ));
        }
    };
    Ok(Conversation {
        id,
        org,
        creator,
        thread: thread.filter(|thread| *thread != org),
        project: row.get("project_id"),
        session: row.get("harness_session_id"),
        tenant,
        backend_project,
        application_id,
        runtime_url,
        application_revision: row.get("application_revision"),
        native_external_grant,
        dream_run: dream_run(
            row.get("isolated"),
            row.get::<Option<String>, _>("creation_operation")
                .as_deref(),
        ),
        minion: None,
        reader,
        steers,
    })
}

/// The dreaming run an isolated conversation was created for, named by its creation
/// operation. Only Studio's background dreaming creates these conversations.
pub(crate) fn dream_run(isolated: bool, operation: Option<&str>) -> Option<&'static str> {
    let operation = operation.filter(|_| isolated)?;
    if operation.starts_with("memory-dream:") {
        Some("memory")
    } else if operation.starts_with(crate::vocabulary::dreaming::RUN_PREFIX) {
        Some("vocabulary")
    } else if operation.starts_with(crate::knowledge_files::maintenance::RUN_PREFIX) {
        Some("knowledge")
    } else if operation.starts_with(crate::signal_discovery::CONVERSATION_PREFIX) {
        Some("signals")
    } else {
        None
    }
}
/// Convert the former organization-level Chief chat on first authorized use. Its
/// transcript and runtime identity stay intact; the normal owner grants retain
/// their parent-policy lineage and shared access is removed atomically.
async fn make_chief_private(state: &AppState, actor: Uuid, org: Uuid, id: Uuid) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let thread: Option<Uuid> =
        sqlx::query_scalar("SELECT thread_id FROM agent_conversations WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if thread == Some(org) {
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, id, actor)
            .await?;
        sqlx::query("UPDATE authz_grants SET expires_at=LEAST(coalesce(expires_at,now()),now()) WHERE org_id=$1 AND resource_id=$2 AND (subject_type<>'user' OR subject_id<>$3)")
            .bind(org).bind(id).bind(actor).execute(&mut *tx).await?;
        sqlx::query("UPDATE resources SET private=true,updated_at=now(),version=version+1 WHERE org_id=$1 AND id=$2")
            .bind(org).bind(id).execute(&mut *tx).await?;
        sqlx::query("UPDATE agent_conversations SET thread_id=NULL WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        crate::authz::Authorization::bump_in_tx(
            &mut tx,
            org,
            actor,
            id,
            "conversation.private",
            json!({}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListQuery {
    org_id: Uuid,
    #[serde(default)]
    personal: Option<bool>,
    #[serde(default)]
    chief: Option<bool>,
    /// With `chief`: only the person's Chief sessions in this project.
    #[serde(default)]
    project_id: Option<Uuid>,
    /// With `chief` and `projectId`: words the title, first ask or outputs must all contain.
    #[serde(default)]
    q: Option<String>,
    /// With `chief` and `projectId`: only conversations a question waits in.
    #[serde(default)]
    waiting: Option<bool>,
}
async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    // Chief's own list: stored titles, who started each conversation and what it produced.
    if let (Some(true), Some(project)) = (query.chief, query.project_id) {
        let filter = summary::Filter {
            words: summary::Filter::words(query.q.as_deref()),
            started_by: None,
            waiting: query.waiting == Some(true),
            limit: 100,
        };
        crate::intelligence::presentation::end_stale_questions(&state, user.user_id, query.org_id)
            .await;
        let items = summary::list(
            &state.pool,
            query.org_id,
            project,
            user.user_id,
            &filter,
            state.config.origin(),
        )
        .await?;
        let rows: Vec<Value> = items
            .into_iter()
            .map(|mut item| {
                item["id"] = item["invocationId"].clone();
                item["orgId"] = json!(query.org_id);
                item["projectId"] = json!(project);
                item["scope"] = json!("personal");
                item
            })
            .collect();
        return Ok(Json(json!(rows)));
    }
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT c.id FROM agent_conversations c WHERE c.org_id=$1 AND ($3::boolean IS DISTINCT FROM true OR (c.creator_id=$2 AND c.thread_id IS NULL)) AND ($4::boolean IS DISTINCT FROM true OR (c.creator_id=$2 AND c.thread_id IS NULL AND NOT c.isolated AND c.project_id IS NOT NULL AND ($5::uuid IS NULL OR c.project_id=$5))) AND authz_permission_valid(c.org_id,$2,c.id,'read',false,ARRAY[]::uuid[]) ORDER BY c.created_at DESC,c.id LIMIT 100").bind(query.org_id).bind(user.user_id).bind(query.personal).bind(query.chief).bind(query.project_id).fetch_all(&state.pool).await?;
    let mut visible = Vec::new();
    for id in ids {
        match authorized(&state, user.user_id, id, "read").await {
            Ok(conversation) => {
                let row=sqlx::query("SELECT c.created_at,COALESCE(t.title,(SELECT left(b.request->>'text',85) FROM backend_operations b WHERE b.resource_id=c.id AND b.org_id=c.org_id AND b.action='agent_message' AND b.actor_id=c.creator_id AND b.request->>'sourceKind'='human' AND b.request->'provenance' IS NULL ORDER BY b.updated_at,b.operation_id LIMIT 1),'New conversation') AS title FROM agent_conversations c LEFT JOIN workspace_threads t ON t.id=c.thread_id WHERE c.id=$1").bind(id).fetch_one(&state.pool).await?;
                let mut projection = conversation.projection();
                projection["title"] = json!(row.get::<String, _>("title"));
                projection["createdAt"] =
                    json!(row.get::<chrono::DateTime<chrono::Utc>, _>("created_at"));
                visible.push(projection);
            }
            Err(AppError::Forbidden | AppError::NotFound | AppError::Unauthorized) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Json(json!(visible)))
}

async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Create>,
) -> AppResult<Json<Value>> {
    if input.thread_id == Some(input.org_id) {
        return Err(AppError::Invalid(
            "Chief conversations are private; use a thread for team work.".into(),
        ));
    }
    let id = match input.scope {
        Some(scope) => create_chief(&state, user.user_id, &input, scope).await?,
        None => {
            ensure(
                &state,
                user.user_id,
                input.org_id,
                input.thread_id,
                input.project_id,
                &input.operation_id,
            )
            .await?
        }
    };
    let conversation = authorized(&state, user.user_id, id, "read").await?;
    if let Some(project) = conversation.project.filter(|_| input.scope.is_some())
        && !crate::team_work::workspace::placed(&state, id).await?
    {
        // Request Chief's workspace while opening the conversation, before its first
        // message. The project sweep retries registration failures independently.
        if let Err(error) = crate::team_work::workspace::ensure(&state, project).await {
            tracing::warn!(%project, %error, "Chief workspace request pending");
        }
    }
    Ok(Json(conversation.projection()))
}
async fn create_chief(
    state: &AppState,
    actor: Uuid,
    input: &Create,
    scope: ChiefScope,
) -> AppResult<Uuid> {
    // A Chief session is the person's own, in the project they chose: it runs in that
    // project's workspace sandbox with its files. There are no organization-level sessions.
    let Some(project) = input.project_id.filter(|_| input.thread_id.is_none()) else {
        return Err(AppError::Invalid(
            "Choose the project for this Chief session, without a thread.".into(),
        ));
    };
    operations::validate_operation(&input.operation_id)?;
    let ChiefScope::Personal = scope;
    let thread = None;
    let project = Some(project);
    let previous:Option<Uuid>=sqlx::query_scalar("SELECT id FROM agent_conversations WHERE org_id=$1 AND creator_id=$2 AND creation_operation=$3").bind(input.org_id).bind(actor).bind(&input.operation_id).fetch_optional(&state.pool).await?;
    if let Some(id) = previous {
        let previous = authorized(state, actor, id, "comment").await?;
        if previous.thread != thread || previous.project != project {
            return Err(AppError::Conflict(
                "This operation already identifies a different conversation scope.".into(),
            ));
        }
        return Ok(id);
    }
    ensure(
        state,
        actor,
        input.org_id,
        None,
        project,
        &input.operation_id,
    )
    .await
}
pub async fn ensure(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Option<Uuid>,
    project: Option<Uuid>,
    operation: &str,
) -> AppResult<Uuid> {
    ensure_internal(state, actor, org, thread, project, operation, false).await
}
pub async fn ensure_isolated(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    resource: Option<Uuid>,
    project: Option<Uuid>,
    operation: &str,
) -> AppResult<Uuid> {
    ensure_internal(state, actor, org, resource, project, operation, true).await
}
async fn ensure_internal(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Option<Uuid>,
    project: Option<Uuid>,
    operation: &str,
    isolated: bool,
) -> AppResult<Uuid> {
    operations::validate_operation(operation)?;
    // Every agent conversation runs in a project's workspace or for a thread; nothing runs
    // at organization level.
    if thread.is_none() && project.is_none() {
        return Err(AppError::Invalid(
            "An agent conversation belongs to a project or a thread.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "studio-conversation:{org}:{actor}:{}",
            thread
                .map(|x| x.to_string())
                .unwrap_or_else(|| operation.into())
        ))
        .execute(&mut *tx)
        .await?;
    if let Some(thread) = thread {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, thread, "comment")
            .await?;
    } else {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.user_id=$2 AND m.active AND u.active AND authz_member_valid($1,$2))",
        )
        .bind(org)
        .bind(actor)
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Err(AppError::Forbidden);
        }
    }
    let previous = if let Some(thread) = thread.filter(|_| !isolated) {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM agent_conversations WHERE org_id=$1 AND thread_id=$2 AND NOT isolated",
        )
        .bind(org)
        .bind(thread)
        .fetch_optional(&mut *tx)
        .await?
    } else {
        sqlx::query_scalar::<_,Uuid>("SELECT id FROM agent_conversations WHERE org_id=$1 AND creator_id=$2 AND creation_operation=$3 AND isolated=$4").bind(org).bind(actor).bind(operation).bind(isolated).fetch_optional(&mut *tx).await?
    };
    if let Some(id) = previous {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, id, "comment")
            .await?;
        tx.commit().await?;
        return Ok(id);
    }
    let project = match (project, thread) {
        (Some(project), _) => Some(project),
        (None, Some(resource)) => {
            sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT project_id FROM resources WHERE org_id=$1 AND id=$2",
            )
            .bind(org)
            .bind(resource)
            .fetch_one(&mut *tx)
            .await?
        }
        (None, None) => None,
    };
    // An isolated child inherits its already-authorized parent.
    if let Some(project) = project.filter(|_| !isolated || thread.is_none()) {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, project, "read")
            .await?;
    }
    let execution = super::clients::organization_execution(org)?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$4,'conversation',$5,$6)").bind(id).bind(org).bind(project).bind(thread.or(Some(org))).bind(thread.is_none()).bind(actor).execute(&mut *tx).await?;
    if thread.is_none() {
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, id, actor)
            .await?;
    }
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id,runtime_url,application_revision,execution_tenant,execution_project,isolated) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)").bind(id).bind(org).bind(thread).bind(project).bind(actor).bind(operation).bind(execution.application_id).bind(execution.runtime_url).bind(execution.revision).bind(execution.tenant_id).bind(execution.project_id).bind(isolated).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(id)
}
/// The sender's name when the Chief conversation `id` came from a Slack channel thread
/// whose app is still connected (`readers`); `None` for any other conversation.
pub(crate) async fn from_slack_thread(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT u.name FROM chat_ask_origins o JOIN chat_installs i ON i.id=o.install_id AND i.revoked_at IS NULL JOIN users u ON u.id=$2 WHERE o.agent_conversation_id=$1 AND o.continued_elsewhere_at IS NULL AND btrim(u.name)<>''",
    )
    .bind(id)
    .bind(actor)
    .fetch_optional(&state.pool)
    .await?)
}

async fn starter(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_conversations WHERE id=$1 AND creator_id=$2)",
    )
    .bind(id)
    .bind(actor)
    .fetch_one(&state.pool)
    .await?)
}

async fn message(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(input): Json<Message>,
) -> AppResult<Response> {
    let started = std::time::Instant::now();
    // A conversation from a Slack channel thread stays that thread's: a message typed here
    // reaches Chief as `Name: words`, as one sent there does, and the answer goes back to
    // the thread too (`chat::worker::follow_hamster_turn`).
    let slack = from_slack_thread(&state, user.user_id, id).await?;
    let (text, chat) = match &slack {
        Some(speaker) => (
            crate::chat::addressee::said(speaker, &input.text, &[]),
            Some(json!({"place":"hamster","speaker":speaker})),
        ),
        None => (input.text.clone(), None),
    };
    let input = Message {
        operation_id: input.operation_id,
        text,
    };
    // A participant's turn is sent at once (`send`); browser admission queues only the
    // starter's own messages.
    let participant = slack.is_some() && !starter(&state, user.user_id, id).await?;
    let result = if admission::requested(&headers) && !participant {
        admission::accept(&state, user.user_id, id, &input, chat.as_ref()).await
    } else {
        send_scoped(
            &state,
            user.user_id,
            id,
            &input.operation_id,
            &input.text,
            &[],
            &[],
            None,
            MessageOrigin::Ordinary("human"),
            chat.as_ref(),
        )
        .await
        .map(|value| Json(value).into_response())
    };
    // The message is already with Chief: a failure to follow its answer into the Slack
    // thread is logged, never reported as a failed send.
    if slack.is_some()
        && result.is_ok()
        && let Err(error) =
            crate::chat::worker::follow_hamster_turn(&state, id, &input.operation_id).await
    {
        tracing::warn!(%error, conversation = %id, operation = %input.operation_id, "the answer to a Hamster message will not post in its Slack thread");
    }
    if crate::tenant_activity::admitted(&result) {
        let state = state.clone();
        let actor = user.user_id;
        let operation_id = input.operation_id.clone();
        tokio::spawn(async move {
            crate::tenant_activity::ui_message(&state, actor, id, &operation_id, true).await;
        });
    }
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let error_code = result
        .as_ref()
        .err()
        .map(|err| studio_core::onboarding::classify_error(err).1)
        .unwrap_or("");
    tracing::info!(target: "studio::timing", phase="message_admitted", conversation_id=%id,
        user_id=%user.user_id, operation_id=%input.operation_id, success=result.is_ok(),
        error_code, elapsed_ms);
    if let Err(error) = &result {
        let (outcome, code) = studio_core::onboarding::classify_error(error);
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.first_work",
            channel = "browser",
            work_kind = "chief_message",
            user_id = %user.user_id,
            conversation_id = %id,
            outcome,
            error_code = code,
            latency_ms = started.elapsed().as_millis() as u64,
            "Chief message admission rejected"
        );
    } else {
        tracing::info!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.first_work",
            channel = "browser",
            work_kind = "chief_message",
            user_id = %user.user_id,
            conversation_id = %id,
            outcome = "ok",
            latency_ms = started.elapsed().as_millis() as u64,
            "Chief message admitted"
        );
    }
    result
}
pub async fn send(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    operation: &str,
    text: &str,
) -> AppResult<Value> {
    send_with_provenance(state, actor, id, operation, text, &[], &[], None).await
}
/// `files` are Eve message parts sent after `text`; `file_ids` name the message's own
/// attachments so a replay with different files is refused.
pub(super) async fn send_with_provenance(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    operation: &str,
    text: &str,
    files: &[Value],
    file_ids: &[Uuid],
    provenance: Option<&Value>,
) -> AppResult<Value> {
    let origin = member_origin(state);
    send_scoped(
        state, actor, id, operation, text, files, file_ids, provenance, origin, None,
    )
    .await
}

fn member_origin(state: &AppState) -> MessageOrigin {
    MessageOrigin::Ordinary(if state.authz.external_grant_id().is_some() {
        "external_agent"
    } else {
        "human"
    })
}

/// [`send`] for a message that failed, with the `chat` facts its first send recorded.
pub(crate) async fn resend(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    operation: &str,
    text: &str,
    chat: Option<&Value>,
) -> AppResult<Value> {
    let origin = member_origin(state);
    send_scoped(
        state,
        actor,
        id,
        operation,
        text,
        &[],
        &[],
        None,
        origin,
        chat,
    )
    .await
}

/// A chat app's message: as [`send_with_provenance`] for an external agent, with `chat`
/// (`{"place","speaker"}`) saying where it came from (`host_context::message`).
pub(crate) async fn send_chat(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    operation: &str,
    text: &str,
    files: &[Value],
    file_ids: &[Uuid],
    chat: &Value,
) -> AppResult<Value> {
    send_scoped(
        state,
        actor,
        id,
        operation,
        text,
        files,
        file_ids,
        None,
        MessageOrigin::Ordinary("external_agent"),
        Some(chat),
    )
    .await
}
/// A System-authored task message (for example a private dreaming run). Its source
/// kind is never `human`, so it can neither prove an explicit preference nor become
/// memory evidence.
pub(crate) async fn send_system(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    operation: &str,
    text: &str,
) -> AppResult<Value> {
    send_scoped(
        state,
        actor,
        id,
        operation,
        text,
        &[],
        &[],
        None,
        MessageOrigin::Ordinary("system"),
        None,
    )
    .await
}
pub(crate) async fn send_team(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    operation: &str,
    text: &str,
) -> AppResult<Value> {
    send_scoped(
        state,
        actor,
        id,
        operation,
        text,
        &[],
        &[],
        None,
        MessageOrigin::Team,
        None,
    )
    .await
}
/// What System's approval of a delivery session's token-limit request did.
pub(crate) enum Continuation {
    /// The session took the approval.
    Approved,
    /// The session had ended: its transcript is kept and its generation ended here, so the
    /// thread's next delivery opens a new session seeded with it.
    SessionEnded(String),
}
/// Approves the harness's pending token-limit request on a delivery thread's own
/// conversation, with the same authority that delivers its messages. Only an exact
/// harness-minted request of the current session is answered.
pub(crate) async fn continue_team_session(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    request: &Value,
) -> AppResult<Continuation> {
    let conversation = load(state, actor, id, "comment").await?;
    // Reconciliation already checked the request's shape against the history's session.
    // A failure here means the session ended or was replaced since that read: the next
    // pass reads the new state instead of blocking the thread.
    let session = conversation
        .session
        .as_deref()
        .filter(|session| {
            crate::intelligence::presentation::canonical_session_limit(request, session)
        })
        .ok_or_else(|| AppError::Conflict("The delivery session changed.".into()))?;
    let request_id = request["requestId"].as_str().unwrap_or_default();
    // One delivery ID per request: a lost response is replayed, never granted twice.
    let delivery = format!(
        "team-limit:{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(request_id.as_bytes())
    );
    let receipt = match json_response(
        Clients::configured(conversation.org)?
            .conversation_request(
                reqwest::Method::POST,
                &["eve", "v1", "session", session],
                &conversation,
                actor,
                state.authz.external_grant_id(),
            )?
            .json(&json!({"deliveryId":delivery,"inputResponses":[{"requestId":request_id,"optionId":"continue"}]}))
            .send()
            .await,
    )
    .await
    {
        // The session ended, so it can take no approval. Keep its transcript and end it as a
        // message does; the caller queues the work's continuation for a new session.
        Err(AppError::AgentSessionEnded) => {
            transcripts::sync(state, &conversation, actor).await?;
            let ended = transcripts::SESSION_ENDED;
            transcripts::end_refused(&state.pool, &conversation, session, ended).await?;
            return Ok(Continuation::SessionEnded(session.to_owned()));
        }
        other => other?,
    };
    if receipt["sessionId"].as_str() != Some(session) {
        return Err(AppError::Unavailable(
            "The harness did not confirm the delivery session.".into(),
        ));
    }
    Ok(Continuation::Approved)
}
enum MessageOrigin {
    Ordinary(&'static str),
    Team,
}
/// The longest message a conversation takes, from a person, an agent or a thread start Studio
/// built.
pub(crate) const MESSAGE_MAX: usize = 32_000;

/// `value` with every object's keys in the order Postgres `jsonb` keeps them (shorter
/// first, then bytewise). A message's request is hashed as Studio built it and hashed again
/// from its stored copy when a queued send is dispatched (`admission::dispatch_one`), so
/// the two must serialize alike: `{"chat","text","sourceKind"}`, not `"chat"` last.
pub(crate) fn stored_order(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, stored_order(value)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(stored_order).collect()),
        other => other,
    }
}

async fn send_scoped(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    operation: &str,
    text: &str,
    files: &[Value],
    file_ids: &[Uuid],
    provenance: Option<&Value>,
    origin: MessageOrigin,
    chat: Option<&Value>,
) -> AppResult<Value> {
    if !matches!(origin, MessageOrigin::Team) {
        let managed: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE conversation_id=$1)")
                .bind(id)
                .fetch_one(&state.pool)
                .await?;
        if managed {
            return Err(AppError::Conflict(
                "Send continuing team work through its shared thread.".into(),
            ));
        }
    }
    if (text.trim().is_empty() && files.is_empty()) || text.len() > MESSAGE_MAX {
        return Err(AppError::Invalid(
            "Enter a message of at most 32,000 bytes.".into(),
        ));
    }
    let wait = agent_wait(&origin);
    // A person's words, typed or relayed by their own agent over MCP: vocabulary evidence.
    let personal = matches!(origin, MessageOrigin::Ordinary("human" | "external_agent"));
    let source_kind = match origin {
        MessageOrigin::Ordinary(kind) => kind,
        MessageOrigin::Team => "external_agent",
    };
    let conversation = authorized(state, actor, id, "comment").await?;
    if matches!(conversation.dream_run, Some("signals" | "knowledge")) && source_kind != "system" {
        return Err(AppError::Forbidden);
    }
    // A follow-up carries the conversation on: its ended questions leave the person's list.
    questions::clear_on_reply(&state.pool, id, actor).await?;
    let mut payload = json!({"text":text,"sourceKind":source_kind});
    if let Some(provenance) = provenance {
        payload["provenance"] = provenance.clone();
    }
    // Where a chat app's message came from, kept beside the words for the send (and a queued
    // send) to tell the agent as host context.
    if let Some(chat) = chat {
        payload["chat"] = chat.clone();
    }
    if !file_ids.is_empty() {
        payload["attachments"] = json!(file_ids);
    }
    let mut payload = stored_order(payload);
    // Requests reserved before the source-kind migration must reconcile with
    // their original hash. They cannot later prove an explicit human preference.
    let previous:Option<Value>=sqlx::query_scalar("SELECT request FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND resource_id=$4 AND action='agent_message'").bind(conversation.org).bind(actor).bind(operation).bind(id).fetch_optional(&state.pool).await?;
    let legacy_reservation = previous
        .as_ref()
        .is_some_and(|request| request.get("sourceKind").is_none());
    if legacy_reservation {
        payload.as_object_mut().unwrap().remove("sourceKind");
    }
    let lease = match operations::begin(
        state,
        conversation.org,
        id,
        actor,
        operation,
        "agent_message",
        &payload,
    )
    .await?
    {
        operations::Reservation::Complete(receipt) => return Ok(receipt),
        operations::Reservation::Held(lease) => lease,
    };
    let mut unrouted = false;
    let result = async {
        let routed = match load(state, actor, id, "comment").await {
            Ok(routed) => routed,
            Err(AppError::WorkspaceStartFailed(_)) if !lease.was_pending() => {
                return Err(AppError::Unavailable(
                    "The workspace failed to start. Delivery is still uncertain; retry with the same operation ID.".into(),
                ));
            }
            Err(error) => {
                unrouted = true;
                return Err(error);
            }
        };
        let message = message_body(text, files);
        send_upstream(
            state,
            actor,
            &routed,
            operation,
            &message,
            provenance,
            source_kind,
            legacy_reservation,
            Sending {
                dispatch: operations::Dispatch::Direct,
                wait,
            },
        )
        .await
    }
    .await;
    // A starting workspace refused this attempt before any send, so an ask no attempt ever
    // sent stays `pending`, never uncertain (`admission::queue_ask`).
    if unrouted
        && lease.was_pending()
        && result.as_ref().is_err_and(|error| {
            matches!(error, AppError::Unavailable(_))
                && crate::team_work::workspace::is_starting(error)
        })
    {
        operations::finish_as(
            state,
            conversation.org,
            actor,
            operation,
            &lease,
            "pending",
            None,
        )
        .await?;
    } else {
        operations::finish(state, conversation.org, actor, operation, &lease, &result).await?;
    }
    if result.is_ok()
        && provenance.is_none()
        && let Some(words) = own_words::evidence(text, chat, operation)
    {
        let (org, words) = (conversation.org, words.as_str());
        tokio::join!(
            async {
                if source_kind == "human" {
                    crate::intelligence::memory::evidence::capture_message(
                        state, org, actor, id, operation, words,
                    )
                    .await;
                }
            },
            async {
                if personal {
                    crate::vocabulary::evidence::capture_message(
                        state, org, actor, id, operation, words,
                    )
                    .await;
                }
            },
        );
    }
    result
}
/// Result of one delivery attempt to the harness.
enum Upstream {
    Sent(Value),
    /// The runtime session cannot accept another turn; the conversation stays durable. `ended`:
    /// this attempt ended its generation. Not when another message or a reader ended it first, or
    /// confirmed it on another binding.
    SessionUnavailable {
        ended: bool,
    },
    /// The route did not verify Studio's signature; nothing was delivered.
    Unverified,
    /// The agent did not receive the request; nothing was delivered.
    Unreached,
    /// The request was sent and no response arrived; the agent may have the message.
    Lost,
}

/// Who waits for an agent that a message did not reach. A caller that is waiting for the
/// answer (a member, an agent host) gets the shared wait here. Team deliveries and
/// Studio's own messages already sit in a durable queue that sends them again, so they
/// are not also held here: one unreachable agent would stall every other delivery.
fn agent_wait(origin: &MessageOrigin) -> Option<Wait> {
    match origin {
        MessageOrigin::Team | MessageOrigin::Ordinary("system") => None,
        MessageOrigin::Ordinary(_) => Some(Wait::CALLER),
    }
}

/// How one message is dispatched, and who waits for an agent it did not reach.
#[derive(Clone, Copy)]
struct Sending {
    dispatch: operations::Dispatch,
    /// `None` when a durable queue sends the message again; see [`agent_wait`].
    wait: Option<Wait>,
}

/// Sends one message, with the session and route repairs a first attempt can need.
///
/// With `wait`, an agent that is restarting or being replaced is waited out: a request
/// that found no agent, or whose response was lost, is sent again after a pause. Every
/// send carries its delivery or operation ID, so the agent accepts a repeat once. Each
/// attempt runs in its own transaction, so the wait holds no lock.
async fn send_upstream(
    state: &AppState,
    actor: Uuid,
    conversation: &Conversation,
    operation: &str,
    message: &Value,
    provenance: Option<&Value>,
    source_kind: &str,
    legacy_reservation: bool,
    sending: Sending,
) -> AppResult<Value> {
    let Sending { dispatch, wait } = sending;
    let mut conversation = conversation.clone();
    let (mut restored, mut overtaken, mut rerouted) = (false, false, false);
    let mut backoff = wait.map(Backoff::start);
    loop {
        // A participant's turn goes only to an agent that acts on it as them (`speaker`),
        // asked again for each attempt: a restored session or a new route may reach another
        // agent. An agent that does not answer yet is waited for like an unreached delivery.
        if conversation.reader {
            match speaker::ensure(
                &state.pool,
                &Clients::configured(conversation.org)?,
                &conversation,
            )
            .await
            {
                Ok(()) => {}
                Err(AppError::AgentUnreachable) => {
                    let waited = match backoff.as_mut() {
                        Some(backoff) => backoff.pause().await,
                        None => false,
                    };
                    if !waited {
                        return Err(AppError::AgentUnreachable);
                    }
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        let attempt = send_upstream_once(
            state,
            actor,
            &conversation,
            operation,
            message,
            provenance,
            source_kind,
            legacy_reservation,
            dispatch,
        );
        match attempt.await? {
            Upstream::Sent(receipt) => return Ok(receipt),
            Upstream::SessionUnavailable { ended } if !restored => {
                // The transcript is already Studio's and the old generation has ended: continue
                // the conversation on a new session seeded with its recent turns. When a reader
                // was faster, look once more at what the conversation has now.
                restored = ended || overtaken;
                overtaken = true;
            }
            Upstream::SessionUnavailable { .. } => {
                return Err(AppError::Unavailable(
                    "The agent session could not be restored; retry with the same operation ID."
                        .into(),
                ));
            }
            Upstream::Unverified => {
                reroute(state, actor, &mut conversation, rerouted).await?;
                rerouted = true;
            }
            outcome @ (Upstream::Unreached | Upstream::Lost) => {
                let waited = match backoff.as_mut() {
                    Some(backoff) => backoff.pause().await,
                    None => false,
                };
                if !waited {
                    return Err(match outcome {
                        Upstream::Unreached => AppError::AgentUnreachable,
                        _ => clients::Transport::Lost.into(),
                    });
                }
                tracing::info!(
                    conversation = %conversation.id,
                    "Agent did not answer a delivery; sending it again"
                );
            }
        }
    }
}
/// What a 401 from a route means for a request Studio signed for one binding.
#[derive(Debug, PartialEq, Eq)]
enum Unverified {
    /// The route moved to another binding since the request was signed: resend to it.
    Resend,
    /// The route moved again; nothing was delivered and the next attempt is the caller's.
    Starting,
    /// The signed binding is still the conversation's route: the refusal stands.
    Refused,
}

/// The owner's ingress and the agent behind it verify only the generation they serve,
/// and a sandbox keeps its route when it starts its next generation in place (a start,
/// reboot or wake). So a request Studio signed before that change, and sent or resent
/// after it, is answered 401 although nobody's access changed. The refusal is a
/// permission failure only while the `signed` binding is still the `current` route.
fn unverified(signed: Option<Uuid>, current: Option<Uuid>, rerouted: bool) -> Unverified {
    match (signed, current) {
        (Some(signed), Some(current)) if signed != current && !rerouted => Unverified::Resend,
        (Some(signed), Some(current)) if signed != current => Unverified::Starting,
        _ => Unverified::Refused,
    }
}

/// A route answered 401 to a request signed for `conversation`'s binding. When the route
/// has moved to another binding, take it (and the session the sandbox retained) for one
/// more attempt. Nothing was delivered, so a route that is not serving yet is a starting
/// session, never an uncertain delivery.
async fn reroute(
    state: &AppState,
    actor: Uuid,
    conversation: &mut Conversation,
    rerouted: bool,
) -> AppResult<()> {
    let signed = conversation.minion.as_ref().map(|route| route.binding);
    if signed.is_none() {
        return Err(AppError::Forbidden);
    }
    let current = match route(state, conversation.id, true, true).await {
        Err(AppError::Unavailable(_)) => return Err(AppError::AgentSessionStarting),
        other => other?,
    };
    match unverified(
        signed,
        current.as_ref().map(|route| route.binding),
        rerouted,
    ) {
        Unverified::Resend => {
            tracing::info!(
                conversation = %conversation.id,
                "Agent route changed generation during delivery; resending to the current one"
            );
            conversation.minion = current;
            match transcripts::recover_workspace_session(state, conversation, actor).await {
                Err(AppError::Unavailable(_)) => Err(AppError::AgentSessionStarting),
                other => other,
            }
        }
        Unverified::Starting => Err(AppError::AgentSessionStarting),
        Unverified::Refused => Err(AppError::Forbidden),
    }
}
/// The Eve `message`: plain text, or text then file parts when files ride along.
pub(crate) fn message_body(text: &str, files: &[Value]) -> Value {
    if files.is_empty() {
        return json!(text);
    }
    let mut parts = Vec::with_capacity(files.len() + 1);
    if !text.trim().is_empty() {
        parts.push(json!({"type":"text","text":text}));
    }
    parts.extend_from_slice(files);
    Value::Array(parts)
}
/// Check the same signed workspace generation that will receive the session POST.
/// A generation change during either request goes through the usual route repair.
async fn check_review_agent(
    clients: &Clients,
    conversation: &Conversation,
    actor: Uuid,
) -> AppResult<Option<Upstream>> {
    enum Probe {
        Version,
        Review,
        Ordinary,
    }
    let mut target = conversation.clone();
    let mut probe = Probe::Version;
    loop {
        let path: &[&str] = match probe {
            Probe::Version => &["version"],
            _ => &["eve", "v1", "info"],
        };
        let request =
            clients.conversation_request(reqwest::Method::GET, path, &target, actor, None)?;
        let (status, body) = clients::receive(request.send().await).await?;
        if status == StatusCode::UNAUTHORIZED {
            return Ok(Some(Upstream::Unverified));
        }
        if matches!(probe, Probe::Review) && status == StatusCode::FORBIDDEN {
            // A bad grant or revision also refuses the ordinary signed read.
            // Never remove the review claim from a session request.
            target.dream_run = None;
            probe = Probe::Ordinary;
            continue;
        }
        let reply = clients::interpret(status, &body)?;
        match probe {
            Probe::Version if reply["component"] == "agent" => {
                if let Some(max) = reply["interfaces"]["agent-harness"]["serves"]["max"].as_u64() {
                    return if max >= 6 {
                        Ok(None)
                    } else {
                        Err(AppError::KnowledgeReviewUnsupported)
                    };
                }
                // Shipped L4–L6 binaries return an empty interfaces map. The info
                // route verifies the same signed dream_run as session creation.
                // Its own version describes the info document, not agent-harness.
                probe = Probe::Review;
            }
            Probe::Review if reply["kind"] == "eve-agent-info" => return Ok(None),
            Probe::Ordinary if reply["kind"] == "eve-agent-info" => {
                return Err(AppError::KnowledgeReviewUnsupported);
            }
            _ => return Err(AppError::AgentUnreachable),
        }
    }
}

async fn send_upstream_once(
    state: &AppState,
    actor: Uuid,
    conversation: &Conversation,
    operation: &str,
    message: &Value,
    provenance: Option<&Value>,
    source_kind: &str,
    legacy_reservation: bool,
    dispatch: operations::Dispatch,
) -> AppResult<Upstream> {
    let clients = Clients::configured(conversation.org)?;
    // Serializes creation and delivery decisions for this conversation only. The upstream
    // delivery IDs are durable and remain unchanged after response loss or a Studio process
    // restart.
    //
    // The lock's transaction stays open while the agent is reached, which can wait for a
    // starting agent. It must not lock the organization row: revocations and model admissions
    // lock that row `FOR UPDATE`, so one waiting delivery would hold every one of them back
    // across the organization. Access is checked before dispatch; the agent's own reads and
    // model calls are checked again as they happen.
    //
    // Until the lock is released, everything here uses its connection and nothing takes one
    // from `state.pool`: sends that each hold one and need another wait for each other.
    let mut lock = SendLock::take(&state.pool, conversation.id).await?;
    // A participant holds no grant to recheck: their one participant check for this turn ran
    // as the conversation was opened for it (`authorized`, `readers`).
    if !conversation.reader {
        state
            .authz
            .check_on(
                lock.connection(),
                actor,
                conversation.org,
                conversation.id,
                "comment",
            )
            .await?;
    }
    if let Some(provenance) = provenance {
        let source = provenance["sourceId"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or(AppError::Forbidden)?;
        let destination = provenance["destinationId"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or(AppError::Forbidden)?;
        if conversation.thread != Some(destination) || provenance["deliveryId"] != operation {
            return Err(AppError::Forbidden);
        }
        state
            .authz
            .check_on(lock.connection(), actor, conversation.org, source, "read")
            .await?;
        state
            .authz
            .ensure_audience_subset_in_tx(lock.connection(), conversation.org, source, destination)
            .await?;
    }
    let uncertain:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' AND NOT(actor_id=$3 AND operation_id=$4) AND (state IN ('unknown','dispatching') OR (state='pending' AND request->>'browserAdmission'='true' AND NOT $5)))").bind(conversation.org).bind(conversation.id).bind(actor).bind(operation).bind(dispatch == operations::Dispatch::Queued).fetch_one(lock.connection()).await?;
    if uncertain {
        return Err(AppError::Conflict(
            "Reconcile the previous agent message before sending another message.".into(),
        ));
    }
    let existing: Option<String> =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(conversation.id)
            .fetch_one(lock.connection())
            .await?;
    let mut current = conversation.clone();
    if existing.is_none()
        && !legacy_reservation
        && dispatch == operations::Dispatch::Queued
        && super::current_owner::refresh_unstarted_workspace(lock.connection(), &mut current)
            .await?
    {
        lock.renew().await?;
    }
    let conversation = &current;
    let mut seed = None;
    let route = conversation.minion.as_ref().map(|r| r.binding);
    if existing.is_none()
        && conversation.dream_run == Some("knowledge")
        && let Some(retry) = check_review_agent(&clients, conversation, actor).await?
    {
        return Ok(retry);
    }
    let session = match existing {
        Some(session) => {
            let bound =
                transcripts::bind_on(lock.connection(), conversation.id, &session, route).await?;
            if bound.wrote {
                lock.renew().await?;
            }
            // A machine that slept or moved is asked for the session. One that lost it gets
            // the next generation.
            match transcripts::carry_over(state, &mut lock, conversation, actor, operation).await? {
                CarryOver::Same => Some(session),
                CarryOver::Lost(bound) => {
                    let (id, reason) = (conversation.id, transcripts::SANDBOX_REPLACED);
                    let ended =
                        transcripts::end_in(lock.connection(), id, &session, bound, reason).await?;
                    lock.release().await?;
                    if ended {
                        transcripts::report_ended(&state.pool, id, reason).await;
                    }
                    return Ok(Upstream::SessionUnavailable { ended });
                }
                CarryOver::Unverified => return Ok(Upstream::Unverified),
                CarryOver::Unreached => return Ok(Upstream::Unreached),
            }
        }
        None if legacy_reservation => None,
        None => {
            // Eve's message-free creation establishes an owned durable session but
            // starts no model turn. A lost receipt replays this exact creation key;
            // each later generation has its own key.
            let generation =
                transcripts::next_generation(lock.connection(), conversation.id).await?;
            let prewarm = if generation == 1 {
                format!("studio-prewarm:{}", conversation.id)
            } else {
                format!("studio-prewarm:{}:{generation}", conversation.id)
            };
            let warm = clients
                .conversation_request(
                    reqwest::Method::POST,
                    &["eve", "v1", "session"],
                    conversation,
                    actor,
                    state.authz.external_grant_id(),
                )?
                .json(&json!({"operationId":prewarm}));
            // Keyed by its creation operation, so a not-ready route is resent safely.
            let receipt = match deliver(warm).await? {
                Delivery::Receipt(receipt) => receipt,
                Delivery::Unverified => return Ok(Upstream::Unverified),
                Delivery::Unreached => return Ok(Upstream::Unreached),
                Delivery::Lost => return Ok(Upstream::Lost),
            };
            let session = receipt["sessionId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 256)
                .ok_or_else(|| {
                    AppError::Unavailable(
                        "The harness did not return a session binding receipt.".into(),
                    )
                })?
                .to_owned();
            // Commit the binding before sending a message so native tool resolvers
            // on another Pg connection can verify it. The conversation's send lock
            // remains held throughout dispatch.
            let updated=sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1 AND harness_session_id IS NULL").bind(conversation.id).bind(&session).execute(lock.connection()).await?.rows_affected();
            if updated != 1 {
                return Err(AppError::Conflict(
                    "Conversation session binding changed.".into(),
                ));
            }
            let bound =
                transcripts::bind_on(lock.connection(), conversation.id, &session, route).await?;
            if bound.generation > 1 {
                seed = transcripts::seed(lock.connection(), conversation.id).await?;
            }
            lock.renew().await?;
            Some(session)
        }
    };
    let segments = match &session {
        Some(session) => vec!["eve", "v1", "session", session.as_str()],
        None => vec!["eve", "v1", "session"],
    };
    let has_session = session.is_some();
    let upstream_id = format!("{}:{}", actor, operation);
    let mut thread_opening = None;
    if let Some(thread) = conversation.thread {
        // Only the original thread creation message is shared here. Documents,
        // current briefs and contextual/forwarded messages have separate scopes.
        let opening =
            crate::workspace::opening_message(lock.connection(), conversation.org, thread).await?;
        if let Some((_, opening)) = opening {
            state
                .authz
                .check_on(lock.connection(), actor, conversation.org, thread, "read")
                .await?;
            thread_opening = Some((thread, opening));
        }
    }
    let (project_directory, conversation_media) =
        if conversation.thread.is_none() && conversation.dream_run.is_none() {
            let projects = crate::intelligence::projects::directory_for_conversation(
                lock.connection(),
                conversation.org,
                actor,
                conversation.project,
                conversation.id,
                state.authz.external_grant_id(),
            )
            .await?;
            let media =
                conversation_media_entries(lock.connection(), conversation.org, conversation.id)
                    .await?;
            (projects, media)
        } else {
            (Vec::new(), Vec::new())
        };
    let stable = host_context::stable(
        actor,
        conversation.org,
        conversation.id,
        thread_opening.as_ref().map(|(t, o)| (*t, o.as_str())),
        &project_directory,
        &conversation_media,
    );
    let stable_digest = host_context::digest(&stable);
    // The session already holds this exact context unless it changed since, or this is a retry
    // of the delivery that first carried it (a retry must resend identical input).
    let delivered = match &session {
        Some(session) => {
            transcripts::delivered_context(lock.connection(), conversation.id, session).await?
        }
        None => None,
    };
    let resend = delivered
        .is_none_or(|(digest, delivery)| digest != stable_digest || delivery == upstream_id);
    let mut context = if resend { stable } else { Vec::new() };
    context.extend(seed);
    let chat_client = if source_kind == "external_agent" {
        match state.authz.external_grant_id() {
            Some(grant_id) => {
                sqlx::query_scalar::<_, String>(
                    "SELECT client_id FROM agent_connections WHERE id=$1",
                )
                .bind(grant_id)
                .fetch_optional(lock.connection())
                .await?
            }
            None => None,
        }
    } else {
        None
    };
    let chat: Option<Value> = if chat_client.is_some() || source_kind == "human" {
        sqlx::query_scalar("SELECT request->'chat' FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND resource_id=$4 AND action='agent_message'")
            .bind(conversation.org)
            .bind(actor)
            .bind(operation)
            .bind(conversation.id)
            .fetch_optional(lock.connection())
            .await?
            .flatten()
    } else {
        None
    };
    context.extend(
        crate::chat::incident_thread::host_entry(state, lock.connection(), chat.as_ref()).await?,
    );
    // Its last entry says that the ask follows, so nothing comes after it.
    context.extend(host_context::message(
        source_kind,
        chat_client.as_deref(),
        provenance,
        chat.as_ref(),
        message.as_str(),
    ));
    let mut body = json!({"message":message});
    if !context.is_empty() {
        body["context"] = json!(context);
    }
    body[if session.is_some() {
        "deliveryId"
    } else {
        "operationId"
    }] = json!(upstream_id);
    let request = clients
        .conversation_request(
            reqwest::Method::POST,
            &segments,
            conversation,
            actor,
            state.authz.external_grant_id(),
        )?
        .json(&body);
    let receipt = match deliver(request).await {
        Err(AppError::NotFound) if has_session => {
            let (session, reason) = (session.unwrap_or_default(), transcripts::SESSION_MISSING);
            let ended =
                transcripts::end_refused_in(lock.connection(), conversation, &session, reason)
                    .await?;
            lock.release().await?;
            if ended {
                transcripts::report_ended(&state.pool, conversation.id, reason).await;
            }
            return Ok(Upstream::SessionUnavailable { ended });
        }
        Err(AppError::AgentSessionEnded) if has_session => {
            // This rejection guarantees no delivery. Preserve the final transcript
            // before continuing the durable conversation with a fresh session. The copy takes
            // connections of its own, so the lock goes first. Another message may meet the
            // same ended session, or already continue in the next one, which stays active.
            lock.release().await?;
            transcripts::sync_active(state, conversation, actor).await?;
            let (session, reason) = (session.unwrap_or_default(), transcripts::SESSION_ENDED);
            let ended =
                transcripts::end_refused(&state.pool, conversation, &session, reason).await?;
            return Ok(Upstream::SessionUnavailable { ended });
        }
        other => match other? {
            Delivery::Receipt(receipt) => receipt,
            Delivery::Unverified => return Ok(Upstream::Unverified),
            Delivery::Unreached => return Ok(Upstream::Unreached),
            Delivery::Lost => return Ok(Upstream::Lost),
        },
    };
    let returned = receipt["sessionId"].as_str().ok_or_else(|| {
        AppError::Unavailable("The harness did not return a session receipt.".into())
    })?;
    if session
        .as_deref()
        .is_some_and(|session| session != returned)
    {
        return Err(AppError::Unavailable(
            "The harness returned a different session identity.".into(),
        ));
    }
    if session.is_none() {
        sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1 AND harness_session_id IS NULL").bind(conversation.id).bind(returned).execute(lock.connection()).await?;
        transcripts::bind_on(lock.connection(), conversation.id, returned, route).await?;
    }
    transcripts::touch(lock.connection(), conversation.id).await?;
    if resend {
        transcripts::record_context(
            lock.connection(),
            conversation.id,
            returned,
            &stable_digest,
            &upstream_id,
        )
        .await?;
    }
    lock.release().await?;
    Ok(Upstream::Sent(
        json!({"conversationId":conversation.id,"agentSessionId":returned,"delivery":receipt,"authorId":actor,"operationId":operation,"provenance":provenance}),
    ))
}

pub(crate) async fn conversation_media_entries(
    db: impl sqlx::PgExecutor<'_>,
    org: Uuid,
    conversation: Uuid,
) -> AppResult<Vec<host_context::ConversationMediaEntry>> {
    let rows: Vec<(Uuid, String, String, String, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT m.id, m.kind, a.source, m.caption, a.attached_at \
         FROM media_attachments a \
         JOIN media m ON m.id = a.media_id \
         WHERE a.target_kind = 'conversation' \
           AND a.target_id = $1 \
           AND a.removed_at IS NULL \
           AND m.org_id = $2 \
           AND m.state = 'ready' \
         ORDER BY a.attached_at ASC, a.id ASC \
         LIMIT 20",
    )
    .bind(conversation.to_string())
    .bind(org)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, kind, source, caption, attached_at)| host_context::ConversationMediaEntry {
                id,
                kind,
                source,
                caption,
                attached_at,
            },
        )
        .collect())
}
/// Delivers one message, waiting out a session the agent is still starting.
///
/// A new Eve session is accepted asynchronously, so the first message can arrive
/// before it is ready. Eve guarantees a `session_not_ready` rejection delivered
/// nothing, and so does the owner's `environment_not_ready` (a restarted owner has
/// not yet republished the route). The same request (same delivery identity) is
/// resent with the backoff and readiness deadline Eve's own client uses.
///
/// Every resend carries the signature made for the route's binding when the request was
/// built. A route that changes generation during the wait answers it with 401, which is
/// reported as [`Delivery::Unverified`] for the caller to decide, not as a refusal.
async fn deliver(request: reqwest::RequestBuilder) -> AppResult<Delivery> {
    deliver_within(request, Duration::from_secs(20)).await
}

/// What a route answered to a delivery.
#[derive(Debug)]
enum Delivery {
    Receipt(Value),
    /// 401: the owner's ingress or the agent did not verify Studio's signature against the
    /// generation it serves, so nothing was delivered.
    Unverified,
    /// No connection was made, or the relay in front of the agent answered 502, 503 or
    /// 504 because it had no agent to give the request to. Nothing was delivered.
    Unreached,
    /// The request was sent and no response arrived.
    Lost,
}

async fn deliver_within(
    request: reqwest::RequestBuilder,
    ready_timeout: Duration,
) -> AppResult<Delivery> {
    const BASE_DELAY: Duration = Duration::from_millis(250);
    const MAX_DELAY: Duration = Duration::from_secs(2);
    let deadline = tokio::time::Instant::now() + ready_timeout;
    let mut delay = BASE_DELAY;
    loop {
        let attempt = request
            .try_clone()
            .ok_or_else(|| AppError::Unavailable("The agent request cannot be resent.".into()))?;
        let (status, bytes) = match clients::receive(attempt.send().await).await {
            Ok(response) => response,
            Err(clients::Transport::Unreached) => return Ok(Delivery::Unreached),
            Err(clients::Transport::Lost) => return Ok(Delivery::Lost),
            Err(other) => return Err(other.into()),
        };
        match clients::interpret(status, &bytes) {
            Err(AppError::AgentSessionStarting)
                if tokio::time::Instant::now() + delay < deadline =>
            {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(MAX_DELAY);
            }
            Err(AppError::Forbidden) if status == reqwest::StatusCode::UNAUTHORIZED => {
                return Ok(Delivery::Unverified);
            }
            // `interpret` has already read the owner's own "route not ready" 503 as a
            // starting session; what is left of these statuses is a relay with no agent.
            Err(AppError::Unavailable(_)) if proxy_unreached(status.as_u16()) => {
                return Ok(Delivery::Unreached);
            }
            other => return other.map(Delivery::Receipt),
        }
    }
}
/// Authorized conversation identity without routing to or synchronizing its agent.
async fn metadata(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        authorized(&state, user.user_id, id, "read")
            .await?
            .projection(),
    ))
}

async fn history(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<HistoryQuery>,
) -> AppResult<Json<Value>> {
    let before = query.before.as_deref();
    let conversation = authorized(&state, user.user_id, id, "read").await?;
    // Before the events, so that words stored meanwhile only cost the page one more read.
    let agent = if before.is_none() && conversation.on_thread() {
        Some(thread_agent(&state, id).await?.0)
    } else {
        None
    };
    let mut page = history_from(
        &state,
        user.user_id,
        &conversation,
        Freshness::BestEffort,
        before,
    )
    .await?;
    if let Some(agent) = agent {
        page["agent"] = json!(agent);
    }
    Ok(Json(page))
}

/// How current a history read must be.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Freshness {
    /// Copy the harness's latest events first; fail if it cannot be read. Callers infer live
    /// state (turn completion, lifecycle) from these events.
    Required,
    /// Serve Studio's stored transcript immediately. Live streams and the background
    /// transcript copier bring new events into the view without delaying this read.
    BestEffort,
}

/// The conversation's current history, copied from the harness into Studio first. A session the
/// harness no longer has ends its generation; the stored transcript is then authoritative.
pub async fn history_as(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    history_with(state, actor, id, Freshness::Required, None).await
}

/// `history_as` from Studio's stored records alone, for a read while the conversation's
/// workspace starts and has no route to copy from.
pub(crate) async fn stored_history(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    history_with(state, actor, id, Freshness::BestEffort, None).await
}

/// `history_as` for a conversation the caller has just `load`ed for `read` as `actor`, so a
/// caller that needs the conversation itself loads and authorizes it once. The sync follows
/// that load's route, so only `load` (never `authorized`) may produce it.
pub async fn history_of(
    state: &AppState,
    actor: Uuid,
    conversation: &Conversation,
) -> AppResult<Value> {
    history_from(state, actor, conversation, Freshness::Required, None).await
}

async fn history_with(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    freshness: Freshness,
    before: Option<&str>,
) -> AppResult<Value> {
    let conversation = match freshness {
        Freshness::Required => load(state, actor, id, "read").await?,
        Freshness::BestEffort => authorized(state, actor, id, "read").await?,
    };
    history_from(state, actor, &conversation, freshness, before).await
}

async fn history_from(
    state: &AppState,
    actor: Uuid,
    conversation: &Conversation,
    freshness: Freshness,
    before: Option<&str>,
) -> AppResult<Value> {
    let id = conversation.id;
    let mut projection = conversation.projection();
    let revalidate = freshness == Freshness::Required && before.is_none();
    if revalidate {
        if conversation.session.is_some() {
            transcripts::sync(state, conversation, actor).await?;
        }
        // The stored events are now current, also for a session that has ended.
        admission::recover_unreceived(state, conversation, actor).await?;
    }
    // Read the cursor before history, so concurrent syncing can only cause harmless replay.
    if let Some(generation) = transcripts::active(&state.pool, id).await? {
        projection["streamCursor"] = json!({
            "sessionId": generation.session,
            "nextIndex": generation.synced + 1,
        });
    }
    let page = transcripts::events(&state.pool, id, before).await?;
    // The stored title, so a reader (who has no list entry for it) sees the same title, and
    // for a reader the starter's name, whose messages are theirs and not the reader's.
    let (title, starter): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT c.title,u.name FROM agent_conversations c LEFT JOIN users u ON u.id=c.creator_id WHERE c.id=$1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or_default();
    projection["title"] = json!(title);
    if conversation.reader {
        projection["starterName"] = json!(starter.filter(|n| !n.trim().is_empty()));
    }
    // A conversation from a Slack channel thread stays that thread's: Chief's answers to
    // messages typed here post there too, so the page says so beside the composer.
    let posts_to_slack: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_ask_origins o JOIN chat_installs i ON i.id=o.install_id AND i.revoked_at IS NULL WHERE o.agent_conversation_id=$1 AND o.continued_elsewhere_at IS NULL)",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await?;
    projection["postsToSlackThread"] = json!(posts_to_slack);
    // Who sent each message, from Studio's own record of the sender (the turn it signed),
    // never from the message's words: a message here may read `Name: words`, as a chat app
    // sends a person's words, and the page shows it under its recorded sender only. The most
    // recent 500, which covers every message a page shows. Only messages sent on to Chief:
    // a refused or withdrawn one stays its sender's.
    let said: Vec<Said> = sqlx::query_as(
        "SELECT b.request->>'text',u.name,b.actor_id,b.request->'attachments' FROM backend_operations b LEFT JOIN users u ON u.id=b.actor_id WHERE b.org_id=$1 AND b.resource_id=$2 AND b.action='agent_message' AND b.state IN ('dispatching','unknown','complete') ORDER BY b.updated_at DESC LIMIT 500",
    )
    .bind(conversation.org)
    .bind(id)
    .fetch_all(&state.pool)
    .await?;
    let pending = admission::pending(state, conversation, actor).await?;
    // Most conversations hold nothing that is shown in another way, and need no look at their
    // records. Read last, so that every message above has its record.
    let dressed = page.events.iter().any(own_words::event_dressed)
        || said
            .iter()
            .filter_map(|(text, ..)| text.as_deref())
            .chain(pending.iter().filter_map(|sent| sent["text"].as_str()))
            .any(own_words::dressed);
    let shown = if dressed {
        own_words::load(&state.pool, id).await?
    } else {
        own_words::Shown::default()
    };
    projection["said"] = json!(
        said.into_iter()
            .rev()
            .filter_map(|(text, name, sender, media)| {
                Some(json!({
                    "text": shown.sent(&text?, media.as_ref()),
                    "speaker": name
                        .map(|n| host_context::speaker_name(&n))
                        .filter(|n| !n.is_empty()),
                    "own": sender == actor,
                }))
            })
            .collect::<Vec<_>>()
    );
    projection["events"] = page
        .events
        .into_iter()
        .map(|event| shown.event(event))
        .collect();
    projection["pendingMessages"] = pending
        .into_iter()
        .map(|mut pending| {
            if let Some(text) = pending["text"].as_str() {
                pending["text"] = json!(shown.message(text));
            }
            pending
        })
        .collect();
    // Older stored events remain; fetch them with `?before=` (never from the harness).
    projection["before"] = json!(page.before);
    // A required-fresh read can wait on the harness while access or source audiences
    // change: revalidate before publishing the collected output. A best-effort or
    // `?before=` page reads only stored rows after its entry check, like any other read.
    if revalidate {
        authorized(state, actor, id, "read").await?;
    }
    Ok(projection)
}
/// A message on record: its text, its sender's name and id, and the pictures sent with it.
type Said = (Option<String>, Option<String>, Uuid, Option<Value>);

// A stream stays with the binding that opened it. Checking its liveness is read-only
// so arriving chunks cannot contend on the workspace's activity row.
async fn active_stream_route(state: &AppState, binding: Option<Uuid>) -> AppResult<bool> {
    let Some(binding) = binding else {
        return Ok(true);
    };
    Ok(
        sqlx::query_scalar(&format!("SELECT {}", followed::BINDING_SERVES))
            .bind(binding)
            .fetch_one(&state.pool)
            .await?,
    )
}

/// How often an open conversation stream re-validates session liveness, route
/// liveness, and conversation authorization. Stream open always validates before
/// any bytes are sent; mid-stream checks are bounded to this interval so token
/// bursts do not multiply into per-chunk DB and authz round-trips.
const STREAM_REAUTHZ_INTERVAL: Duration = Duration::from_secs(5);

/// Ends `chunks` once nothing arrived for `interval` and `reachable` says that nothing more
/// can. A workspace that stops ends none of its streams, and the checks of
/// [`throttle_stream_reauthz`] wait for a chunk.
fn end_when_unreachable<S, F, Fut>(
    chunks: S,
    interval: Duration,
    reachable: F,
) -> impl futures::Stream<Item = S::Item>
where
    S: futures::Stream + Send + 'static,
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = bool> + Send,
{
    futures::stream::unfold(
        (Box::pin(chunks), reachable),
        move |(mut chunks, reachable)| async move {
            loop {
                if let Ok(chunk) = tokio::time::timeout(interval, chunks.next()).await {
                    return Some((chunk?, (chunks, reachable)));
                }
                if !reachable().await {
                    return None;
                }
            }
        },
    )
}

fn throttle_stream_reauthz<S, E, F, Fut>(
    chunks: S,
    interval: Duration,
    verified_at: tokio::time::Instant,
    check: F,
) -> impl futures::Stream<Item = Result<Vec<u8>, std::io::Error>>
where
    S: futures::Stream<Item = Vec<Result<axum::body::Bytes, E>>> + Send + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<bool, std::io::Error>> + Send,
{
    futures::stream::unfold(
        (Box::pin(chunks), verified_at, check, false),
        move |(mut chunks, mut last_checked, check, terminated)| async move {
            if terminated {
                return None;
            }
            let batch = chunks.next().await?;
            if last_checked.elapsed() >= interval {
                match check().await {
                    Ok(true) => last_checked = tokio::time::Instant::now(),
                    Ok(false) => {
                        return Some((
                            Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "Access revoked",
                            )),
                            (chunks, last_checked, check, true),
                        ));
                    }
                    Err(error) => return Some((Err(error), (chunks, last_checked, check, true))),
                }
            }
            let bytes = batch.into_iter().try_fold(Vec::new(), |mut output, chunk| {
                output.extend_from_slice(&chunk.map_err(std::io::Error::other)?);
                Ok(output)
            });
            let failed = bytes.is_err();
            Some((bytes, (chunks, last_checked, check, failed)))
        },
    )
}

async fn stream(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<StreamQuery>,
) -> AppResult<Response> {
    let conversation = match load_without_activity(&state, user.user_id, id, "read").await {
        Err(error) if crate::team_work::workspace::is_starting(&error) => {
            return Ok((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"code":"workspace_starting","error":"Chief's workspace is starting."})),
            )
                .into_response());
        }
        result => result?,
    };
    let verified_at = tokio::time::Instant::now();
    let session = conversation
        .session
        .as_deref()
        .ok_or_else(|| AppError::Conflict("Send a message to start this conversation.".into()))?;
    let clients = Clients::configured(conversation.org)?;
    let mut params = vec![("streamControlVersion".to_owned(), "1".to_owned())];
    if let Some(index) = query.start_index {
        // A cursor from a replaced session must never skip the new session's events.
        let index = if query.session_id.as_deref().is_none_or(|id| id == session) {
            index
        } else {
            0
        };
        params.push(("startIndex".into(), index.to_string()))
    }
    if query.include_tail_index == Some(1) {
        params.push(("includeTailIndex".into(), "1".into()))
    }
    let segments = ["eve", "v1", "session", session, "stream"];
    let response = clients
        .conversation_request(
            reqwest::Method::GET,
            &segments,
            &conversation,
            user.user_id,
            state.authz.external_grant_id(),
        )?
        .query(&params)
        .send()
        .await
        .map_err(|_| AppError::Unavailable("Agent stream is unavailable.".into()))?;
    if !response.status().is_success() {
        return Err(AppError::Unavailable(
            "Agent stream could not be opened.".into(),
        ));
    }
    let route_binding = conversation.minion.as_ref().map(|route| route.binding);
    let pool = state.pool.clone();
    // An open thread page asks for nothing else while it has a stream, so it must learn that the
    // workspace stopped, or that the conversation goes on in a newer session. Chief's own page
    // wakes Chief when its stream ends: there it stays open.
    let followed = conversation
        .on_thread()
        .then(|| followed::Followed::new(route_binding, conversation.id, session));
    let (quiet, lines) = (state.clone(), followed.clone());
    let reachable = move || {
        let (state, followed) = (quiet.clone(), followed.clone());
        async move {
            match followed {
                // A check that could not be made ends nothing; the next one may.
                Some(followed) => followed.goes_on(&state).await.unwrap_or(true),
                None => true,
            }
        }
    };
    let chunks = response
        .bytes_stream()
        .ready_chunks(16)
        .inspect(move |batch| {
            if let Some(followed) = &lines {
                for bytes in batch.iter().flatten() {
                    followed.read(bytes);
                }
            }
        });
    // Reauthorize open streams at most once per STREAM_REAUTHZ_INTERVAL without
    // resolving or touching the workspace route again.
    let stream = throttle_stream_reauthz(
        end_when_unreachable(chunks, STREAM_REAUTHZ_INTERVAL, reachable),
        STREAM_REAUTHZ_INTERVAL,
        verified_at,
        move || {
            let state = state.clone();
            async move {
                let active = crate::auth::session_active(&state, user.session_id, user.user_id)
                    .await
                    .map_err(std::io::Error::other)?;
                if !active
                    || !active_stream_route(&state, route_binding)
                        .await
                        .map_err(std::io::Error::other)?
                    || authorized(&state, user.user_id, id, "read").await.is_err()
                {
                    return Ok(false);
                }
                Ok(true)
            }
        },
    );
    let stream = crate::intelligence::outbound_connections::redacted_stream(stream);
    let stream = own_words::live(stream, pool, id);
    let mut output = (StatusCode::OK, Body::from_stream(stream)).into_response();
    output.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/x-ndjson".parse().unwrap(),
    );
    output
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    Ok(output)
}

#[cfg(test)]
mod delivery_tests {
    use super::{Delivery, Unverified, deliver, deliver_within, unverified};
    use crate::error::AppError;
    use axum::{Json, Router, http::StatusCode, routing::post};
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    /// An agent that rejects the first `starting` deliveries as not ready.
    async fn agent(starting: usize) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/",
            post(move || {
                let seen = seen.clone();
                async move {
                    if seen.fetch_add(1, Ordering::SeqCst) < starting {
                        (
                            StatusCode::CONFLICT,
                            Json(json!({"ok":false,"code":"session_not_ready"})),
                        )
                    } else {
                        (
                            StatusCode::ACCEPTED,
                            Json(json!({"ok":true,"sessionId":"wrun_ready"})),
                        )
                    }
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/"), attempts, server)
    }

    #[tokio::test]
    async fn a_starting_session_receives_the_message_once_it_is_ready() {
        let (url, attempts, server) = agent(2).await;
        let request = reqwest::Client::new()
            .post(url)
            .json(&json!({"message":"hello","deliveryId":"actor:operation"}));
        let Delivery::Receipt(receipt) = deliver(request).await.unwrap() else {
            panic!("the route verified this delivery");
        };
        assert_eq!(receipt["sessionId"], "wrun_ready");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.abort();
    }

    /// A restarted owner that has not republished the route, then a serving agent.
    async fn restarted_owner(
        unpublished: usize,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/",
            post(move || {
                let seen = seen.clone();
                async move {
                    if seen.fetch_add(1, Ordering::SeqCst) < unpublished {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"code":"environment_not_ready"})),
                        )
                    } else {
                        (
                            StatusCode::ACCEPTED,
                            Json(json!({"ok":true,"sessionId":"wrun_ready"})),
                        )
                    }
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/"), attempts, server)
    }

    #[tokio::test]
    async fn the_first_message_after_an_owner_restart_waits_for_its_route() {
        let (url, attempts, server) = restarted_owner(2).await;
        let request = reqwest::Client::new()
            .post(url)
            .json(&json!({"message":"hello","deliveryId":"actor:operation"}));
        let Delivery::Receipt(receipt) = deliver(request).await.unwrap() else {
            panic!("the route verified this delivery");
        };
        assert_eq!(receipt["sessionId"], "wrun_ready");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[tokio::test]
    async fn a_route_that_stays_unpublished_is_not_an_uncertain_delivery() {
        let (url, _, server) = restarted_owner(usize::MAX).await;
        let request = reqwest::Client::new()
            .post(url)
            .json(&json!({"message":"hello"}));
        // Not `Unavailable`: the operation is recorded as rejected, not unknown, so it
        // never blocks the conversation's next message.
        assert!(matches!(
            deliver_within(request, Duration::from_secs(1)).await,
            Err(AppError::AgentSessionStarting)
        ));
        server.abort();
    }

    #[tokio::test]
    async fn a_session_that_never_becomes_ready_is_reported_as_starting() {
        let (url, _, server) = agent(usize::MAX).await;
        let request = reqwest::Client::new()
            .post(url)
            .json(&json!({"message":"hello"}));
        assert!(matches!(
            deliver_within(request, Duration::from_secs(1)).await,
            Err(AppError::AgentSessionStarting)
        ));
        server.abort();
    }

    /// A restarted owner whose route is unpublished, then refuses with `status`.
    async fn refusing_owner(
        unpublished: usize,
        status: StatusCode,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/",
            post(move || {
                let seen = seen.clone();
                async move {
                    if seen.fetch_add(1, Ordering::SeqCst) < unpublished {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"code":"environment_not_ready"})),
                        )
                    } else {
                        (status, Json(json!({})))
                    }
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/"), attempts, server)
    }

    /// An agent that is restarting did not receive the message: nothing listens on its
    /// port, or the relay in front of it has no agent to give the request to. That is
    /// told apart from the agent's own failure, which may have delivered the message.
    #[tokio::test]
    async fn an_agent_that_is_not_there_did_not_receive_the_message() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = format!("http://{}/", listener.local_addr().unwrap());
        drop(listener);
        let request = reqwest::Client::new()
            .post(closed)
            .json(&json!({"message":"hello","deliveryId":"actor:operation"}));
        assert!(matches!(deliver(request).await, Ok(Delivery::Unreached)));

        for status in [
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let (url, attempts, server) = refusing_owner(0, status).await;
            let request = reqwest::Client::new()
                .post(url)
                .json(&json!({"message":"hello","deliveryId":"actor:operation"}));
            assert!(
                matches!(deliver(request).await, Ok(Delivery::Unreached)),
                "{status}"
            );
            // The caller that owns the wait sends it again, not this attempt.
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            server.abort();
        }

        let (url, _, server) = refusing_owner(0, StatusCode::INTERNAL_SERVER_ERROR).await;
        let request = reqwest::Client::new()
            .post(url)
            .json(&json!({"message":"hello","deliveryId":"actor:operation"}));
        assert!(matches!(
            deliver(request).await,
            Err(AppError::Unavailable(_))
        ));
        server.abort();
    }

    /// The owner published the sandbox's next generation under the same route while
    /// the delivery waited: it no longer verifies the signature this request carries.
    #[tokio::test]
    async fn a_route_that_changed_generation_during_the_wait_is_not_a_refusal() {
        let (url, attempts, server) = refusing_owner(2, StatusCode::UNAUTHORIZED).await;
        let request = reqwest::Client::new()
            .post(url)
            .json(&json!({"message":"hello","deliveryId":"actor:operation"}));
        assert!(matches!(deliver(request).await, Ok(Delivery::Unverified)));
        // The stale signature is not resent.
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[test]
    fn a_401_is_a_refusal_unless_the_route_left_the_signed_binding() {
        let (signed, next) = (uuid::Uuid::from_u128(1), uuid::Uuid::from_u128(2));
        // Revoked or mismatched principal: the binding Studio signed for still serves.
        assert_eq!(
            unverified(Some(signed), Some(signed), false),
            Unverified::Refused
        );
        // The sandbox started its next generation in place while the request waited.
        assert_eq!(
            unverified(Some(signed), Some(next), false),
            Unverified::Resend
        );
        // One resend only; a route that keeps moving is still starting.
        assert_eq!(
            unverified(Some(signed), Some(next), true),
            Unverified::Starting
        );
        assert_eq!(
            unverified(Some(signed), Some(signed), true),
            Unverified::Refused
        );
        // No sandbox route: the top-level runtime's refusal is never retried.
        assert_eq!(unverified(None, None, false), Unverified::Refused);
        assert_eq!(unverified(Some(signed), None, false), Unverified::Refused);
    }

    /// A verified request the agent denies stays a refusal.
    #[tokio::test]
    async fn a_denied_delivery_stays_refused() {
        let (url, attempts, server) = refusing_owner(0, StatusCode::FORBIDDEN).await;
        let request = reqwest::Client::new()
            .post(url)
            .json(&json!({"message":"hello","deliveryId":"actor:operation"}));
        assert!(matches!(deliver(request).await, Err(AppError::Forbidden)));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        server.abort();
    }
}

#[cfg(test)]
mod dream_run_tests {
    #[test]
    fn only_isolated_dreaming_conversations_name_a_run() {
        use super::dream_run;
        assert_eq!(dream_run(true, Some("memory-dream:p:r")), Some("memory"));
        assert_eq!(
            dream_run(true, Some("vocabulary-dream:p:r")),
            Some("vocabulary")
        );
        assert_eq!(
            dream_run(true, Some("signals-discovery:r")),
            Some("signals")
        );
        assert_eq!(
            dream_run(true, Some("knowledge-dream:r")),
            Some("knowledge")
        );
        assert_eq!(dream_run(false, Some("knowledge-dream:r")), None);
        assert_eq!(dream_run(false, Some("signals-discovery:r")), None);
        assert_eq!(dream_run(false, Some("memory-dream:p:r")), None);
        assert_eq!(dream_run(true, Some("wl-chat")), None);
        assert_eq!(dream_run(true, None), None);
    }
}

#[cfg(test)]
mod stream_reauthz_tests {
    use super::{STREAM_REAUTHZ_INTERVAL, end_when_unreachable, throttle_stream_reauthz};
    use axum::body::Bytes;
    use futures::StreamExt;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::time::Duration;

    #[tokio::test(start_paused = true)]
    async fn throttled_stream_skips_reauthz_within_interval_and_rechecks_after_interval() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Result<Bytes, std::io::Error>>>();
        let incoming = futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_clone = checks.clone();
        let verified_at = tokio::time::Instant::now();
        let mut stream = Box::pin(throttle_stream_reauthz(
            incoming,
            STREAM_REAUTHZ_INTERVAL,
            verified_at,
            move || {
                let checks = checks_clone.clone();
                async move {
                    checks.fetch_add(1, Ordering::SeqCst);
                    Ok(true)
                }
            },
        ));

        // 20 rapid chunks inside the 5s window trigger 0 mid-stream re-authz checks
        // (before throttling, this ran 20 full session+route+authz checks).
        for i in 0..20 {
            tx.send(vec![Ok(Bytes::from(format!("chunk-{i}\n")))])
                .unwrap();
            let out = stream.next().await.unwrap().unwrap();
            assert_eq!(out, format!("chunk-{i}\n").into_bytes());
        }
        assert_eq!(checks.load(Ordering::SeqCst), 0);

        // Advance past the interval: the next chunk triggers exactly 1 re-authz check.
        tokio::time::advance(STREAM_REAUTHZ_INTERVAL + Duration::from_millis(1)).await;
        for i in 20..25 {
            tx.send(vec![Ok(Bytes::from(format!("chunk-{i}\n")))])
                .unwrap();
            let out = stream.next().await.unwrap().unwrap();
            assert_eq!(out, format!("chunk-{i}\n").into_bytes());
        }
        assert_eq!(checks.load(Ordering::SeqCst), 1);

        // Advance past a second interval: triggers a 2nd re-authz check.
        tokio::time::advance(STREAM_REAUTHZ_INTERVAL).await;
        tx.send(vec![Ok(Bytes::from_static(b"chunk-25\n"))])
            .unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap(), b"chunk-25\n");
        assert_eq!(checks.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn throttled_stream_terminates_when_session_is_revoked_after_interval() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Result<Bytes, std::io::Error>>>();
        let incoming = futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        let allowed = Arc::new(AtomicBool::new(true));
        let allowed_clone = allowed.clone();
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_clone = checks.clone();
        let verified_at = tokio::time::Instant::now();
        let mut stream = Box::pin(throttle_stream_reauthz(
            incoming,
            STREAM_REAUTHZ_INTERVAL,
            verified_at,
            move || {
                let allowed = allowed_clone.clone();
                let checks = checks_clone.clone();
                async move {
                    checks.fetch_add(1, Ordering::SeqCst);
                    Ok(allowed.load(Ordering::SeqCst))
                }
            },
        ));

        // First chunk passes immediately.
        tx.send(vec![Ok(Bytes::from_static(b"ok\n"))]).unwrap();
        assert_eq!(stream.next().await.unwrap().unwrap(), b"ok\n");
        assert_eq!(checks.load(Ordering::SeqCst), 0);

        // Revoke access and advance past the re-authz interval.
        allowed.store(false, Ordering::SeqCst);
        tokio::time::advance(STREAM_REAUTHZ_INTERVAL).await;
        tx.send(vec![Ok(Bytes::from_static(b"secret\n"))]).unwrap();
        tx.send(vec![Ok(Bytes::from_static(b"more-secret\n"))])
            .unwrap();

        let err = stream.next().await.unwrap().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(checks.load(Ordering::SeqCst), 1);

        // Once revoked, the stream terminates and never yields subsequent chunks.
        assert!(stream.next().await.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_stream_ends_when_its_workspace_has_stopped() {
        // The sender stays: a workspace that stops does not end its stream.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<&'static str>();
        let incoming = futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });
        let serving = Arc::new(AtomicBool::new(true));
        let checks = Arc::new(AtomicUsize::new(0));
        let (serving_clone, checks_clone) = (serving.clone(), checks.clone());
        let mut stream = Box::pin(end_when_unreachable(
            incoming,
            STREAM_REAUTHZ_INTERVAL,
            move || {
                checks_clone.fetch_add(1, Ordering::SeqCst);
                let serving = serving_clone.load(Ordering::SeqCst);
                async move { serving }
            },
        ));

        tx.send("first").unwrap();
        assert_eq!(stream.next().await, Some("first"));
        assert_eq!(checks.load(Ordering::SeqCst), 0, "a chunk needs no check");

        // Quiet, with a workspace that is up: it stays open, checked once per interval.
        let quiet = STREAM_REAUTHZ_INTERVAL * 3 + Duration::from_secs(1);
        assert!(tokio::time::timeout(quiet, stream.next()).await.is_err());
        assert_eq!(checks.load(Ordering::SeqCst), 3);
        tx.send("second").unwrap();
        assert_eq!(stream.next().await, Some("second"), "and loses nothing");

        serving.store(false, Ordering::SeqCst);
        let slept = tokio::time::Instant::now();
        assert_eq!(stream.next().await, None);
        assert!(slept.elapsed() < STREAM_REAUTHZ_INTERVAL * 2);
        drop(tx);
    }
}

#[cfg(test)]
mod stored_order_tests {
    use serde_json::json;

    /// The order Postgres `jsonb` returns an object's keys in, as `admission::dispatch_one`
    /// re-reads a queued message.
    fn jsonb_keys(value: &serde_json::Value) -> Vec<String> {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        keys
    }

    #[test]
    fn a_message_request_hashes_alike_from_its_stored_copy() {
        let mut built = json!({"text":"Max: hi","sourceKind":"external_agent"});
        built["chat"] = json!({"speaker":"Max","place":"channel"});
        built["attachments"] = json!([]);
        let stored = super::stored_order(built.clone());
        let keys: Vec<String> = stored.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, jsonb_keys(&stored));
        assert_eq!(keys, ["chat", "text", "sourceKind", "attachments"]);
        let inner: Vec<&String> = stored["chat"].as_object().unwrap().keys().collect();
        assert_eq!(inner, ["place", "speaker"]);
        assert_eq!(stored, built, "the same request, only its keys reordered");
        // Without the reorder the two serializations differ, so the stored copy's hash would not.
        assert_ne!(
            serde_json::to_vec(&built).unwrap(),
            serde_json::to_vec(&stored).unwrap()
        );
    }

    /// A queued message whose stored copy no longer matches its hash (one queued before
    /// requests were built in stored key order) is marked not sent, so it never holds the
    /// messages queued after it.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_an_unsendable_queued_message_does_not_hold_the_queue() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests::{member, state_for};

        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::test_util::isolated("unsendable_queued_message", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let owner = member(&state, "Queued message owner").await?;
            sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'stale','agent_message',$4,$5,'pending')")
                .bind(owner.org_id)
                .bind(owner.project_id)
                .bind(owner.actor_id)
                .bind("0".repeat(64))
                .bind(json!({"text":"Max: hi","sourceKind":"external_agent","chat":{"place":"channel","speaker":"Max"},"browserAdmission":true,"queuedAt":"2026-12-18T00:00:00Z"}))
                .execute(&pool)
                .await?;
            assert!(
                super::admission::dispatch_one(&state).await?,
                "the queue moves on at once"
            );
            let (now, result): (String, serde_json::Value) = sqlx::query_as(
                "SELECT state,result FROM backend_operations WHERE operation_id='stale'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(now, "rejected");
            assert_eq!(result["reason"], "not_sent");
            assert!(
                !super::admission::dispatch_one(&state).await?,
                "nothing is left waiting"
            );
            Ok(())
        })
        .await
    }
}

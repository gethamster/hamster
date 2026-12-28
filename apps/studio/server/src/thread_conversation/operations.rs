//! The System MCP operations on a thread's conversation, each under the member's own access:
//! reading it, following a thread or not, removing a participant, commenting on a proposal or
//! a change, asking a teammate to review a change, and sharing a document with a teammate. A
//! comment, a review request or a share grants nothing: deciding and merging keep their own
//! permissions.
use super::{Entry, Reason, Subject};
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    integrations::external_agents,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// The operations this module serves.
pub const OPERATIONS: [&str; 14] = [
    "threads.participants.add",
    "threads.pickup",
    "messages.pickup",
    "threads.conversation",
    "threads.comment",
    "threads.entry",
    "threads.subscribe",
    "threads.unsubscribe",
    "threads.participants.remove",
    "knowledge.comment",
    "knowledge.shares.add",
    "changes.comment",
    "changes.reviewers.add",
    "changes.reviewers.remove",
];

pub(crate) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        "threads.conversation" => conversation(state, grant, parse(args)?).await,
        "threads.entry" => entry(state, grant, parse(args)?).await,
        "threads.comment" => comment_thread(state, grant, parse(args)?).await,
        "threads.pickup" => pick_up(state, grant, parse(args)?).await,
        "messages.pickup" => pick_up_message(state, grant, parse(args)?).await,
        "threads.subscribe" => follow(state, grant, args, true).await,
        "threads.unsubscribe" => follow(state, grant, args, false).await,
        "threads.participants.remove" => remove_participant(state, grant, parse(args)?).await,
        "threads.participants.add" => add_participant(state, grant, parse(args)?).await,
        "knowledge.comment" => comment_document(state, grant, parse(args)?).await,
        "knowledge.shares.add" => {
            let input: ShareDocument = parse(args)?;
            let read = crate::knowledge_files::execute(
                state,
                grant,
                "knowledge.get",
                &json!({"id": input.id}),
            )
            .await?;
            let sharer = Sharer {
                actor: grant.actor_id,
                org: grant.org_id,
                project: grant.project_id,
            };
            share_document(state, sharer, &read, input).await
        }
        "changes.comment" => comment_change(state, grant, parse(args)?).await,
        "changes.reviewers.add" => ask_review(state, grant, parse(args)?).await,
        "changes.reviewers.remove" => withdraw_review(state, grant, parse(args)?).await,
        _ => Err(AppError::Invalid(
            "Unsupported thread conversation operation.".into(),
        )),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(args: &Value) -> AppResult<T> {
    serde_json::from_value(args.clone())
        .map_err(|error| AppError::Invalid(format!("These arguments don't fit: {error}.")))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Conversation {
    thread_id: Uuid,
    limit: Option<i64>,
    before: Option<chrono::DateTime<chrono::Utc>>,
}

/// A thread's conversation, newest page first in time order, with whether the member follows it.
async fn conversation(state: &AppState, grant: &Grant, input: Conversation) -> AppResult<Value> {
    let thread = external_agents::target(
        state,
        grant,
        &json!({"threadId": input.thread_id}),
        "threadId",
    )
    .await?;
    let limit = input.limit.unwrap_or(super::PAGE).clamp(1, super::PAGE);
    let mut conn = state.pool.acquire().await?;
    let (mut entries, earlier) =
        super::readers::page(state, &mut conn, grant, thread, input.before, limit).await?;
    with_reader_media(state, grant, &mut entries).await?;
    // Told as the thread's timeline tells it (`quiet`): one entry per change, joins merged into
    // the person's first action, long runs of system entries folded with every entry kept.
    let entries = super::quiet::quieter(entries, &std::collections::HashMap::new());
    Ok(json!({
        "threadId": thread,
        "conversation": entries,
        "earlier": earlier,
        "you": super::subscription(&mut conn, thread, grant.actor_id).await?,
    }))
}

/// The images entries show, as this reader sees them: `media` with links issued to them, and
/// each `[media:<id>]` in a body replaced by its preview or a note that they cannot open it.
async fn with_reader_media(
    state: &AppState,
    grant: &Grant,
    entries: &mut [Value],
) -> AppResult<()> {
    let mut ids: Vec<Uuid> = Vec::new();
    for entry in entries.iter() {
        let listed: Vec<Uuid> =
            serde_json::from_value(entry["data"]["mediaIds"].clone()).unwrap_or_default();
        ids.extend(listed);
        ids.extend(super::marked_media(
            entry["body"].as_str().unwrap_or_default(),
        ));
    }
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(());
    }
    let shown = super::media_links(state, grant, &ids).await?;
    let shown = shown.as_array().cloned().unwrap_or_default();
    for entry in entries.iter_mut() {
        let mut mine: Vec<Uuid> =
            serde_json::from_value(entry["data"]["mediaIds"].clone()).unwrap_or_default();
        mine.extend(super::marked_media(
            entry["body"].as_str().unwrap_or_default(),
        ));
        if mine.is_empty() {
            continue;
        }
        let items: Vec<Value> = shown
            .iter()
            .filter(|item| mine.iter().any(|id| item["id"] == id.to_string()))
            .cloned()
            .collect();
        if let Some(body) = entry["body"].as_str() {
            entry["body"] = json!(super::inline_media(body, &items));
        }
        entry["media"] = json!(items);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommentThread {
    thread_id: Uuid,
    operation_id: String,
    body: String,
    media_ids: Option<Vec<Uuid>>,
    recipient_ids: Option<Vec<Uuid>>,
    /// `help` for a help entry (`super::help`), `claim` for a claim on an item of the thread's
    /// remaining work (`super::remaining`).
    kind: Option<String>,
    /// The item a claim names: its number on the thread's list.
    item: Option<i64>,
    /// The comment this one answers (its entryId): an answer to a Slack reply is posted in
    /// that Slack thread.
    reply_to: Option<Uuid>,
    /// Optional explicit milestone tag (`proposed_ux`, `as_built_ux`, `review`, `decision`).
    milestone: Option<String>,
}

/// A person's comment on a thread, as Studio's comment box posts it: words and media for the
/// people on the thread. It starts and steers no agent work; `message threads/<threadId>`
/// steers a running delivery.
async fn comment_thread(state: &AppState, grant: &Grant, input: CommentThread) -> AppResult<Value> {
    let thread = external_agents::target(
        state,
        grant,
        &json!({"threadId": input.thread_id}),
        "threadId",
    )
    .await?;
    let milestone = super::parse_milestone(input.milestone.as_deref())?;
    let claim = input.kind.as_deref().map(str::trim) == Some(super::remaining::KIND);
    if input.item.is_some() && !claim {
        return Err(AppError::Invalid(
            "item goes only with kind=claim. Nothing was posted. Leave item out, or claim the item with kind=claim&item=<n>.".into(),
        ));
    }
    // A claim names an item of the thread's list. The first claim on an item is the claim:
    // a later one records nothing and says who has it.
    let claimed = match claim {
        true => {
            let Some(n) = input.item else {
                return Err(AppError::Invalid(
                    "Name the item you claim: kind=claim&item=<n>, its number on the thread's list of remaining work. Nothing was posted.".into(),
                ));
            };
            let mut conn = state.pool.acquire().await?;
            let item = super::remaining::item(&mut conn, grant.org_id, thread, n).await?;
            if let Some(held) = &item.claim {
                let yours = held.member == grant.actor_id;
                return Ok(json!({
                    "threadId": thread,
                    "claimed": yours,
                    "item": item.json(),
                    "guidance": match yours {
                        true => "You already claimed this item, and the thread shows it. Nothing new was recorded. Raise the change for it with &item=<n>, so the change names the item.".to_owned(),
                        false => format!(
                            "{} already claimed this item, so nothing was recorded. Pick another item, or add a help entry on the thread if you can help with this one.",
                            held.name.as_deref().unwrap_or("Someone")
                        ),
                    },
                }));
            }
            Some(item)
        }
        false => None,
    };
    let help = !claim && super::help::requested(input.kind.as_deref())?;
    let mut payload = json!({
        "text": input.body,
        "mediaIds": input.media_ids.unwrap_or_default(),
        "recipientIds": input.recipient_ids.unwrap_or_default(),
        "replyTo": input.reply_to,
    });
    // The connection the comment came over never hears it back.
    crate::workspace::from_agent("comment", &mut payload, Some(grant.id));
    if help {
        payload["kind"] = json!(super::help::KIND);
    }
    if let Some(item) = &claimed {
        payload["kind"] = json!(super::remaining::KIND);
        payload["item"] = json!({"n": item.n, "text": item.text});
    }
    if let Some(milestone) = milestone {
        payload["milestone"] = json!(milestone);
    }
    Box::pin(crate::workspace::execute_command(
        state,
        grant.actor_id,
        thread,
        crate::workspace::Command {
            operation_id: input.operation_id.clone(),
            expected_version: None,
            action: "comment".into(),
            payload,
        },
    ))
    .await?;
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM thread_activity WHERE org_id=$1 AND operation_id=$2")
            .bind(grant.org_id)
            .bind(crate::workspace::comment_operation(
                grant.actor_id,
                &input.operation_id,
            ))
            .fetch_one(&state.pool)
            .await?;
    // Two claims on one item at the same moment both get here: one keeps the claim, and the
    // other's entry is a plain comment.
    if let Some(item) = &claimed
        && !super::remaining::settle(&state.pool, grant.org_id, thread, id, &item.text).await?
    {
        let mut conn = state.pool.acquire().await?;
        let item = super::remaining::item(&mut conn, grant.org_id, thread, item.n as i64).await?;
        let holder = item
            .claim
            .as_ref()
            .and_then(|held| held.name.clone())
            .unwrap_or_else(|| "Someone".into());
        return Ok(json!({
            "threadId": thread,
            "entryId": id,
            "claimed": false,
            "item": item.json(),
            "guidance": format!("{holder} claimed this item at the same moment and has it. Your words are on the thread as a plain comment, not a claim. Pick another item, or add a help entry on the thread if you can help with this one."),
        }));
    }
    let mut read = entry(
        state,
        grant,
        EntryRead {
            thread_id: Some(thread),
            entry_id: id,
        },
    )
    .await?;
    if let Some(item) = &claimed {
        read["claimed"] = json!(true);
        read["item"] = json!({"item": item.n, "text": item.text});
        read["guidance"] = json!(
            "Your claim is on the thread: everyone who reads it sees who is on this item, and its followers hear of it. It blocks nothing. When you raise the change for it, add &item=<n> to the raise, so the change names the item."
        );
    } else if help {
        let steered = steer_help(state, grant, thread, id, &input.body).await;
        read["delivery"] = json!(if steered { "steered" } else { "none" });
        read["guidance"] = json!(help_guidance(steered));
    } else {
        read["guidance"] = json!(
            "The comment is on the thread for everyone who reads it, and its followers hear of it. It starts no work: to steer a running delivery, message the thread."
        );
    }
    Ok(read)
}

/// What a helper is told after adding help.
fn help_guidance(steered: bool) -> String {
    let reach = if steered {
        "The thread's running delivery got it as a steering message."
    } else {
        "The thread has no running delivery, so the owner's agent gets it in the result of its next call on the thread."
    };
    format!(
        "Your help is on the thread as help waiting, and its followers hear of it. {reach} The owner's agent answers it once (used, handed on or declined, with a line) and you hear the answer. It never holds a merge, publish or deploy."
    )
}

/// Sends a help entry to the thread's running delivery. Help never fails because a delivery
/// could not take it: a refusal is logged, and the entry stays waiting on the thread.
async fn steer_help(
    state: &AppState,
    grant: &Grant,
    thread: Uuid,
    entry: Uuid,
    body: &str,
) -> bool {
    let helper: Option<String> = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
        .bind(grant.actor_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten();
    let message =
        super::help::steering_message(helper.as_deref().unwrap_or("A teammate"), entry, body);
    match crate::team_work::steer_with_help(state, thread, grant.actor_id, entry, &message).await {
        Ok(steered) => steered,
        Err(error) => {
            tracing::warn!(%error, %thread, %entry, "help entry could not steer the thread's delivery; it stays waiting on the thread");
            false
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PickUp {
    thread_id: Uuid,
    entry_id: Uuid,
    operation_id: String,
    agent: Option<String>,
    /// The answer to a help entry: used, handed-on or declined, with its one-line note.
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

/// An agent says it acted on a comment or a thread message: "Picked up by …" shows under the
/// bubble and reaches the bubble's author once (`super::pickups`). It grants nothing and starts
/// no work.
async fn pick_up(state: &AppState, grant: &Grant, input: PickUp) -> AppResult<Value> {
    refuse_agent_only_labels(input.agent.as_deref())?;
    let answer = super::help::Answer::parse(input.outcome.as_deref(), input.note.as_deref())?;
    // Who acted is this connection, not what the caller says (`connection_agent`).
    let agent = connection_agent(state, grant).await?;
    let thread = external_agents::target(
        state,
        grant,
        &json!({"threadId": input.thread_id}),
        "threadId",
    )
    .await?;
    let mut conn = state.pool.acquire().await?;
    let (target, on, project) = super::entry(&mut conn, grant.org_id, input.entry_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if on != Some(thread) {
        return Err(AppError::NotFound);
    }
    super::pickups::pick_up(
        &mut conn,
        super::pickups::Pickup {
            org: grant.org_id,
            actor: grant.actor_id,
            entry: &target,
            thread,
            project,
            agent,
            operation: &input.operation_id,
            answer: answer.clone(),
        },
    )
    .await?;
    drop(conn);
    let mut read = entry(
        state,
        grant,
        EntryRead {
            thread_id: Some(thread),
            entry_id: input.entry_id,
        },
    )
    .await?;
    read["guidance"] = json!(if answer.is_some() {
        "Your answer shows under the help entry for everyone who reads the thread, and its helper hears it once. It starts no work and decides nothing."
    } else {
        "Picked up by you shows under the comment for everyone who reads the thread, and its author hears of it once. It starts no work and decides nothing."
    });
    Ok(read)
}

/// `agent=chief` and `agent=delivery-sandbox` name Chief and the delivery sandbox, which mark
/// through their own tool (`team.pickup`); an MCP connection is neither. Any other value of the
/// closed list is accepted and the connection decides the label.
fn refuse_agent_only_labels(agent: Option<&str>) -> AppResult<()> {
    match super::pickups::Agent::parse(agent)? {
        super::pickups::Agent::Chief | super::pickups::Agent::DeliverySandbox => Err(AppError::Invalid(
            concat!(
                "agent=chief and agent=delivery-sandbox are marked only by Chief and the delivery sandbox themselves. Nothing was recorded. Leave agent out: ",
                studio_core::product_name!(),
                " names your agent from this connection."
            )
            .into(),
        )),
        _ => Ok(()),
    }
}

/// The agent an MCP connection is, as "Picked up by" says it: a chat bot linked to the member
/// (`chat`), a coding client on their computer (Claude Code, Codex or Cursor, which register
/// themselves, so their host is not pinned: `local-session`), or any other agent (`agent`).
async fn connection_agent(state: &AppState, grant: &Grant) -> AppResult<super::pickups::Agent> {
    let chat: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_links WHERE connection_id=$1 AND revoked_at IS NULL)",
    )
    .bind(grant.id)
    .fetch_one(&state.pool)
    .await?;
    if chat {
        return Ok(super::pickups::Agent::Chat);
    }
    // A client Studio cannot classify is the member's agent, never a refusal.
    let host = match crate::agent_access::host(state, &grant.client_id).await {
        Ok(host) => host,
        Err(error) => {
            tracing::warn!(%error, client_id = %grant.client_id, "pickup could not classify the OAuth client; naming it the member's agent");
            None
        }
    };
    Ok(super::pickups::agent_for_host(
        host.as_ref().map(|h| (h.kind, h.pinned)),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativePickUp {
    /// Chief names the thread; a delivery sandbox's is its own.
    thread_id: Option<Uuid>,
    entry_id: Uuid,
    operation_id: String,
    /// The answer to a help entry (studio-agent-api level 31).
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    note: Option<String>,
    /// The intelligence relay adds the verified binding to every `team.*` call from a thread's
    /// delivery sandbox (and strips any the model sent); the thread comes from the conversation.
    #[serde(default, rename = "_minionBinding")]
    _minion_binding: Option<Uuid>,
}

#[cfg(test)]
mod native_pickup_tests {
    use super::*;

    /// A delivery sandbox's pickup arrives with the binding the relay adds to `team.*` calls;
    /// before this it was refused, so no delivery could mark or answer a comment.
    #[test]
    fn a_delivery_sandbox_pickup_with_its_binding_parses() {
        let input: NativePickUp = parse(&json!({
            "entryId": Uuid::new_v4(),
            "operationId": "pickup-help-1",
            "outcome": "declined",
            "note": "Out of scope for this thread.",
            "_minionBinding": Uuid::new_v4(),
        }))
        .unwrap();
        assert_eq!(input.outcome.as_deref(), Some("declined"));
        assert!(
            parse::<NativePickUp>(&json!({
                "entryId": Uuid::new_v4(), "operationId": "o", "minionBinding": Uuid::new_v4()
            }))
            .is_err()
        );
    }
}

/// `team.pickup`, the native tool of Chief and the delivery sandbox: the same record as
/// `create threads/<threadId>/conversation/<entryId>/pickups`, said as "the delivery sandbox"
/// on a thread's own session and as "Chief" in a conversation with the member. It needs
/// `comment` on the thread, under the member the agent acts for.
pub(crate) async fn native_pickup(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    let input: NativePickUp = parse(args)?;
    let answer = super::help::Answer::parse(input.outcome.as_deref(), input.note.as_deref())?;
    let own: Option<Uuid> = match context.conversation_id {
        Some(conversation) => sqlx::query_scalar(
            "SELECT thread_id FROM team_work WHERE conversation_id=$1 AND org_id=$2 AND actor_id=$3",
        )
        .bind(conversation)
        .bind(context.organization_id)
        .bind(context.actor_id)
        .fetch_optional(&state.pool)
        .await?,
        None => None,
    };
    let (thread, agent) = match (own, input.thread_id) {
        (Some(own), Some(named)) if own != named => return Err(AppError::NotFound),
        (Some(own), _) => (own, super::pickups::Agent::DeliverySandbox),
        (None, Some(named)) => (named, super::pickups::Agent::Chief),
        (None, None) => {
            return Err(AppError::Invalid(
                "Name the thread the comment is on in threadId. Nothing was recorded.".into(),
            ));
        }
    };
    state
        .authz
        .check(context.actor_id, context.organization_id, thread, "comment")
        .await
        .map_err(|_| AppError::NotFound)?;
    let mut conn = state.pool.acquire().await?;
    let (target, on, project) = super::entry(&mut conn, context.organization_id, input.entry_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if on != Some(thread) {
        return Err(AppError::NotFound);
    }
    let id = super::pickups::pick_up(
        &mut conn,
        super::pickups::Pickup {
            org: context.organization_id,
            actor: context.actor_id,
            entry: &target,
            thread,
            project,
            agent,
            operation: &input.operation_id,
            answer,
        },
    )
    .await?;
    Ok(json!({
        "pickedUp": true,
        "entryId": input.entry_id,
        "pickupId": id,
        "threadId": thread,
        "agent": agent.as_str(),
        "guidance": "Picked up shows under the comment for everyone who reads the thread, and its author hears of it once. It starts no work and decides nothing.",
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NativeComment {
    thread_id: Uuid,
    operation_id: String,
    body: String,
}

/// `threads.comment`, Chief's native tool: the same comment `create threads/<threadId>/comments`
/// posts, by the member Chief acts for. It is how Chief posts on a record thread, which has no
/// delivery to message; it starts and steers no work. It needs `comment` on the thread.
///
/// A thread of another project follows the rule of Chief's message (`team.message`): only one
/// this conversation opened, which everyone in the conversation may read, in a project the
/// connection covers. A thread the member may not see answers as one that does not exist.
pub(crate) async fn native_comment(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    let input: NativeComment = parse(args)?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let project: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread'",
    )
    .bind(input.thread_id)
    .bind(context.organization_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let state = if context.project_id.is_none() || context.project_id == project {
        state.clone()
    } else if project.is_some() {
        Box::pin(opened_elsewhere(state, context, input.thread_id)).await?
    } else {
        return Err(AppError::NotFound);
    };
    state
        .authz
        .check(
            context.actor_id,
            context.organization_id,
            input.thread_id,
            "read",
        )
        .await
        .map_err(hidden)?;
    Box::pin(crate::workspace::execute_command(
        &state,
        context.actor_id,
        input.thread_id,
        crate::workspace::Command {
            operation_id: input.operation_id.clone(),
            expected_version: None,
            action: "comment".into(),
            payload: json!({"text": input.body}),
        },
    ))
    .await?;
    let entry: Uuid =
        sqlx::query_scalar("SELECT id FROM thread_activity WHERE org_id=$1 AND operation_id=$2")
            .bind(context.organization_id)
            .bind(crate::workspace::comment_operation(
                context.actor_id,
                &input.operation_id,
            ))
            .fetch_one(&state.pool)
            .await?;
    Ok(json!({
        "commented": true,
        "threadId": input.thread_id,
        "entryId": entry,
        "guidance": "The comment is on the thread for everyone who reads it, and its followers hear of it. It starts no work: to steer a running delivery, use message_thread.",
    }))
}

/// The state scoped to the project of a thread this conversation opened there, after the checks
/// Chief's message makes: `comment` for the member, `read` for everyone in the conversation.
async fn opened_elsewhere(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    thread: Uuid,
) -> AppResult<AppState> {
    let (state, context) = crate::team_work::project_routing::for_thread(state, context, thread)
        .await
        .map_err(hidden)?;
    let mut tx = state.pool.begin().await?;
    crate::intelligence::knowledge::guard(&state, &mut tx, &context, thread, "comment", true)
        .await?;
    tx.commit().await?;
    Ok(state)
}

/// A refusal to show a thread reads as if it did not exist.
fn hidden(error: AppError) -> AppError {
    match error {
        AppError::Forbidden => AppError::NotFound,
        error => error,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PickUpMessage {
    message_id: Uuid,
    operation_id: String,
    agent: Option<String>,
}

/// A pickup on a teammate message. A message that names a thread is picked up on its thread
/// entry; one with no thread has no bubble, so it is acknowledged as seen, as the message's own
/// route does without a reply.
async fn pick_up_message(
    state: &AppState,
    grant: &Grant,
    input: PickUpMessage,
) -> AppResult<Value> {
    refuse_agent_only_labels(input.agent.as_deref())?;
    let found: Option<(Option<Uuid>, Option<Uuid>)> = sqlx::query_as("SELECT t.thread_id,(SELECT e.id FROM thread_activity e WHERE e.org_id=t.org_id AND e.kind='message' AND e.subject_kind='message' AND e.subject_id=t.id::text ORDER BY e.created_at LIMIT 1) FROM team_messages t WHERE t.id=$1 AND t.org_id=$2 AND (t.sender_id=$3 OR EXISTS(SELECT 1 FROM team_message_recipients r WHERE r.message_id=t.id AND r.recipient_id=$3))")
        .bind(input.message_id)
        .bind(grant.org_id)
        .bind(grant.actor_id)
        .fetch_optional(&state.pool)
        .await?;
    let Some((thread, entry_id)) = found else {
        return Err(AppError::NotFound);
    };
    match (thread, entry_id) {
        (Some(thread_id), Some(entry_id)) => {
            let mut read = pick_up(
                state,
                grant,
                PickUp {
                    thread_id,
                    entry_id,
                    operation_id: input.operation_id,
                    agent: input.agent,
                    outcome: None,
                    note: None,
                },
            )
            .await?;
            read["messageId"] = json!(input.message_id);
            Ok(read)
        }
        _ => {
            let mut reply = crate::team_messages::execute(
                state,
                grant,
                "messages.respond",
                &json!({"messageId": input.message_id, "operationId": format!("pickup:{}", input.operation_id)}),
            )
            .await?;
            reply["guidance"] = json!(
                "This message names no thread, so it was acknowledged as seen for you; its sender hears of it as from any acknowledgement."
            );
            Ok(reply)
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EntryRead {
    thread_id: Option<Uuid>,
    entry_id: Uuid,
}

/// One entry, read under the member's access to the thread it is on (or, for an entry about a
/// document on no thread, the project the document is in) and to every document it names. Each
/// live event, webhook and direct message about an entry is read here first.
async fn entry(state: &AppState, grant: &Grant, input: EntryRead) -> AppResult<Value> {
    let mut conn = state.pool.acquire().await?;
    let (entry, thread, project) = super::entry(&mut conn, grant.org_id, input.entry_id)
        .await?
        .ok_or(AppError::NotFound)?;
    if input.thread_id.is_some() && input.thread_id != thread {
        return Err(AppError::NotFound);
    }
    match thread {
        Some(thread) => {
            external_agents::target(state, grant, &json!({"threadId": thread}), "threadId")
                .await
                .map_err(|_| AppError::NotFound)?;
        }
        None if project == Some(grant.project_id) => state
            .authz
            .check(grant.actor_id, grant.org_id, grant.project_id, "read")
            .await
            .map_err(|_| AppError::NotFound)?,
        None => return Err(AppError::NotFound),
    }
    if !super::readers::shows(state, &mut conn, grant, &entry).await? {
        return Err(AppError::NotFound);
    }
    let mut entry = entry;
    // Images and videos it shows, with links issued to this reader.
    with_reader_media(state, grant, std::slice::from_mut(&mut entry)).await?;
    entry["you"] =
        super::subscription(&mut conn, thread.unwrap_or_default(), grant.actor_id).await?;
    Ok(entry)
}

/// Follows a thread the member can read, or stops following it. Following again after an
/// unsubscribe is the member's own choice; acting on the thread never makes it.
async fn follow(state: &AppState, grant: &Grant, args: &Value, on: bool) -> AppResult<Value> {
    let thread = external_agents::target(state, grant, args, "threadId").await?;
    let mut tx = state.pool.begin().await?;
    if on {
        super::subscribe(
            &mut tx,
            grant.org_id,
            thread,
            &[grant.actor_id],
            Reason::Subscribed,
        )
        .await?;
    } else {
        super::unsubscribe(
            &mut tx,
            grant.org_id,
            thread,
            grant.actor_id,
            "unsubscribed",
        )
        .await?;
    }
    let you = super::subscription(&mut tx, thread, grant.actor_id).await?;
    tx.commit().await?;
    let said = if on {
        "You follow this thread: your agent hears about joins, messages to you, proposals, decisions, revisions, changes and the outcome, except your own actions."
    } else {
        "You no longer follow this thread. Messages and review requests addressed to you still reach you. Joining it again or create threads/<threadId>/subscription follows it again."
    };
    Ok(json!({"threadId": thread, "you": you, "guidance": said}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddParticipant {
    thread_id: Uuid,
    member_id: Uuid,
    operation_id: String,
}

/// Puts a teammate who can already read the thread on its people list, by someone who manages
/// access to it. It grants nothing: unlike Studio's Add person, which gives a participant role,
/// a teammate who cannot read the thread is refused with the way to get them access. They are
/// told through `thread.activity` and follow the thread.
async fn add_participant(
    state: &AppState,
    grant: &Grant,
    input: AddParticipant,
) -> AppResult<Value> {
    let thread = external_agents::target(
        state,
        grant,
        &json!({"threadId": input.thread_id}),
        "threadId",
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            grant.actor_id,
            grant.org_id,
            thread,
            "manage_access",
        )
        .await?;
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&mut *tx)
        .await?;
    let readers = state
        .authz
        .filter_actors_in_tx(&mut tx, grant.org_id, thread, vec![input.member_id], "read")
        .await?;
    if readers.is_empty() {
        let share = project
            .map(|project| format!(" (or update projects/{project}/settings/project/access/share)"))
            .unwrap_or_default();
        return Err(AppError::Invalid(format!(
            "That teammate cannot read this thread, so they were not added and no access was given. An admin of this instance gives them access to the thread's project in Settings > Access{share}; then add them again."
        )));
    }
    let added = sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'member') ON CONFLICT(thread_id,user_id) DO NOTHING")
        .bind(thread)
        .bind(input.member_id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;
    if added {
        super::record(
            &mut tx,
            Entry {
                org: grant.org_id,
                project,
                thread: Some(thread),
                actor: Some(grant.actor_id),
                kind: "participant_added",
                subject: Some(Subject::Member(input.member_id)),
                addressed: vec![input.member_id],
                body: None,
                data: json!({"role": "member"}),
                operation: format!(
                    "participant_added:{thread}:{}:{}",
                    grant.actor_id, input.operation_id
                ),
            },
        )
        .await?;
        super::subscribe(
            &mut tx,
            grant.org_id,
            thread,
            &[input.member_id],
            Reason::Added,
        )
        .await?;
    }
    tx.commit().await?;
    Ok(json!({
        "threadId": thread,
        "added": added,
        "involved": crate::workspace::join::involved(state, grant.org_id, thread).await?,
        "note": if added { "They are on the thread's people list, follow it, and were told. Adding them gave no access: they could already read it." } else { "They were already on the thread's people list; nothing changed." },
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoveParticipant {
    thread_id: Uuid,
    member_id: Uuid,
    operation_id: String,
}

/// Takes a participant off the thread's people list. It is a record, not access control: a
/// project member still reads a project-scoped thread.
async fn remove_participant(
    state: &AppState,
    grant: &Grant,
    input: RemoveParticipant,
) -> AppResult<Value> {
    let thread = external_agents::target(
        state,
        grant,
        &json!({"threadId": input.thread_id}),
        "threadId",
    )
    .await?;
    let listed: Option<String> = sqlx::query_scalar(
        "SELECT role FROM workspace_thread_members WHERE thread_id=$1 AND user_id=$2",
    )
    .bind(thread)
    .bind(input.member_id)
    .fetch_optional(&state.pool)
    .await?;
    if listed.is_none() {
        return Err(AppError::Invalid(
            "That member is not on this thread's people list. Read threads/<threadId> for involved.members.".into(),
        ));
    }
    Box::pin(crate::workspace::execute_command(
        state,
        grant.actor_id,
        thread,
        crate::workspace::Command {
            operation_id: input.operation_id,
            expected_version: None,
            action: "remove_participant".into(),
            payload: json!({"userId": input.member_id}),
        },
    ))
    .await?;
    Ok(json!({
        "threadId": thread,
        "removed": input.member_id,
        "involved": crate::workspace::join::involved(state, grant.org_id, thread).await?,
        "note": "Removing someone is a record, not access control: a project member can still read this thread.",
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommentDocument {
    id: Uuid,
    operation_id: String,
    body: String,
    #[serde(default)]
    via: Option<String>,
}

/// A comment on a document (usually a proposal): it shows on the document and on the thread
/// the document is on, and reaches whoever proposed it and its named deciders.
async fn comment_document(
    state: &AppState,
    grant: &Grant,
    input: CommentDocument,
) -> AppResult<Value> {
    let read =
        crate::knowledge_files::execute(state, grant, "knowledge.get", &json!({"id": input.id}))
            .await?;
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.project_id, "comment")
        .await?;
    let document = &read["document"];
    let mut addressed: Vec<Uuid> = document["deciders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().and_then(|id| Uuid::parse_str(id).ok()))
        .collect();
    if let Some(by) = read["proposedBy"]["actorId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    {
        addressed.push(by);
    }
    let mut tx = state.pool.begin().await?;
    let thread = super::document_thread(&mut tx, input.id).await?;
    let mut data = json!({"title": document["title"], "revision": document["revision"]});
    if let Some(via) = input.via.as_deref().filter(|v| *v == "slack") {
        data["via"] = json!(via);
    }
    let id = super::record(
        &mut tx,
        Entry {
            org: grant.org_id,
            project: Some(grant.project_id),
            thread,
            actor: Some(grant.actor_id),
            kind: "comment",
            subject: Some(Subject::Document(input.id)),
            addressed,
            body: Some(&input.body),
            data,
            operation: format!("comment:{}:{}", grant.actor_id, input.operation_id),
        },
    )
    .await?;
    if let Some(thread) = thread {
        super::take_part(
            &mut tx,
            grant.org_id,
            thread,
            grant.actor_id,
            Reason::Commented,
        )
        .await?;
    }
    let discussion =
        super::subject_entries(&mut tx, grant.org_id, Subject::Document(input.id)).await?;
    tx.commit().await?;
    Ok(json!({"entryId": id, "documentId": input.id, "threadId": thread, "discussion": discussion}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ShareDocument {
    pub id: Uuid,
    pub operation_id: String,
    pub member_id: Uuid,
    pub note: Option<String>,
}

/// Who shares a document, in which project: the member's own access.
pub(crate) struct Sharer {
    pub actor: Uuid,
    pub org: Uuid,
    pub project: Uuid,
}

/// Shares a document the sharer read (`read`, as `knowledge.get` returns it) with a teammate
/// who can read the project. On a proposal it asks them to review or decide: the entry is a
/// `review_requested`, they follow its thread as a reviewer, and the proposal waits on them
/// (`waiting_on`). On anything else it only tells them (`shared`). Studio's Share button and
/// `create knowledge/<documentId>/shares` both come here. It grants nothing and does not
/// change the document: deciding still needs approve.
pub(crate) async fn share_document(
    state: &AppState,
    sharer: Sharer,
    read: &Value,
    input: ShareDocument,
) -> AppResult<Value> {
    if input.member_id == sharer.actor {
        return Err(AppError::Invalid(
            "Share it with a teammate, not yourself. Use a memberId from read teammates.".into(),
        ));
    }
    state
        .authz
        .check(sharer.actor, sharer.org, sharer.project, "comment")
        .await?;
    let document = &read["document"];
    let proposal = document["standing"] == "proposed";
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let mut tx = state.pool.begin().await?;
    let readers = state
        .authz
        .filter_actors_in_tx(
            &mut tx,
            sharer.org,
            sharer.project,
            vec![input.member_id],
            "read",
        )
        .await?;
    if readers.is_empty() {
        return Err(AppError::Invalid(
            "That teammate cannot read this project. Nothing was shared. Use a memberId from read teammates.".into(),
        ));
    }
    let thread = super::document_thread(&mut tx, input.id).await?;
    let id = super::record(
        &mut tx,
        Entry {
            org: sharer.org,
            project: Some(sharer.project),
            thread,
            actor: Some(sharer.actor),
            kind: if proposal { "review_requested" } else { "shared" },
            subject: Some(Subject::Document(input.id)),
            addressed: vec![input.member_id],
            body: note,
            data: json!({"title": document["title"], "revision": read["revision"], "standing": document["standing"]}),
            operation: format!("share:{}:{}", sharer.actor, input.operation_id),
        },
    )
    .await?;
    if let Some(thread) = thread {
        if proposal {
            super::subscribe(
                &mut tx,
                sharer.org,
                thread,
                &[input.member_id],
                Reason::Reviewer,
            )
            .await?;
        }
        super::subscribe(&mut tx, sharer.org, thread, &[sharer.actor], Reason::Posted).await?;
    }
    let shared = shared_with(&mut tx, sharer.org, input.id).await?;
    tx.commit().await?;
    let note = if proposal {
        "Asking for a review grants nothing: accepting still needs approve. They can comment or decide."
    } else {
        "Sharing only tells them. It grants nothing."
    };
    Ok(
        json!({"entryId": id, "documentId": input.id, "threadId": thread,
        "asked": if proposal { "review" } else { "read" }, "sharedWith": shared, "note": note}),
    )
}

/// Who a document was shared with, by whom and when, newest share per person, and whether
/// they were asked to review it (a proposal) or only told.
pub(crate) async fn shared_with(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    document: Uuid,
) -> AppResult<Vec<Value>> {
    let entries = super::subject_entries(conn, org, Subject::Document(document)).await?;
    let mut out: Vec<Value> = Vec::new();
    for entry in entries
        .iter()
        .rev()
        .filter(|e| e["kind"] == "review_requested" || e["kind"] == "shared")
    {
        for person in entry["to"].as_array().into_iter().flatten() {
            if out.iter().any(|r| r["memberId"] == person["memberId"]) {
                continue;
            }
            out.push(
                json!({"memberId": person["memberId"], "name": person["name"],
                "review": entry["kind"] == "review_requested",
                "sharedBy": entry["by"], "at": entry["at"], "note": entry["body"]}),
            );
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommentChange {
    change_id: String,
    operation_id: String,
    body: String,
    /// `help` for a help entry about the change (`super::help`).
    kind: Option<String>,
}

/// A change the member can read, with its thread and whoever raised it.
async fn readable_change(
    state: &AppState,
    grant: &Grant,
    change: &str,
) -> AppResult<(Value, Option<Uuid>, Option<Uuid>)> {
    let read = crate::source::change_as_member(state, grant, change).await?;
    let thread = read["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok());
    // The read already names a raised change by its own title (`source::change_title`).
    let raiser: Option<Uuid> = match change
        .strip_prefix("submission:")
        .and_then(|id| Uuid::parse_str(id).ok())
    {
        Some(id) => {
            sqlx::query_scalar(
                "SELECT requested_by FROM source_submissions WHERE id=$1 AND project_id=$2",
            )
            .bind(id)
            .bind(grant.project_id)
            .fetch_optional(&state.pool)
            .await?
        }
        None => None,
    };
    Ok((read, thread, raiser))
}

/// A comment on a change: it shows on the change and on its thread, and reaches whoever
/// raised it. It grants nothing; merging keeps its own permission.
async fn comment_change(state: &AppState, grant: &Grant, input: CommentChange) -> AppResult<Value> {
    let (change, thread, raiser) = readable_change(state, grant, &input.change_id).await?;
    if change["provider"].as_str() != Some("our_git") {
        let message = match change["url"].as_str().filter(|url| !url.is_empty()) {
            Some(url) => format!("Review comments for this change go on its pull request: {url}."),
            None => "Review comments for this change go on its pull request.".into(),
        };
        return Err(AppError::Invalid(message));
    }
    let Some(thread) = thread else {
        return Err(AppError::Invalid(
            "This change is on no thread, so it has no conversation. Comment on its pull request instead.".into(),
        ));
    };
    state
        .authz
        .check(grant.actor_id, grant.org_id, thread, "comment")
        .await?;
    let help = super::help::requested(input.kind.as_deref())?;
    // An agent's review is information even when it acts for the member who raised the change.
    let mut data =
        json!({"title": change["title"], "headSha": change["headSha"], "connection": grant.id});
    if help {
        data["kind"] = json!(super::help::KIND);
    }
    let mut tx = state.pool.begin().await?;
    let id = super::record(
        &mut tx,
        Entry {
            org: grant.org_id,
            project: Some(grant.project_id),
            thread: Some(thread),
            actor: Some(grant.actor_id),
            kind: "comment",
            subject: Some(Subject::Change(&input.change_id)),
            addressed: raiser.into_iter().collect(),
            body: Some(&input.body),
            data,
            operation: format!("comment:{}:{}", grant.actor_id, input.operation_id),
        },
    )
    .await?;
    super::take_part(
        &mut tx,
        grant.org_id,
        thread,
        grant.actor_id,
        Reason::Commented,
    )
    .await?;
    let discussion =
        super::subject_entries(&mut tx, grant.org_id, Subject::Change(&input.change_id)).await?;
    tx.commit().await?;
    let mut read = json!({"entryId": id, "changeId": input.change_id, "threadId": thread, "discussion": discussion});
    if help {
        let steered = steer_help(state, grant, thread, id, &input.body).await;
        read["delivery"] = json!(if steered { "steered" } else { "none" });
        read["guidance"] = json!(help_guidance(steered));
    }
    Ok(read)
}

/// Chief's review comment on a Source change: enforces `git_read` on the change, `audience_read`
/// and `comment` on its thread, and never approves or merges.
pub(crate) async fn native_comment_change(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    project_id: Uuid,
    change_id: &str,
    operation_id: &str,
    body: &str,
) -> AppResult<Value> {
    crate::integrations::operations::validate_operation(operation_id)?;
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 16_000 {
        return Err(AppError::Invalid(
            "Write a comment between 1 and 16000 characters.".into(),
        ));
    }
    let change = crate::source::change_for_actor(
        state,
        context.actor_id,
        context.organization_id,
        project_id,
        change_id,
    )
    .await?;
    if change["provider"].as_str() != Some("our_git") {
        let message = match change["url"].as_str().filter(|url| !url.is_empty()) {
            Some(url) => format!("Review comments for this change go on its pull request: {url}."),
            None => "Review comments for this change go on its pull request.".into(),
        };
        return Err(AppError::Invalid(message));
    }
    let Some(thread) = change["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Err(AppError::Invalid(
            "This change is on no thread, so it has no conversation. Comment on its pull request instead.".into(),
        ));
    };
    crate::intelligence::workspace::audience_read(state, context, thread).await?;
    state
        .authz
        .check(context.actor_id, context.organization_id, thread, "comment")
        .await?;
    let raiser: Option<Uuid> = match change_id
        .strip_prefix("submission:")
        .and_then(|id| Uuid::parse_str(id).ok())
    {
        Some(id) => {
            sqlx::query_scalar(
                "SELECT requested_by FROM source_submissions WHERE id=$1 AND project_id=$2",
            )
            .bind(id)
            .bind(project_id)
            .fetch_optional(&state.pool)
            .await?
        }
        None => None,
    };
    let scoped_op = match context.conversation_id {
        Some(conversation) => {
            format!(
                "chief:{conversation}:comment:{}:{operation_id}",
                context.actor_id
            )
        }
        None => format!("comment:{}:{operation_id}", context.actor_id),
    };
    let mut tx = state.pool.begin().await?;
    let id = super::record(
        &mut tx,
        Entry {
            org: context.organization_id,
            project: Some(project_id),
            thread: Some(thread),
            actor: Some(context.actor_id),
            kind: "comment",
            subject: Some(Subject::Change(change_id)),
            addressed: raiser.into_iter().collect(),
            body: Some(trimmed),
            data: json!({"title": change["title"], "headSha": change["headSha"]}),
            operation: scoped_op,
        },
    )
    .await?;
    super::take_part(
        &mut tx,
        context.organization_id,
        thread,
        context.actor_id,
        Reason::Commented,
    )
    .await?;
    let mut discussion =
        super::subject_entries(&mut tx, context.organization_id, Subject::Change(change_id))
            .await?;
    tx.commit().await?;
    const MAX_DISCUSSION: usize = 50;
    let discussion_truncated = discussion.len() > MAX_DISCUSSION;
    if discussion_truncated {
        let drop_count = discussion.len() - MAX_DISCUSSION;
        discussion.drain(..drop_count);
    }
    let studio_url = crate::system_mcp::links::change(state.config.origin(), project_id, change_id);
    Ok(json!({
        "entryId": id,
        "changeId": change_id,
        "threadId": thread,
        "studioUrl": studio_url,
        "discussion": discussion,
        "discussionTruncated": discussion_truncated,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AskReview {
    change_id: String,
    operation_id: String,
    member_id: Uuid,
    note: Option<String>,
}

/// What a review request says about its change, so the reviewer's card names who raised it,
/// its repository, its size, its evidence and where approving merges it.
fn review_facts(change: &Value, studio_url: &str, raiser: Option<Uuid>) -> Value {
    let files = change["files"].as_array();
    // Unknown line counts stay unknown, so the card never says "+0 −0" for them.
    let total = |key: &str| {
        files
            .filter(|files| files.iter().any(|file| file[key].is_u64()))
            .map(|files| {
                files
                    .iter()
                    .filter_map(|file| file[key].as_u64())
                    .sum::<u64>()
            })
    };
    let evidence = change["evidenceCheck"]
        .as_object()
        .filter(|check| check.get("state").and_then(Value::as_str) != Some("notRequired"))
        .and_then(|check| check.get("label").cloned());
    json!({"title": change["title"], "headSha": change["headSha"],
        "studioUrl": studio_url, "state": change["state"],
        "threadTitle": change["threadTitle"], "fileCount": files.map(Vec::len),
        "additions": total("additions"), "deletions": total("deletions"),
        "repository": change["repository"], "baseBranch": change["baseBranch"],
        "requestedBy": change["author"], "evidence": evidence,
        "requestedById": raiser})
}

/// Asks a named teammate who can read the change's thread to review it. They hear of it and
/// follow the thread; it adds no merge authority.
async fn ask_review(state: &AppState, grant: &Grant, input: AskReview) -> AppResult<Value> {
    if input.member_id == grant.actor_id {
        return Err(AppError::Invalid(
            "Ask a teammate, not yourself. Use a memberId from read teammates.".into(),
        ));
    }
    let (change, thread, raiser) = readable_change(state, grant, &input.change_id).await?;
    let studio_url =
        crate::system_mcp::links::change(state.config.origin(), grant.project_id, &input.change_id);
    let Some(thread) = thread else {
        return Err(AppError::Invalid(
            "This change is on no thread. Ask for a review on its pull request instead.".into(),
        ));
    };
    state
        .authz
        .check(grant.actor_id, grant.org_id, thread, "comment")
        .await?;
    let mut tx = state.pool.begin().await?;
    let readers = state
        .authz
        .filter_actors_in_tx(&mut tx, grant.org_id, thread, vec![input.member_id], "read")
        .await?;
    if readers.is_empty() {
        return Err(AppError::Invalid(
            "That teammate cannot read this change's thread. Nothing was asked. Use a memberId from read teammates who can read the thread.".into(),
        ));
    }
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let id = super::record(
        &mut tx,
        Entry {
            org: grant.org_id,
            project: Some(grant.project_id),
            thread: Some(thread),
            actor: Some(grant.actor_id),
            kind: "review_requested",
            subject: Some(Subject::Change(&input.change_id)),
            addressed: vec![input.member_id],
            body: note,
            data: review_facts(&change, &studio_url, raiser),
            operation: format!("review:{}:{}", grant.actor_id, input.operation_id),
        },
    )
    .await?;
    super::subscribe(
        &mut tx,
        grant.org_id,
        thread,
        &[input.member_id],
        Reason::Reviewer,
    )
    .await?;
    super::subscribe(
        &mut tx,
        grant.org_id,
        thread,
        &[grant.actor_id],
        Reason::Posted,
    )
    .await?;
    let reviewers = reviewers(&mut tx, grant.org_id, &input.change_id).await?;
    tx.commit().await?;
    Ok(
        json!({"entryId": id, "changeId": input.change_id, "threadId": thread, "reviewers": reviewers,
        "note": "Asking for a review grants nothing: approving still needs Merge Git."}),
    )
}

/// Who was asked to review a change, by whom and when, newest request per reviewer.
pub(crate) async fn reviewers(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    change: &str,
) -> AppResult<Vec<Value>> {
    let entries = super::subject_entries(conn, org, Subject::Change(change)).await?;
    let mut out: Vec<Value> = Vec::new();
    let mut decided = Vec::new();
    for entry in entries.iter().rev().filter(|entry| {
        matches!(
            entry["kind"].as_str(),
            Some("review_requested" | "review_withdrawn")
        )
    }) {
        for reviewer in entry["to"].as_array().into_iter().flatten() {
            let member = &reviewer["memberId"];
            if decided.iter().any(|id| id == member) {
                continue;
            }
            decided.push(member.clone());
            if entry["kind"] != "review_requested" {
                continue;
            }
            out.push(
                json!({"memberId": reviewer["memberId"], "name": reviewer["name"],
                "askedBy": entry["by"], "at": entry["at"], "note": entry["body"]}),
            );
        }
    }
    Ok(out)
}

/// Takes a named reviewer off the change. They stop showing in `reviewers`. Asking them
/// again puts them back. It grants nothing, and taking someone who is not a reviewer off
/// changes nothing.
async fn withdraw_review(state: &AppState, grant: &Grant, input: AskReview) -> AppResult<Value> {
    if input.member_id == grant.actor_id {
        return Err(AppError::Invalid(
            "Name the reviewer to take off, not yourself.".into(),
        ));
    }
    let (change, thread, _) = readable_change(state, grant, &input.change_id).await?;
    let Some(thread) = thread else {
        return Err(AppError::Invalid(
            "This change is on no thread. Take a reviewer off its pull request instead.".into(),
        ));
    };
    state
        .authz
        .check(grant.actor_id, grant.org_id, thread, "comment")
        .await?;
    let mut tx = state.pool.begin().await?;
    let current = reviewers(&mut tx, grant.org_id, &input.change_id).await?;
    let named = current
        .iter()
        .any(|reviewer| reviewer["memberId"] == input.member_id.to_string());
    if named {
        super::record(
            &mut tx,
            Entry {
                org: grant.org_id,
                project: Some(grant.project_id),
                thread: Some(thread),
                actor: Some(grant.actor_id),
                kind: "review_withdrawn",
                subject: Some(Subject::Change(&input.change_id)),
                addressed: vec![input.member_id],
                body: None,
                data: json!({"title": change["title"], "headSha": change["headSha"]}),
                operation: format!("review-off:{}:{}", grant.actor_id, input.operation_id),
            },
        )
        .await?;
    }
    let reviewers = reviewers(&mut tx, grant.org_id, &input.change_id).await?;
    tx.commit().await?;
    Ok(
        json!({"changeId": input.change_id, "threadId": thread, "removed": named, "reviewers": reviewers}),
    )
}

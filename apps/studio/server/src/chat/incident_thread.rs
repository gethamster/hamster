//! Which of Hamster's own incident messages a Slack thread is under, and who reads an answer
//! given in a conversation. Both come from Studio's own rows, never from message text.

use super::{Install, Message, Provider};
use crate::{
    AppState, error::AppResult, integrations::conversations::readers::only_asker,
    intelligence::ExecutionContext, system_mcp::links,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// Where a Slack turn's stored `chat` keeps its [`Place`]. It holds only what a retried event
/// writes again: the message's incidents can grow, so they are read when needed.
const PLACE: &str = "slackThread";

/// One Slack thread: what Slack calls the channel and the timestamp of its first message.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Place {
    install: Uuid,
    conversation: String,
    thread: String,
}

/// The incidents one of Hamster's messages is about, the one it first told of first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Told {
    pub project: Uuid,
    pub incidents: Vec<Uuid>,
}

/// Who reads what the agent answers in a conversation, besides `ExecutionContext::audience`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Readers {
    /// The person who asks, alone.
    Asker,
    /// Others who may open the conversation too. They read its project, maybe no other.
    Others,
    /// Everyone in this channel of this install.
    Channel(Uuid, String),
    /// A shared conversation whose channel Studio cannot tell.
    Unknown,
}

/// Stores the Slack thread a turn came from with the turn.
pub(super) fn mark(chat: &mut Value, install: &Install, message: &Message) {
    chat[PLACE] = json!({
        "install": install.id,
        "conversation": message.conversation,
        "thread": message.thread,
    });
}

fn stored(chat: &Value) -> Option<Place> {
    Place::deserialize(&chat[PLACE]).ok()
}

/// The project of the incident message this reply is under.
pub(super) async fn project_of(
    pool: &PgPool,
    install: &Install,
    message: &Message,
) -> AppResult<Option<Uuid>> {
    if !message.in_thread {
        return Ok(None);
    }
    let place = Place {
        install: install.id,
        conversation: message.conversation.clone(),
        thread: message.thread.clone(),
    };
    let mut conn = pool.acquire().await?;
    Ok(told(&mut conn, &place).await?.map(|told| told.project))
}

/// The incidents of the message that starts this thread: a channel post with the incidents that
/// joined it, or a direct message. `None` for any other thread, and once the row is pruned.
async fn told(conn: &mut sqlx::PgConnection, place: &Place) -> AppResult<Option<Told>> {
    let posted: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT p.project_id, i.target_id FROM chat_channel_posts p \
         JOIN chat_channel_posts i ON i.install_id=p.install_id AND i.channel_id=p.channel_id \
           AND i.kind=p.kind AND i.project_id=p.project_id \
           AND (i.target_id=p.target_id OR (i.state='joined' AND i.detail->>'leader'=p.target_id::text)) \
         WHERE p.install_id=$1 AND p.channel_id=$2 AND p.kind='incident' AND p.message_ts=$3 \
         ORDER BY i.target_id<>p.target_id, i.created_at, i.target_id",
    )
    .bind(place.install)
    .bind(&place.conversation)
    .bind(&place.thread)
    .fetch_all(&mut *conn)
    .await?;
    if let Some((project, _)) = posted.first() {
        return Ok(Some(Told {
            project: *project,
            incidents: posted.iter().map(|(_, incident)| *incident).collect(),
        }));
    }
    let notice: Option<(Uuid, Value)> = sqlx::query_as(
        "SELECT target_id, detail->'incidents' FROM chat_prompts \
         WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3 AND kind='notice' \
           AND detail ? 'incidents' ORDER BY created_at DESC LIMIT 1",
    )
    .bind(place.install)
    .bind(&place.conversation)
    .bind(&place.thread)
    .fetch_optional(conn)
    .await?;
    Ok(notice.and_then(|(project, ids)| {
        let incidents: Vec<Uuid> = ids
            .as_array()?
            .iter()
            .filter_map(|id| id.as_str()?.parse().ok())
            .collect();
        (!incidents.is_empty()).then_some(Told { project, incidents })
    }))
}

/// The Slack thread a conversation's latest chat message came from, else the channel thread the
/// conversation started in: a turn from before [`PLACE`] was stored has only that.
async fn place_of(pool: &PgPool, org: Uuid, conversation: Uuid) -> AppResult<Option<Place>> {
    let chat: Option<Value> = sqlx::query_scalar(
        "SELECT request->'chat' FROM backend_operations \
         WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' AND request->'chat' ? $3 \
         ORDER BY created_at DESC, operation_id DESC LIMIT 1",
    )
    .bind(org)
    .bind(conversation)
    .bind(PLACE)
    .fetch_optional(pool)
    .await?;
    if let Some(place) = chat.as_ref().and_then(stored) {
        return Ok(Some(place));
    }
    Ok(sqlx::query(
        "SELECT o.install_id,o.conversation_id,o.thread_id FROM chat_ask_origins o \
         JOIN chat_installs i ON i.id=o.install_id AND i.org_id=$1 WHERE o.agent_conversation_id=$2",
    )
    .bind(org)
    .bind(conversation)
    .fetch_optional(pool)
    .await?
    .map(|row| Place {
        install: row.get("install_id"),
        conversation: row.get("conversation_id"),
        thread: row.get("thread_id"),
    }))
}

/// The incidents "here" means in this conversation.
pub(crate) async fn here(pool: &PgPool, context: &ExecutionContext) -> AppResult<Option<Told>> {
    let Some(conversation) = context.conversation_id else {
        return Ok(None);
    };
    match place_of(pool, context.organization_id, conversation).await? {
        Some(place) => {
            let mut conn = pool.acquire().await?;
            told(&mut conn, &place).await
        }
        None => Ok(None),
    }
}

pub(crate) async fn readers(pool: &PgPool, context: &ExecutionContext) -> AppResult<Readers> {
    let Some(conversation) = context.conversation_id else {
        return Ok(Readers::Asker);
    };
    let (actor, org) = (context.actor_id, context.organization_id);
    if only_asker(pool, actor, org, Some(conversation)).await? {
        return Ok(Readers::Asker);
    }
    if let Some(place) = place_of(pool, org, conversation).await? {
        return Ok(
            if Provider::Slack.private_conversation(&place.conversation) {
                Readers::Others
            } else {
                Readers::Channel(place.install, place.conversation)
            },
        );
    }
    let shared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_conversations c JOIN chat_ask_audiences a \
           ON a.org_id=c.org_id AND a.actor_id=c.creator_id AND a.creation_operation=c.creation_operation \
         WHERE c.id=$1)",
    )
    .bind(conversation)
    .fetch_one(pool)
    .await?;
    Ok(if shared {
        Readers::Unknown
    } else {
        Readers::Others
    })
}

/// What the agent is told about a message in a thread under an incident message. The same words
/// however many incidents join the message, so a retried delivery sends the same input.
pub(crate) async fn host_entry(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    chat: Option<&Value>,
) -> AppResult<Option<String>> {
    let Some(place) = chat.and_then(stored) else {
        return Ok(None);
    };
    let Some(told) = told(conn, &place).await? else {
        return Ok(None);
    };
    Ok(told.incidents.first().map(|first| {
        let origin = state.config.origin();
        format!(
            "{} This Slack thread is under {}'s own message about production incidents. \"This\" and \"here\" mean them. The first one is {}. If the message is about more than one, all are at {}. Give the person the matching link with your answer.",
            crate::integrations::conversations::host_context::PREFIX,
            studio_core::product_name!(),
            links::incident(origin, told.project, &first.to_string()),
            links::signals_incidents(origin, told.project),
        )
    }))
}

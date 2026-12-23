//! Who sent the turn a Chief tool call belongs to.
//!
//! A participant's turn in someone else's Chief conversation (`readers`) runs in the starter's
//! session and acts as the participant, because the agent signs its calls with the turn's
//! speaker. An agent from before that (`speaker`) would sign them as the starter instead.
//! Studio sends no participant turn to such an agent, and as a second line it refuses a call
//! signed as the starter during a turn a participant sent: the agent's own `message.received`
//! event names the turn and the deliveries it carries, and each delivery maps back to the
//! message Studio recorded and its sender.
use super::{Conversation, transcripts};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use std::collections::{BTreeSet, HashMap};
use std::sync::{LazyLock, Mutex};
use uuid::Uuid;

/// Turns whose senders are known, per conversation and turn; past it the cache starts over.
const CAPACITY: usize = 4096;
/// The most recent sent messages a turn's deliveries are matched against.
const RECENT_MESSAGES: i64 = 500;

static SENDERS: LazyLock<Mutex<HashMap<(Uuid, String), BTreeSet<Uuid>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Refuses a call signed as the starter (`creator`) of Chief conversation `id` in `org` that
/// belongs to turn `turn`, when a participant sent that turn, also when the turn batches the
/// starter's own message with theirs: a participant's words never run on the starter's
/// permissions, and the refusal reaches the model as a failed call. A conversation no
/// participant ever sent to passes. In one they did, a call with no turn (an agent from before
/// turn ids) and a turn Studio cannot find pass and are logged: Studio never sent a
/// participant's turn to an agent that signs it as the starter, so this only backs that up.
pub(crate) async fn refuse_starter_call_in_participant_turn(
    state: &AppState,
    org: Uuid,
    id: Uuid,
    creator: Uuid,
    turn: Option<&str>,
) -> AppResult<()> {
    let shared: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' AND actor_id<>$3)")
        .bind(org)
        .bind(id)
        .bind(creator)
        .fetch_one(&state.pool)
        .await?;
    if !shared {
        return Ok(());
    }
    let Some(turn) = turn.filter(|t| !t.is_empty() && t.len() <= 256) else {
        tracing::warn!(conversation = %id, "a starter-signed call in a shared conversation names no turn; passed unchecked");
        return Ok(());
    };
    let senders = match remembered(id, turn) {
        Some(senders) => senders,
        None => {
            let mut found = senders(state, org, id, creator, turn).await?;
            if found.is_none() {
                // The turn's events may not be copied yet: copy them, then look again.
                let conversation = super::load_without_activity(state, creator, id, "read").await?;
                copy(state, &conversation, creator).await;
                found = senders(state, org, id, creator, turn).await?;
            }
            let Some(found) = found else {
                tracing::warn!(conversation = %id, turn, "a starter-signed call in a shared conversation names a turn Studio has not recorded; passed unchecked");
                return Ok(());
            };
            remember(id, turn, found.clone());
            found
        }
    };
    if senders.iter().any(|sender| *sender != creator) {
        tracing::warn!(conversation = %id, turn, "refused a call signed as the starter in a turn a participant sent");
        return Err(AppError::Forbidden);
    }
    Ok(())
}

async fn copy(state: &AppState, conversation: &Conversation, creator: Uuid) {
    if let Err(error) = transcripts::sync(state, conversation, creator).await {
        tracing::info!(%error, conversation = %conversation.id, "turn events not copied");
    }
}

/// The senders of turn `turn`'s deliveries, from its stored `message.received` events: `None`
/// when no such event is stored yet.
async fn senders(
    state: &AppState,
    org: Uuid,
    id: Uuid,
    creator: Uuid,
    turn: &str,
) -> AppResult<Option<BTreeSet<Uuid>>> {
    let deliveries: Vec<serde_json::Value> = sqlx::query_scalar("SELECT event->'meta'->'deliveryIds' FROM conversation_events WHERE conversation_id=$1 AND event->>'type'='message.received' AND event->'data'->>'turnId'=$2")
        .bind(id)
        .bind(turn)
        .fetch_all(&state.pool)
        .await?;
    if deliveries.is_empty() {
        return Ok(None);
    }
    let ids: BTreeSet<String> = deliveries
        .iter()
        .filter_map(|d| d.as_array())
        .flatten()
        .filter_map(|d| d.as_str().map(str::to_owned))
        .collect();
    let principal = crate::agent_access::local_principal()
        .map_err(|_| AppError::Unavailable("Studio's own identity is unavailable.".into()))?;
    let messages: Vec<(Uuid, String)> = sqlx::query_as("SELECT actor_id,operation_id FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' AND state IN ('dispatching','unknown','complete') ORDER BY updated_at DESC LIMIT $3")
        .bind(org)
        .bind(id)
        .bind(RECENT_MESSAGES)
        .fetch_all(&state.pool)
        .await?;
    // Each delivery is signed in the starter's session (`Conversation::session_actor`).
    Ok(Some(
        messages
            .into_iter()
            .filter(|(actor, operation)| {
                ids.contains(&message_delivery(
                    &principal, org, id, creator, *actor, operation,
                ))
            })
            .map(|(actor, _)| actor)
            .collect(),
    ))
}

/// The session owner signs the delivery, but the sender names the operation.
pub(crate) fn message_delivery(
    principal: &system_identity::Principal,
    org: Uuid,
    id: Uuid,
    owner: Uuid,
    sender: Uuid,
    operation: &str,
) -> String {
    crate::intelligence::presentation::eve_delivery(
        principal,
        org,
        id,
        owner,
        &format!("{sender}:{operation}"),
    )
}

fn remembered(id: Uuid, turn: &str) -> Option<BTreeSet<Uuid>> {
    SENDERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&(id, turn.to_owned()))
        .cloned()
}

fn remember(id: Uuid, turn: &str, senders: BTreeSet<Uuid>) {
    let mut known = SENDERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if known.len() >= CAPACITY {
        known.clear();
    }
    known.insert((id, turn.to_owned()), senders);
}

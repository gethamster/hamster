//! Whether the agent running a conversation acts on a participant's turn as them.
//!
//! A participant's turn in someone else's Chief conversation (`readers`) is signed with the
//! starter's session and the participant as its speaker; an agent that serves agent-harness
//! level 8 acts on it as the speaker. A sandbox keeps the agent it started with across
//! releases, and an earlier agent ignores the speaker, so there the turn would act with the
//! starter's permissions. Studio therefore sends a participant's turn only to an agent that
//! reports level 8 on `GET /version`, and refuses it otherwise
//! ([`AppError::SpeakerUnsupported`]): Slack then starts the teammate's own ask, and Hamster
//! says that only the starter can steer until Chief updates.
//!
//! The answer is kept in memory per sandbox generation: the route binding of the workspace
//! the conversation runs in. A binding is new for each generation, one generation runs one
//! agent process that keeps its build until its next start, and that agent refuses a request
//! signed for another binding, so the send reaches the agent the answer was about, never a
//! replica or a rolled-back build behind the same address. A conversation with no workspace
//! route has no such identity, so its participant turns are refused. The answer is asked
//! again after [`RECHECK`] (an agent found older after [`RECHECK_OLDER`]), and on each send
//! attempt, so a restored session or a new route is checked too. An agent that did not answer
//! is not remembered: the turn waits for it as for an unreached delivery
//! ([`AppError::AgentUnreachable`]). Studio also refuses a starter-signed call in a turn a
//! participant sent (`turns`), whatever this check found.
use super::Conversation;
use crate::error::{AppError, AppResult};
use crate::integrations::clients::{self, Clients};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The agent-harness level whose agent acts on a turn as its signed speaker.
const SPEAKER_LEVEL: u64 = 8;
/// How long an agent found serving [`SPEAKER_LEVEL`] is taken as such.
const RECHECK: Duration = Duration::from_secs(60);
/// How long an agent found older than [`SPEAKER_LEVEL`] is taken as such.
const RECHECK_OLDER: Duration = Duration::from_secs(5 * 60);
/// How long after a project is created its workspace may still be unplaced: many runs of
/// Studio's workspace sweep (`workspace::ENSURE_INTERVAL_SECONDS`).
const PLACEMENT: Duration = Duration::from_secs(5 * 60);
/// More generations than any installation runs at once; past it the cache starts over.
const CAPACITY: usize = 4096;

/// Per sandbox generation: whether its agent serves [`SPEAKER_LEVEL`], and when that was
/// learned.
static LEVELS: LazyLock<Mutex<HashMap<String, (bool, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Allows a participant's turn only on an agent that acts on it as the participant. Any
/// other turn passes without a check.
pub(super) async fn ensure(
    pool: &sqlx::PgPool,
    clients: &Clients,
    conversation: &Conversation,
) -> AppResult<()> {
    if !conversation.reader {
        return Ok(());
    }
    let Some(key) = generation(conversation) else {
        return Err(without_route(
            conversation,
            placing(pool, conversation).await?,
        ));
    };
    let speaks = match remembered(&key) {
        Some(speaks) => speaks,
        None => {
            let speaks = probe(clients, conversation)
                .await
                .ok_or(AppError::AgentUnreachable)?;
            tracing::info!(conversation = %conversation.id, generation = %key, speaks, "checked whether the conversation's agent acts on a turn as its sender");
            remember(key, speaks);
            speaks
        }
    };
    if speaks {
        Ok(())
    } else {
        tracing::info!(conversation = %conversation.id, "a participant's turn is not sent: the running agent is older than the signed speaker");
        Err(AppError::SpeakerUnsupported)
    }
}

/// A participant's turn in a conversation with no workspace route. Every Chief conversation
/// has a project, and Studio requests a workspace for every live project (on opening the
/// conversation and in its sweep, every few seconds), so a Chief conversation without one
/// has a workspace not placed yet: while it may still be (`placing`), the turn waits for it
/// as for a starting one. Past that, and on an agent outside any workspace, which has no
/// generation to check, it is refused: Slack starts the teammate's own ask, and Hamster says
/// that only the starter can steer.
fn without_route(conversation: &Conversation, placing: bool) -> AppError {
    // The application every workspace conversation runs (`workspace_conversation_predicate`).
    if conversation.application_id == "system-agent" && placing {
        tracing::info!(conversation = %conversation.id, "a participant's turn waits: the conversation's workspace is not placed yet");
        return AppError::Unavailable(crate::team_work::workspace::STARTING.into());
    }
    tracing::warn!(conversation = %conversation.id, application = %conversation.application_id, "a participant's turn is not sent: the conversation has no workspace to check its agent in");
    AppError::SpeakerUnsupported
}

/// Whether the conversation's project is live and new enough that its workspace may still be
/// placed: within [`PLACEMENT`] of its creation.
async fn placing(pool: &sqlx::PgPool, conversation: &Conversation) -> AppResult<bool> {
    let Some(project) = conversation.project else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects p JOIN resources r ON r.id=p.id AND r.org_id=p.org_id AND r.kind='project' WHERE p.id=$1 AND p.archived_at IS NULL AND r.created_at > now() - make_interval(secs => $2))")
        .bind(project)
        .bind(PLACEMENT.as_secs_f64())
        .fetch_one(pool)
        .await?)
}

/// The sandbox generation a conversation reaches: its workspace route's binding, which is new
/// for each generation and which that generation's agent verifies on every signed request.
/// `None` without a route.
fn generation(conversation: &Conversation) -> Option<String> {
    conversation
        .minion
        .as_ref()
        .map(|route| format!("binding:{}", route.binding))
}

fn remembered(key: &str) -> Option<bool> {
    let levels = LEVELS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (speaks, learned) = levels.get(key)?;
    let kept = if *speaks { RECHECK } else { RECHECK_OLDER };
    (learned.elapsed() < kept).then_some(*speaks)
}

fn remember(key: String, speaks: bool) {
    let mut levels = LEVELS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if levels.len() >= CAPACITY {
        levels.clear();
    }
    levels.insert(key, (speaks, Instant::now()));
}

/// Asks the conversation's agent which agent-harness levels it serves: `Some(true)` from
/// level 8, `Some(false)` for an agent that answers without it (one from before level 8
/// reports no levels, and an older one has no such route), `None` when no agent answered.
async fn probe(clients: &Clients, conversation: &Conversation) -> Option<bool> {
    // `/version` takes no authentication; sign as the starter, with no speaker.
    let request = clients
        .conversation_request(
            reqwest::Method::GET,
            &["version"],
            conversation,
            conversation.creator,
            None,
        )
        .ok()?;
    let (status, body) = clients::receive(request.send().await).await.ok()?;
    // An agent with no `/version` route at all is older still.
    if status == reqwest::StatusCode::NOT_FOUND {
        return Some(false);
    }
    if !status.is_success() {
        return None;
    }
    let version: serde_json::Value = serde_json::from_slice(&body).ok()?;
    if version["component"] != "agent" {
        return None;
    }
    Some(serves_speaker(&version))
}

fn serves_speaker(version: &serde_json::Value) -> bool {
    version["interfaces"]["agent-harness"]["serves"]["max"]
        .as_u64()
        .is_some_and(|max| max >= SPEAKER_LEVEL)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_agent_reporting_level_8_acts_as_the_speaker() {
        let reporting = |max: u64| json!({"component":"agent","interfaces":{"agent-harness":{"serves":{"min":4,"max":max}}}});
        assert!(serves_speaker(&reporting(8)));
        assert!(serves_speaker(&reporting(9)));
        assert!(!serves_speaker(&reporting(7)));
        // An agent from before level 8 reports no interface levels.
        assert!(!serves_speaker(
            &json!({"component":"agent","interfaces":{}})
        ));
        assert!(!serves_speaker(&json!({"component":"agent"})));
    }

    #[test]
    fn only_a_workspace_generation_is_checked_and_remembered() {
        let mut conversation = Conversation {
            id: uuid::Uuid::new_v4(),
            org: uuid::Uuid::new_v4(),
            creator: uuid::Uuid::new_v4(),
            thread: None,
            project: None,
            application_id: "system-agent".into(),
            application_revision: Some("rev-1".into()),
            tenant: "tenant".into(),
            backend_project: "profile".into(),
            runtime_url: "http://127.0.0.1:9".into(),
            session: None,
            native_external_grant: None,
            reader: true,
            steers: true,
            dream_run: None,
            minion: None,
        };
        // A shared address and a recorded revision say nothing about which build answers.
        assert_eq!(generation(&conversation), None);
        // A Chief conversation's workspace is not placed yet: the turn waits for it, and is
        // never dropped. Only an agent outside any workspace refuses it.
        assert!(matches!(
            without_route(&conversation, true),
            AppError::Unavailable(_)
        ));
        // A workspace that should long be placed never will be on its own: the turn gets the
        // plain refusal (Slack starts the teammate's own ask) instead of waiting for ever.
        assert!(matches!(
            without_route(&conversation, false),
            AppError::SpeakerUnsupported
        ));
        conversation.application_id = "legacy-agent".into();
        assert!(matches!(
            without_route(&conversation, true),
            AppError::SpeakerUnsupported
        ));
        conversation.application_id = "system-agent".into();
        let binding = uuid::Uuid::new_v4();
        conversation.minion = Some(crate::team_work::minion::Route {
            binding,
            url: "http://127.0.0.1:9".into(),
            key: "key".into(),
            revision: None,
        });
        assert_eq!(
            generation(&conversation),
            Some(format!("binding:{binding}"))
        );
    }

    #[test]
    fn every_answer_is_asked_again_after_a_while() {
        remember("test:newer".into(), true);
        remember("test:older".into(), false);
        assert_eq!(remembered("test:newer"), Some(true));
        assert_eq!(remembered("test:older"), Some(false));
        let mut levels = LEVELS.lock().unwrap();
        levels.insert("test:older".into(), (false, Instant::now() - RECHECK_OLDER));
        levels.insert("test:newer".into(), (true, Instant::now() - RECHECK));
        drop(levels);
        assert_eq!(
            remembered("test:older"),
            None,
            "an older agent is asked again"
        );
        assert_eq!(
            remembered("test:newer"),
            None,
            "a newer one is asked again too"
        );
        assert_eq!(remembered("test:unknown"), None);
    }
}

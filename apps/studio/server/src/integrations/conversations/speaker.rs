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
//! The answer is asked once per sandbox generation (its route binding and booted revision)
//! and kept in memory, so a turn reads it from the cache. An agent found older is asked
//! again after [`RECHECK_OLDER`], since a workspace that sleeps and wakes gets the current
//! agent; an agent that did not answer is not remembered.
use super::Conversation;
use crate::error::{AppError, AppResult};
use crate::integrations::clients::{self, Clients};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// The agent-harness level whose agent acts on a turn as its signed speaker.
const SPEAKER_LEVEL: u64 = 8;
/// How long an agent found older than [`SPEAKER_LEVEL`] is taken as such.
const RECHECK_OLDER: Duration = Duration::from_secs(5 * 60);
/// More generations than any installation runs at once; past it the cache starts over.
const CAPACITY: usize = 4096;

/// Per sandbox generation: whether its agent serves [`SPEAKER_LEVEL`], and when that was
/// learned.
static LEVELS: LazyLock<Mutex<HashMap<String, (bool, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Allows a participant's turn only on an agent that acts on it as the participant. Any
/// other turn passes without a check.
pub(super) async fn ensure(clients: &Clients, conversation: &Conversation) -> AppResult<()> {
    if !conversation.reader {
        return Ok(());
    }
    let key = generation(conversation);
    let speaks = match remembered(&key) {
        Some(speaks) => speaks,
        None => {
            let answer = probe(clients, conversation).await;
            if let Some(speaks) = answer {
                remember(key, speaks);
            }
            answer.unwrap_or(false)
        }
    };
    if speaks {
        Ok(())
    } else {
        tracing::info!(conversation = %conversation.id, "a participant's turn is not sent: the running agent is older than the signed speaker");
        Err(AppError::SpeakerUnsupported)
    }
}

/// The sandbox generation a conversation reaches: a workspace route's binding (new for each
/// generation) and the revision it booted with, else the agent URL and its revision.
fn generation(conversation: &Conversation) -> String {
    match &conversation.minion {
        Some(route) => format!(
            "binding:{}:{}",
            route.binding,
            route.revision.as_deref().unwrap_or_default()
        ),
        None => format!(
            "runtime:{}:{}",
            conversation.runtime_url,
            conversation
                .application_revision
                .as_deref()
                .unwrap_or_default()
        ),
    }
}

fn remembered(key: &str) -> Option<bool> {
    let levels = LEVELS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (speaks, learned) = levels.get(key)?;
    (*speaks || learned.elapsed() < RECHECK_OLDER).then_some(*speaks)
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
/// reports no levels), `None` when no agent answered.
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
    fn an_older_agent_is_asked_again_and_a_newer_one_is_kept() {
        remember("test:newer".into(), true);
        remember("test:older".into(), false);
        assert_eq!(remembered("test:newer"), Some(true));
        assert_eq!(remembered("test:older"), Some(false));
        LEVELS
            .lock()
            .unwrap()
            .insert("test:older".into(), (false, Instant::now() - RECHECK_OLDER));
        assert_eq!(remembered("test:older"), None, "asked again");
        assert_eq!(remembered("test:unknown"), None);
    }
}

//! Who besides its starter may open a Chief conversation to read it, and, when someone may
//! not, the one reason why.
//!
//! A Chief conversation belongs to the member who started it. In a shared Slack channel
//! thread each person's turn is its own ask, and Chief links its answer to that ask's
//! conversation, so the others in the thread follow a link to a conversation they did not
//! start. They may read it when all of these hold now:
//! - they can read the conversation's project;
//! - the ask came from a Slack channel thread (`chat_ask_origins`), never a direct message;
//! - their Slack account is linked to their Hamster account on that Slack app;
//! - they are a member of the Slack channel or group conversation (a public channel too:
//!   anyone who joins it reads the thread in Slack);
//! - the starter has not continued it outside Slack (in Hamster or over MCP), which would
//!   make it more than the Slack conversation.
//!
//! A conversation one person started on their own (web Chief, a direct message, MCP) stays
//! theirs alone.
//!
//! The starter can also add a member through Chief (`agent_conversation_readers`), and
//! remove them again; an added member still needs the project. Either way such a member is a
//! participant: they read the conversation and message it, and each message they send is a
//! turn that acts with their own permissions, never the starter's (the agent's signed
//! speaker, `intelligence::native_context`). Stopping it and its other actions stay the
//! starter's. [`super::authorized`] then applies the per-reader source checks it applies to
//! the starter.

use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sqlx::Row;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// The most channel members the check lists. A larger channel is not verified and stays
/// closed; the starter can still add someone through Chief.
const MAX_CHANNEL_MEMBERS: usize = 1000;
/// How long a channel membership answer is reused before Slack is asked again, so opening
/// and refreshing a conversation does not call Slack each time.
const MEMBERSHIP_FRESH: Duration = Duration::from_secs(5 * 60);
/// How old an answer may be and still stand in for a read when Slack cannot answer (rate
/// limit or outage), so reading does not flap on one failed call. A send never uses it.
const MEMBERSHIP_STALE: Duration = Duration::from_secs(30 * 60);
/// Most answers kept; the oldest half is dropped beyond it.
const MEMBERSHIP_ENTRIES: usize = 10_000;

type MembershipKey = (Uuid, String, String);
static MEMBERSHIP: LazyLock<Mutex<HashMap<MembershipKey, (bool, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Why a member who did not start a Chief conversation may read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// The starter added them through Chief.
    Added,
    /// They take part in the Slack channel thread the ask came from.
    SlackThread,
}

/// Why a member who did not start a Chief conversation may not read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// They cannot read the conversation's project.
    NoProjectAccess,
    /// The ask did not come from a Slack channel thread Hamster recorded: it was started in
    /// Hamster, by an agent, in a direct message, or before origins were recorded.
    NotFromChannelThread,
    /// The Slack app the ask came from is no longer connected.
    ChatAppRemoved,
    /// Their Slack account is not linked to their Hamster account on that Slack app.
    NotLinked,
    /// They are not a member of the Slack channel or group conversation.
    NotInChannel,
    /// Slack did not confirm the channel's members (an error).
    ChannelUnverified,
    /// The channel has more than [`MAX_CHANNEL_MEMBERS`], so its members are never listed.
    ChannelTooLarge,
    /// The starter continued the conversation outside Slack.
    ContinuedOutsideSlack,
}

impl Refusal {
    /// A stable code agents and clients can branch on.
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::NoProjectAccess => "no_project_access",
            Self::NotFromChannelThread => "not_from_channel_thread",
            Self::ChatAppRemoved => "chat_app_removed",
            Self::NotLinked => "slack_not_linked",
            Self::NotInChannel => "not_in_slack_channel",
            Self::ChannelUnverified | Self::ChannelTooLarge => "slack_channel_unverified",
            Self::ContinuedOutsideSlack => "continued_outside_slack",
        }
    }

    /// The reason in plain words, about the member who cannot open the conversation.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::NoProjectAccess => {
                "They cannot read this conversation's project in Hamster. An admin of this instance can give them access to the project."
            }
            Self::NotFromChannelThread => {
                "This conversation was not started in a Slack channel thread Hamster recorded, so only the member who started it can open it unless they add someone."
            }
            Self::ChatAppRemoved => {
                "The Slack app this conversation came from is no longer connected to Hamster, so Hamster cannot confirm who is in the thread."
            }
            Self::NotLinked => {
                "Their Slack account is not linked to their Hamster account, so Hamster cannot tell that they are in the Slack thread. They can link it by sending the Hamster app a message in Slack and following the link it sends."
            }
            Self::NotInChannel => {
                "They are not in the Slack channel or group conversation this conversation came from."
            }
            Self::ChannelUnverified | Self::ChannelTooLarge => {
                "Slack did not confirm the channel's members (the channel is too large or Slack did not answer), so Hamster keeps the conversation closed."
            }
            Self::ContinuedOutsideSlack => {
                "The member who started this conversation continued it in Hamster, so it is no longer only the Slack conversation and only they can open it unless they add someone."
            }
        }
    }
}

/// Whether `actor`, who did not start the Chief conversation `id` in `org`, may read it.
/// `Ok(Err(_))` names why not; an `Err` is a failure to check, never a refusal.
pub(crate) async fn access(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    project: Option<Uuid>,
) -> AppResult<Result<Access, Refusal>> {
    let Some(project) = project else {
        return Ok(Err(Refusal::NotFromChannelThread));
    };
    match state.authz.check(actor, org, project, "read").await {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => {
            return Ok(Err(Refusal::NoProjectAccess));
        }
        Err(error) => return Err(error),
    }
    let added: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_conversation_readers WHERE conversation_id=$1 AND member_id=$2 AND org_id=$3)",
    )
    .bind(id)
    .bind(actor)
    .bind(org)
    .fetch_one(&state.pool)
    .await?;
    if added {
        return Ok(Ok(Access::Added));
    }
    slack_thread(state, actor, org, id, MEMBERSHIP_STALE).await
}

/// Whether `actor`, who did not start the Chief conversation `id` in `org`, may send turns in
/// it: they read its project and take part in the Slack channel thread it came from, where
/// their messages carry their name. A member the starter added only reads it.
pub(crate) async fn steers(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    project: Option<Uuid>,
) -> AppResult<Result<(), Refusal>> {
    let Some(project) = project else {
        return Ok(Err(Refusal::NotFromChannelThread));
    };
    match state.authz.check(actor, org, project, "read").await {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => {
            return Ok(Err(Refusal::NoProjectAccess));
        }
        Err(error) => return Err(error),
    }
    // A send acts in the conversation, so it never rests on an answer older than a fresh
    // one: while Slack fails, a removed member stops steering after `MEMBERSHIP_FRESH`.
    Ok(slack_thread(state, actor, org, id, MEMBERSHIP_FRESH)
        .await?
        .map(|_| ()))
}

/// Whether an answer to `actor` in the conversation `id` of `org` is certain to reach `actor`
/// alone: they started it, nobody was added, and no message in it came from a Slack channel. A
/// channel with one linked member has an audience of one too, so the audience cannot tell. With
/// no conversation, or any doubt, `false`.
pub(crate) async fn only_asker(
    pool: &sqlx::PgPool,
    actor: Uuid,
    org: Uuid,
    id: Option<Uuid>,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_conversations c \
         WHERE c.id=$1 AND c.org_id=$2 AND c.creator_id=$3 AND c.thread_id IS NULL \
           AND NOT EXISTS(SELECT 1 FROM agent_conversation_readers r WHERE r.conversation_id=c.id) \
           AND NOT EXISTS(SELECT 1 FROM chat_ask_origins o WHERE o.agent_conversation_id=c.id) \
           AND NOT EXISTS(SELECT 1 FROM chat_ask_audiences a WHERE a.org_id=c.org_id \
             AND a.actor_id=c.creator_id AND a.creation_operation=c.creation_operation) \
           AND NOT EXISTS(SELECT 1 FROM backend_operations o WHERE o.org_id=c.org_id \
             AND o.resource_id=c.id AND o.action='agent_message' \
             AND o.request->'chat'->>'place'<>'direct'))",
    )
    .bind(id)
    .bind(org)
    .bind(actor)
    .fetch_one(pool)
    .await?)
}

/// Whether `actor` takes part in someone else's shared Chief conversation `id` of `org` and
/// may steer it ([`steers`], which may ask Slack). Run before a model call's admission
/// transaction opens, so no Slack call runs while it holds locks; pass the answer to
/// [`may_use_models`].
pub(crate) async fn model_participant(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
) -> AppResult<bool> {
    let project: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT project_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND thread_id IS NULL AND creator_id<>$3",
    )
    .bind(id)
    .bind(org)
    .bind(actor)
    .fetch_optional(&state.pool)
    .await?;
    let Some(project) = project else {
        return Ok(false);
    };
    Ok(steers(state, actor, org, id, project).await?.is_ok())
}

/// Whether `actor` may run a model call in the conversation `id` of `org`, inside the
/// caller's transaction. The permission store answers for the starter and anyone who may
/// comment on it. A participant of a shared Chief conversation steers it only through
/// [`steers`], checked beforehand by [`model_participant`] (`participant`), and its turns use
/// the conversation's model window like the starter's, so it is admitted too.
pub(crate) async fn may_use_models(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    participant: bool,
) -> AppResult<()> {
    match state
        .authz
        .check_in_tx(conn, actor, org, id, "comment")
        .await
    {
        Err(AppError::Forbidden) if participant => Ok(()),
        other => other,
    }
}

/// `stale` bounds how old a remembered answer may be when Slack does not answer.
async fn slack_thread(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
    stale: Duration,
) -> AppResult<Result<Access, Refusal>> {
    let Some(origin) = sqlx::query(
        "SELECT o.install_id,o.conversation_id,o.continued_elsewhere_at IS NOT NULL AS elsewhere,i.revoked_at IS NULL AS live FROM chat_ask_origins o JOIN chat_installs i ON i.id=o.install_id WHERE o.agent_conversation_id=$1 AND i.org_id=$2",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(Err(Refusal::NotFromChannelThread));
    };
    let install_id: Uuid = origin.get("install_id");
    let channel: String = origin.get("conversation_id");
    if !origin.get::<bool, _>("live") {
        return Ok(Err(Refusal::ChatAppRemoved));
    }
    if origin.get::<bool, _>("elsewhere") {
        return Ok(Err(Refusal::ContinuedOutsideSlack));
    }
    let Some(user) = sqlx::query_scalar::<_, String>(
        "SELECT l.external_user_id FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id WHERE l.install_id=$1 AND l.actor_id=$2 AND l.revoked_at IS NULL AND c.revoked_at IS NULL AND c.expires_at>now() ORDER BY l.created_at DESC LIMIT 1",
    )
    .bind(install_id)
    .bind(actor)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(Err(Refusal::NotLinked));
    };
    let key = (install_id, channel, user);
    let member = match cached(&key, MEMBERSHIP_FRESH) {
        Some(member) => Some(member),
        None => {
            let Some(install) = crate::chat::install(state, install_id).await? else {
                return Ok(Err(Refusal::ChatAppRemoved));
            };
            match crate::chat::is_conversation_member(&install, &key.1, &key.2, MAX_CHANNEL_MEMBERS)
                .await
            {
                Ok(Some(member)) => {
                    remember(key.clone(), member);
                    Some(member)
                }
                Ok(None) => return Ok(Err(Refusal::ChannelTooLarge)),
                Err(error) => {
                    tracing::info!(%error, conversation = %id, "Slack channel members unknown; using the last answer if recent");
                    cached(&key, stale)
                }
            }
        }
    };
    Ok(match member {
        Some(true) => Ok(Access::SlackThread),
        Some(false) => Err(Refusal::NotInChannel),
        None => Err(Refusal::ChannelUnverified),
    })
}

/// A Slack membership event invalidates steering along with the channel's member list.
pub(crate) fn invalidate_channel(channel: &str) {
    MEMBERSHIP
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|(_, cached, _), _| cached != channel);
}

fn cached(key: &MembershipKey, within: Duration) -> Option<bool> {
    let answers = MEMBERSHIP
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    answers
        .get(key)
        .filter(|(_, at)| at.elapsed() < within)
        .map(|(member, _)| *member)
}

fn remember(key: MembershipKey, member: bool) {
    let mut answers = MEMBERSHIP
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if answers.len() >= MEMBERSHIP_ENTRIES {
        let mut ages: Vec<Instant> = answers.values().map(|(_, at)| *at).collect();
        ages.sort_unstable();
        let cutoff = ages[ages.len() / 2];
        answers.retain(|_, (_, at)| *at > cutoff);
    }
    answers.insert(key, (member, Instant::now()));
}

/// Records that `sender` sent the Chief conversation `id` a message from outside the chat
/// app. When they started it, the Slack channel's members no longer open it by being there
/// from then on ([`access`]). Anyone else's message (refused anyway) and a conversation with
/// no Slack origin change nothing. Studio no longer records this: a conversation from a Slack
/// channel thread stays the thread's wherever its messages are typed. Conversations recorded
/// before keep it, so tests still set it.
#[cfg(test)]
pub(crate) async fn record_continued_elsewhere(
    pool: &sqlx::PgPool,
    id: Uuid,
    sender: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_ask_origins SET continued_elsewhere_at=now() WHERE agent_conversation_id=$1 AND continued_elsewhere_at IS NULL AND EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=$1 AND c.creator_id=$2)",
    )
    .bind(id)
    .bind(sender)
    .execute(pool)
    .await?;
    Ok(())
}

/// Records that the Chief ask `invocation` came from the Slack channel thread `thread` of
/// `channel`, so the thread's members may open it ([`access`]). A direct message records
/// nothing, and neither does an ask whose conversation is not stored yet.
pub(crate) async fn record_origin(
    pool: &sqlx::PgPool,
    install: &crate::chat::Install,
    channel: &str,
    thread: &str,
    invocation: Uuid,
) -> AppResult<()> {
    if crate::chat::is_direct_conversation(install, channel) {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO chat_ask_origins(agent_conversation_id,install_id,conversation_id,thread_id) SELECT $1,$2,$3,$4 WHERE EXISTS(SELECT 1 FROM agent_conversations WHERE id=$1) ON CONFLICT DO NOTHING",
    )
    .bind(invocation)
    .bind(install.id)
    .bind(channel)
    .bind(thread)
    .execute(pool)
    .await?;
    Ok(())
}

/// What happened when the starter asked to add `member` as a reader.
pub(crate) enum AddOutcome {
    /// They can now open it. `before` is why they could not until now, or `None` when they
    /// already could (`already`).
    Added {
        before: Option<Refusal>,
        already: Option<Access>,
    },
    /// They still cannot open it, for this reason.
    Refused(Refusal),
    /// They can read the project but not every source the conversation used.
    SourcesHidden,
}

/// Adds `member` as a reader of the Chief conversation `id`, which `starter` started. The
/// caller has already checked that `starter` is its starter and `member` is an active member
/// of `org`. Nothing is kept when they still could not open it.
pub(crate) async fn add(
    state: &AppState,
    starter: Uuid,
    org: Uuid,
    id: Uuid,
    project: Option<Uuid>,
    member: Uuid,
) -> AppResult<AddOutcome> {
    let before = access(state, member, org, id, project).await?;
    match before {
        Ok(already) => {
            return Ok(AddOutcome::Added {
                before: None,
                already: Some(already),
            });
        }
        Err(Refusal::NoProjectAccess) => return Ok(AddOutcome::Refused(Refusal::NoProjectAccess)),
        Err(_) => {}
    }
    let inserted = sqlx::query(
        "INSERT INTO agent_conversation_readers(conversation_id,member_id,org_id,added_by) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(member)
    .bind(org)
    .bind(starter)
    .execute(&state.pool)
    .await?
    .rows_affected();
    // The same checks a read makes, as the new reader: a conversation that used something
    // they cannot see stays closed to them. Unless that check passes, the row is not kept,
    // also when the check itself fails.
    let checked = super::authorized(state, member, id, "read").await;
    if checked.is_err() && inserted == 1 {
        remove(state, id, member).await?;
    }
    match checked {
        Ok(_) => Ok(AddOutcome::Added {
            before: before.err(),
            already: None,
        }),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(AddOutcome::SourcesHidden),
        Err(error) => Err(error),
    }
}

/// Removes `member` from the readers the starter added to `id`. Whether they were one.
pub(crate) async fn remove(state: &AppState, id: Uuid, member: Uuid) -> AppResult<bool> {
    Ok(sqlx::query(
        "DELETE FROM agent_conversation_readers WHERE conversation_id=$1 AND member_id=$2",
    )
    .bind(id)
    .bind(member)
    .execute(&state.pool)
    .await?
    .rows_affected()
        == 1)
}

#[cfg(test)]
mod tests {
    use super::Refusal;

    #[test]
    fn every_refusal_has_its_own_code_and_a_plain_reason() {
        let all = [
            Refusal::NoProjectAccess,
            Refusal::NotFromChannelThread,
            Refusal::ChatAppRemoved,
            Refusal::NotLinked,
            Refusal::NotInChannel,
            Refusal::ChannelUnverified,
            Refusal::ContinuedOutsideSlack,
        ];
        let codes: std::collections::HashSet<_> = all.iter().map(|r| r.code()).collect();
        assert_eq!(codes.len(), all.len());
        for refusal in all {
            let reason = refusal.reason();
            assert!(reason.ends_with('.'), "{reason}");
            assert!(!reason.contains("likely") && !reason.contains("might"));
        }
    }
}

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
//! - they are a member of the Slack channel or group conversation.
//!
//! A conversation one person started on their own (web Chief, a direct message, MCP) stays
//! theirs alone.
//!
//! The starter can also add a member through Chief (`agent_conversation_readers`); an added
//! member still needs the project. Either way a reader only reads: sending, stopping and the
//! conversation's other actions stay the starter's. [`super::authorized`] then applies the
//! per-reader source checks it applies to the starter.

use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sqlx::Row;
use uuid::Uuid;

/// The most channel members the check lists. A larger channel is not verified and stays
/// closed; the starter can still add someone through Chief.
const MAX_CHANNEL_MEMBERS: usize = 1000;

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
    /// Slack did not confirm the channel's members (an error, or too many to list).
    ChannelUnverified,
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
            Self::ChannelUnverified => "slack_channel_unverified",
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
            Self::ChannelUnverified => {
                "Slack did not confirm the channel's members (the channel is too large or Slack did not answer), so Hamster keeps the conversation closed."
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
    slack_thread(state, actor, org, id).await
}

async fn slack_thread(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    id: Uuid,
) -> AppResult<Result<Access, Refusal>> {
    let Some(origin) = sqlx::query(
        "SELECT o.install_id,o.conversation_id,i.revoked_at IS NULL AS live FROM chat_ask_origins o JOIN chat_installs i ON i.id=o.install_id WHERE o.agent_conversation_id=$1 AND i.org_id=$2",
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
    let Some(install) = crate::chat::install(state, install_id).await? else {
        return Ok(Err(Refusal::ChatAppRemoved));
    };
    match crate::chat::is_conversation_member(&install, &channel, &user, MAX_CHANNEL_MEMBERS).await
    {
        Ok(Some(true)) => Ok(Ok(Access::SlackThread)),
        Ok(Some(false)) => Ok(Err(Refusal::NotInChannel)),
        Ok(None) => Ok(Err(Refusal::ChannelUnverified)),
        Err(error) => {
            tracing::info!(%error, conversation = %id, "Chief conversation kept closed: Slack channel members unknown");
            Ok(Err(Refusal::ChannelUnverified))
        }
    }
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
    // they cannot see stays closed to them, and the row is not kept.
    match super::authorized(state, member, id, "read").await {
        Ok(_) => Ok(AddOutcome::Added {
            before: before.err(),
            already: None,
        }),
        Err(AppError::Forbidden | AppError::NotFound) => {
            if inserted == 1 {
                sqlx::query(
                    "DELETE FROM agent_conversation_readers WHERE conversation_id=$1 AND member_id=$2",
                )
                .bind(id)
                .bind(member)
                .execute(&state.pool)
                .await?;
            }
            Ok(AddOutcome::SourcesHidden)
        }
        Err(error) => Err(error),
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddInput {
    member_id: Uuid,
    /// Only say whether they can open it, and why not; add nobody.
    #[serde(default)]
    check_only: bool,
    #[serde(default)]
    #[allow(dead_code)]
    operation_id: Option<String>,
}

fn refusal(refusal: Refusal) -> serde_json::Value {
    serde_json::json!({"code": refusal.code(), "reason": refusal.reason()})
}

/// Chief's `conversation.readers`: lets the member `memberId` open the conversation Chief is
/// in, when the member who started it asks. Every answer carries what Studio found, so Chief
/// says the real reason and never guesses: `canOpen`, `added`, and when they could not open
/// it until now or still cannot, `couldNotOpen` or `refused` with a `code` and `reason`.
pub(crate) async fn execute_native(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    args: serde_json::Value,
) -> AppResult<serde_json::Value> {
    use serde_json::json;
    let input: AddInput = serde_json::from_value(args)
        .map_err(|_| AppError::Invalid("Name the member to add with memberId.".into()))?;
    let id = context.conversation_id.ok_or(AppError::Forbidden)?;
    let row = sqlx::query(
        "SELECT c.org_id,c.creator_id,c.project_id,(c.thread_id IS NULL AND NOT c.isolated AND NOT EXISTS(SELECT 1 FROM team_work w WHERE w.conversation_id=c.id)) AS chief FROM agent_conversations c WHERE c.id=$1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let org: Uuid = row.get("org_id");
    let project: Option<Uuid> = row.get("project_id");
    let url = format!(
        "{}/#system&conversation={id}",
        state.config.origin().trim_end_matches('/')
    );
    if org != context.organization_id {
        return Err(AppError::Forbidden);
    }
    if !row.get::<bool, _>("chief") {
        return Ok(
            json!({"added": false, "refused": {"code": "not_a_chief_conversation", "reason": "This is a thread's delivery or a background run, not a Chief conversation: people follow a thread on the thread itself."}}),
        );
    }
    if row.get::<Uuid, _>("creator_id") != context.actor_id {
        return Ok(
            json!({"added": false, "refused": {"code": "not_the_starter", "reason": "Only the member who started this conversation can add someone to it."}}),
        );
    }
    let member = sqlx::query(
        "SELECT u.name,(m.active AND u.active AND authz_member_valid($1,u.id)) AS active FROM users u JOIN memberships m ON m.user_id=u.id AND m.org_id=$1 WHERE u.id=$2",
    )
    .bind(org)
    .bind(input.member_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(member) = member.filter(|m| m.get::<bool, _>("active")) else {
        return Ok(
            json!({"added": false, "refused": {"code": "not_a_member", "reason": "They are not an active member of this Hamster instance. An admin can invite them."}}),
        );
    };
    let who = json!({"id": input.member_id, "name": member.get::<Option<String>, _>("name")});
    if input.member_id == context.actor_id {
        return Ok(json!({"member": who, "canOpen": true, "added": false, "conversationUrl": url}));
    }
    if input.check_only {
        return Ok(
            match access(state, input.member_id, org, id, project).await? {
                Ok(why) => {
                    json!({"member": who, "canOpen": true, "added": false, "because": access_reason(why), "conversationUrl": url})
                }
                Err(why) => {
                    json!({"member": who, "canOpen": false, "added": false, "refused": refusal(why), "conversationUrl": url})
                }
            },
        );
    }
    Ok(
        match add(state, context.actor_id, org, id, project, input.member_id).await? {
            AddOutcome::Added {
                already: Some(why), ..
            } => {
                json!({"member": who, "canOpen": true, "added": false, "because": access_reason(why), "conversationUrl": url})
            }
            AddOutcome::Added { before, .. } => {
                json!({"member": who, "canOpen": true, "added": true, "couldNotOpen": before.map(refusal), "conversationUrl": url})
            }
            AddOutcome::Refused(why) => {
                json!({"member": who, "canOpen": false, "added": false, "refused": refusal(why), "conversationUrl": url})
            }
            AddOutcome::SourcesHidden => {
                json!({"member": who, "canOpen": false, "added": false, "refused": {"code": "sources_hidden", "reason": "This conversation draws on records they cannot read in Hamster, so it stays closed to them."}, "conversationUrl": url})
            }
        },
    )
}

fn access_reason(access: Access) -> &'static str {
    match access {
        Access::Added => "The member who started this conversation already added them.",
        Access::SlackThread => {
            "They are a linked member in the Slack conversation it came from and can read its project."
        }
    }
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

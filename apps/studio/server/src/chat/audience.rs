//! Who reads a shared conversation, for inline media (decision 622a0587, section 6.6, as
//! revised on thread 1b51f22a).
//!
//! An image shown inline in a shared conversation is fetched through the asking member's
//! own link, and everyone in the conversation sees it. So it shows only when every person in
//! the conversation is a linked member who can read each thread the post names. The check
//! runs at post time and fails closed: a public conversation (anyone in the workspace can
//! read it without joining), more members than [`MAX_MEMBERS`], a person with no live link,
//! a member who cannot read a thread, or any error means captions and sign-in links only.
use super::Install;
use crate::{AppState, agent_access::Grant, error::AppResult, media};
use uuid::Uuid;

/// The most members a conversation may have for inline media. A larger one gets links: the
/// check makes calls per member, and a large audience is unlikely to be all members.
pub(crate) const MAX_MEMBERS: usize = 50;

/// One member of the conversation, as the check sees them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Member {
    /// The app itself.
    App,
    /// Another app or bot user. Not a person, so not part of the audience.
    Bot,
    /// A person with a live link to a member, and whether that member reads every thread.
    Linked { reads: bool },
    /// A person with no live link: not known to be a member.
    Unlinked,
}

/// Whether every person in `members` may see the media of the post's threads.
pub(crate) fn everyone_reads(members: &[Member]) -> bool {
    members.iter().all(|member| match member {
        Member::App | Member::Bot => true,
        Member::Linked { reads } => *reads,
        Member::Unlinked => false,
    })
}

/// Whether media on `threads` may show inline in the shared `conversation`. Never an error:
/// anything that cannot be checked answers `false`, so the post keeps links.
pub(crate) async fn may_inline(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    conversation: &str,
    threads: &[Uuid],
) -> bool {
    match members(state, install, grant, conversation, threads).await {
        Ok(Some(members)) => everyone_reads(&members),
        Ok(None) => false,
        Err(error) => {
            tracing::info!(%error, install = %install.id, "chat media kept as links: audience unknown");
            false
        }
    }
}

/// The conversation's members as the check sees them, or `None` when the provider says the
/// conversation is public or larger than [`MAX_MEMBERS`].
async fn members(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    conversation: &str,
    threads: &[Uuid],
) -> AppResult<Option<Vec<Member>>> {
    let Some(ids) = install
        .provider
        .private_members(install, conversation, MAX_MEMBERS)
        .await?
    else {
        return Ok(None);
    };
    let mut members = Vec::with_capacity(ids.len());
    for id in ids {
        let member = if id == install.app_user_id {
            Member::App
        } else if let Some(actor) = linked_actor(state, install.id, &id).await? {
            Member::Linked {
                reads: reads_all(state, actor, grant, threads).await?,
            }
        } else if install.provider.is_bot(install, &id).await? {
            Member::Bot
        } else {
            Member::Unlinked
        };
        // One person who cannot read settles it; skip the remaining calls.
        if !everyone_reads(&[member]) {
            return Ok(Some(vec![member]));
        }
        members.push(member);
    }
    Ok(Some(members))
}

/// The member a chat user is linked to, while the link and its connection are live.
async fn linked_actor(state: &AppState, install: Uuid, user: &str) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT l.actor_id FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL AND c.revoked_at IS NULL AND c.expires_at>now()",
    )
    .bind(install)
    .bind(user)
    .fetch_optional(&state.pool)
    .await?)
}

/// Whether `actor` can read every thread, in the asking member's organization and project.
async fn reads_all(
    state: &AppState,
    actor: Uuid,
    grant: &Grant,
    threads: &[Uuid],
) -> AppResult<bool> {
    for &thread in threads {
        let target = media::TargetRef::Thread(thread);
        if !media::allows(
            state,
            actor,
            grant.org_id,
            grant.project_id,
            &target,
            media::Access::Read,
        )
        .await?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{Member, everyone_reads};

    #[test]
    fn only_an_audience_of_readers_gets_inline_media() {
        use Member::*;
        let readers = Linked { reads: true };
        assert!(everyone_reads(&[App, readers, readers]));
        assert!(everyone_reads(&[App, Bot, readers]), "bots are not people");
        assert!(
            !everyone_reads(&[App, readers, Unlinked]),
            "one unlinked person"
        );
        assert!(
            !everyone_reads(&[readers, Linked { reads: false }]),
            "a member who cannot read"
        );
        assert!(!everyone_reads(&[Unlinked]));
    }
}

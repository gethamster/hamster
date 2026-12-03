//! Who reads a shared conversation: for inline media (decision 622a0587, section 6.6, as
//! revised on thread 1b51f22a), and for what Chief may read in an ask started there
//! ([`readers`], feature faee83e1 section 3.3).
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
    may_inline_in_project(
        state,
        install,
        grant.org_id,
        grant.project_id,
        conversation,
        threads,
    )
    .await
}

/// Same 4-part private-channel check as [`may_inline`], for callers that already resolved the
/// thread's `(org_id, project_id)` without a per-user [`Grant`] (such as Slack 2-way sync video
/// uploads).
pub(crate) async fn may_inline_in_project(
    state: &AppState,
    install: &Install,
    org_id: Uuid,
    project_id: Uuid,
    conversation: &str,
    threads: &[Uuid],
) -> bool {
    match members(state, install, org_id, project_id, conversation, threads).await {
        Ok(Some(members)) => everyone_reads(&members),
        Ok(None) => false,
        Err(error) => {
            tracing::info!(%error, install = %install.id, "chat media kept as links: audience unknown");
            false
        }
    }
}

/// One person in the conversation, before any read check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Person {
    App,
    Bot,
    Linked(Uuid),
    Unlinked,
}

/// The conversation's people, or `None` when the provider says the conversation is public or
/// larger than [`MAX_MEMBERS`]. Stops at the first unlinked person: one settles both checks.
async fn people(
    state: &AppState,
    install: &Install,
    conversation: &str,
) -> AppResult<Option<Vec<Person>>> {
    let Some(ids) = install
        .provider
        .private_members(install, conversation, MAX_MEMBERS)
        .await?
    else {
        return Ok(None);
    };
    let mut people = Vec::with_capacity(ids.len());
    for id in ids {
        let person = if id == install.app_user_id {
            Person::App
        } else if let Some(actor) = linked_actor(state, install.id, &id).await? {
            Person::Linked(actor)
        } else if install.provider.is_bot(install, &id).await? {
            Person::Bot
        } else {
            return Ok(Some(vec![Person::Unlinked]));
        };
        people.push(person);
    }
    Ok(Some(people))
}

/// The conversation's members as the media check sees them, or `None` when the provider says
/// the conversation is public or larger than [`MAX_MEMBERS`].
async fn members(
    state: &AppState,
    install: &Install,
    org_id: Uuid,
    project_id: Uuid,
    conversation: &str,
    threads: &[Uuid],
) -> AppResult<Option<Vec<Member>>> {
    let Some(people) = people(state, install, conversation).await? else {
        return Ok(None);
    };
    let mut members = Vec::with_capacity(people.len());
    for person in people {
        let member = match person {
            Person::App => Member::App,
            Person::Bot => Member::Bot,
            Person::Unlinked => Member::Unlinked,
            Person::Linked(actor) => Member::Linked {
                reads: reads_all(state, actor, org_id, project_id, threads).await?,
            },
        };
        // One person who cannot read settles it; skip the remaining calls.
        if !everyone_reads(&[member]) {
            return Ok(Some(vec![member]));
        }
        members.push(member);
    }
    Ok(Some(members))
}

/// The members whose read access bounds what the app may surface in the shared `conversation`
/// (feature faee83e1 section 3.3): the linked members there. With an unlinked person, a public,
/// shared or larger conversation, or any failure to tell, every member who can read the bound
/// `project` instead, so only what all of them may read is surfaced. Sorted, without repeats;
/// more than 500 makes every read refuse.
pub(crate) async fn readers(
    state: &AppState,
    install: &Install,
    org: Uuid,
    project: Uuid,
    conversation: &str,
) -> AppResult<Vec<Uuid>> {
    let people = match people(state, install, conversation).await {
        Ok(people) => people,
        Err(error) => {
            tracing::info!(%error, install = %install.id, "chat audience unknown: reads kept to the project's readers");
            None
        }
    };
    let mut readers = match people {
        Some(people) if !people.contains(&Person::Unlinked) => people
            .into_iter()
            .filter_map(|person| match person {
                Person::Linked(actor) => Some(actor),
                _ => None,
            })
            .collect(),
        _ => project_readers(state, org, project).await?,
    };
    readers.sort_unstable();
    readers.dedup();
    Ok(readers)
}

/// Every active member who can read `project`, up to 501 so that a larger set refuses reads.
pub(crate) async fn project_readers(
    state: &AppState,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT m.user_id FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active AND authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]) ORDER BY m.user_id LIMIT 501",
    )
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?)
}

/// Whether `org_id` has at least one active member and every active member has `permission`
/// (e.g. `"read"` or `"git_read"`) on `resource_id`. Returns `false` if the org has no active
/// members or if even one active member lacks the permission.
pub(crate) async fn resource_permission_for_all_active_members(
    state: &AppState,
    org_id: Uuid,
    resource_id: Uuid,
    permission: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS ( \
            SELECT 1 FROM memberships m \
            JOIN users u ON u.id=m.user_id \
            WHERE m.org_id=$1 AND m.active AND u.active \
         ) AND NOT EXISTS ( \
            SELECT 1 FROM memberships m \
            JOIN users u ON u.id=m.user_id \
            WHERE m.org_id=$1 AND m.active AND u.active \
              AND NOT authz_permission_valid($1,m.user_id,$2,$3,false,ARRAY[]::uuid[]) \
         )",
    )
    .bind(org_id)
    .bind(resource_id)
    .bind(permission)
    .fetch_one(&state.pool)
    .await?)
}

/// Returns every linked human member's actor UUID in a closed private channel or group DM
/// (≤`MAX_MEMBERS`, no unlinked humans, bots/apps ignored), or `None` when the channel is
/// public, shared, too large, or contains an unlinked person.
pub(crate) async fn private_linked_actors(
    state: &AppState,
    install: &Install,
    conversation: &str,
) -> AppResult<Option<Vec<Uuid>>> {
    let Some(people) = people(state, install, conversation).await? else {
        return Ok(None);
    };
    let mut actors = Vec::new();
    for person in people {
        match person {
            Person::App | Person::Bot => {}
            Person::Linked(actor) => actors.push(actor),
            Person::Unlinked => return Ok(None),
        }
    }
    Ok(Some(actors))
}

/// Whether `actor` has project-level `read` permission on `(org_id, project_id)`.
pub(crate) async fn actor_reads_project(
    state: &AppState,
    actor: Uuid,
    org_id: Uuid,
    project_id: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT authz_permission_valid($1,$2,$3,'read',false,ARRAY[]::uuid[])",
    )
    .bind(org_id)
    .bind(actor)
    .bind(project_id)
    .fetch_one(&state.pool)
    .await?)
}

/// The member a chat user is linked to, while the link and its connection are live.
pub(crate) async fn linked_actor(
    state: &AppState,
    install: Uuid,
    user: &str,
) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT l.actor_id FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL AND c.revoked_at IS NULL AND c.expires_at>now()",
    )
    .bind(install)
    .bind(user)
    .fetch_optional(&state.pool)
    .await?)
}

/// Whether `actor` can read every thread, in `org_id` and `project_id`.
async fn reads_all(
    state: &AppState,
    actor: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    threads: &[Uuid],
) -> AppResult<bool> {
    for &thread in threads {
        let target = media::TargetRef::Thread(thread);
        if !media::allows(
            state,
            actor,
            org_id,
            project_id,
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

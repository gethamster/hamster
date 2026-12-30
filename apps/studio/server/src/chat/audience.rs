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
//!
//! A picture attached only to a Chief conversation ([`may_inline_conversation`]) follows a
//! looser rule: internal private channels show it even with people who have no live link;
//! Slack Connect, public and larger conversations, and a linked member who cannot read the
//! conversation, still get links only.
use super::Install;
use crate::{AppState, agent_access::Grant, error::AppResult, media};
use futures::stream::{self, StreamExt};
use std::collections::HashMap;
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
/// thread's `(org_id, project_id)` without a per-user [`Grant`] (such as Slack 2-way sync native
/// image uploads). Videos never upload to Slack; they post as links to the thread page.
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

/// Whether media attached only to the Chief conversation `invocation` may show inline in the
/// shared Slack `conversation` (decision: internal channels, hidden in Slack Connect): an
/// internal private channel or group DM of at most [`MAX_MEMBERS`] where every linked member
/// can read the invocation. People with no live link do not block it, but are counted so the
/// post can offer a share link to them. Never an error: anything that cannot be checked answers
/// not inline, so the post keeps links.
pub(crate) async fn may_inline_conversation(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    conversation: &str,
    invocation: Uuid,
) -> ConversationInline {
    let links_only = ConversationInline {
        inline: false,
        unlinked_human: false,
    };
    match conversation_audience(state, install, grant, conversation, invocation).await {
        Ok(audience) => match audience.blocked() {
            None => ConversationInline {
                inline: true,
                unlinked_human: audience.unlinked_human,
            },
            Some(reason) => {
                tracing::info!(
                    install = %install.id,
                    reason = reason.as_str(),
                    members = ?audience.members,
                    linked = audience.linked,
                    cannot_read = audience.cannot_read,
                    "chat prototype kept as a link"
                );
                links_only
            }
        },
        Err(error) => {
            tracing::info!(%error, install = %install.id, "chat prototype kept as a link: audience unknown");
            links_only
        }
    }
}

/// The conversation picture decision, and whether someone there cannot open its link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConversationInline {
    pub(crate) inline: bool,
    /// A person (not the app or a bot) in the conversation has no live link on this install.
    /// Checked only when `inline`: otherwise the post keeps links and says so anyway.
    pub(crate) unlinked_human: bool,
}

/// Why a conversation picture stays a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InlineBlocked {
    /// Shared outside this workspace (Slack Connect or org-shared).
    External,
    /// Anyone in the workspace can read it, so its member list is not its audience.
    Public,
    /// More than [`MAX_MEMBERS`] members.
    TooLarge,
    /// A linked member cannot read the conversation.
    MemberCannotRead,
}

impl InlineBlocked {
    fn as_str(self) -> &'static str {
        match self {
            Self::External => "external",
            Self::Public => "public",
            Self::TooLarge => "too_large",
            Self::MemberCannotRead => "member_cannot_read",
        }
    }
}

/// What the conversation picture check found. Counts only: no ids or names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConversationAudience {
    pub(crate) info: super::slack::ChannelInfo,
    /// Members listed, app and bots included, or `None` when not listed (not closed, or too
    /// large).
    pub(crate) members: Option<usize>,
    /// Members with a live link on this install.
    pub(crate) linked: usize,
    /// Linked members who cannot read the conversation; the check stops at the first.
    pub(crate) cannot_read: usize,
    /// A member is a person with no live link. Checked only when nothing blocks the picture.
    pub(crate) unlinked_human: bool,
}

impl ConversationAudience {
    /// The first rule that keeps the picture a link, or `None` when it may show.
    pub(crate) fn blocked(&self) -> Option<InlineBlocked> {
        if self.info.external {
            Some(InlineBlocked::External)
        } else if !self.info.closed_audience {
            Some(InlineBlocked::Public)
        } else if self.members.is_none() {
            Some(InlineBlocked::TooLarge)
        } else if self.cannot_read > 0 {
            Some(InlineBlocked::MemberCannotRead)
        } else {
            None
        }
    }
}

async fn conversation_audience(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    conversation: &str,
    invocation: Uuid,
) -> AppResult<ConversationAudience> {
    let info = install.provider.channel_info(install, conversation).await?;
    let mut audience = ConversationAudience {
        info,
        members: None,
        linked: 0,
        cannot_read: 0,
        unlinked_human: false,
    };
    if info.external || !info.closed_audience {
        return Ok(audience);
    }
    let Some(ids) = install
        .provider
        .closed_private_members(install, conversation, MAX_MEMBERS)
        .await?
    else {
        return Ok(audience);
    };
    audience.members = Some(ids.len());
    let actors = linked_actors(state, install.id, &ids).await?;
    audience.linked = actors.len();
    let target = media::TargetRef::Conversation(invocation);
    for &actor in actors.values() {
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
            // One is enough to keep the picture a link.
            audience.cannot_read += 1;
            return Ok(audience);
        }
    }
    if audience.blocked().is_none() {
        let others: Vec<String> = ids
            .into_iter()
            .filter(|id| *id != install.app_user_id && !actors.contains_key(id))
            .collect();
        audience.unlinked_human = any_person(install, others).await;
    }
    Ok(audience)
}

/// Whether any of `ids` (none linked, app left out) is a person. Stops at the first. A lookup
/// error counts as a person, so the post errs toward offering a share link.
async fn any_person(install: &Install, ids: Vec<String>) -> bool {
    let mut checks = stream::iter(ids)
        .map(|id| async move { install.provider.is_bot(install, &id).await })
        .buffer_unordered(IS_BOT_CONCURRENCY);
    while let Some(bot) = checks.next().await {
        if !matches!(bot, Ok(true)) {
            return true;
        }
    }
    false
}

/// One person in the conversation, before any read check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Person {
    App,
    Bot,
    Linked(Uuid),
    Unlinked,
}

/// Maximum concurrent Slack `users.info` bot lookups per audience resolution.
const IS_BOT_CONCURRENCY: usize = 8;

/// Classifies a list of external chat user IDs into [`Person`] entries:
/// - app user -> `Person::App`
/// - linked members -> resolved in a single batched SQL query ([`linked_actors`])
/// - remaining unlinked users -> checked concurrently (`buffer_unordered(8)`) via `is_bot`,
///   short-circuiting on the first human (`Ok(false)`) and failing closed on any `Err`.
async fn people_from_ids(
    state: &AppState,
    install: &Install,
    ids: Vec<String>,
) -> AppResult<Vec<Person>> {
    let mut people = Vec::with_capacity(ids.len());
    let mut non_app_ids = Vec::with_capacity(ids.len());
    for id in ids {
        if id == install.app_user_id {
            people.push(Person::App);
        } else {
            non_app_ids.push(id);
        }
    }
    if non_app_ids.is_empty() {
        return Ok(people);
    }
    let linked = linked_actors(state, install.id, &non_app_ids).await?;
    let mut unlinked = Vec::new();
    for id in non_app_ids {
        if let Some(&actor) = linked.get(&id) {
            people.push(Person::Linked(actor));
        } else {
            unlinked.push(id);
        }
    }
    if unlinked.is_empty() {
        return Ok(people);
    }
    let mut checks = stream::iter(unlinked)
        .map(|id| async move { install.provider.is_bot(install, &id).await })
        .buffer_unordered(IS_BOT_CONCURRENCY);
    while let Some(result) = checks.next().await {
        if result? {
            people.push(Person::Bot);
        } else {
            return Ok(vec![Person::Unlinked]);
        }
    }
    Ok(people)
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
    Ok(Some(people_from_ids(state, install, ids).await?))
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

/// Resolved audience for a shared chat conversation.
/// `fallback` is `false` only when the provider returned a closed private membership where every
/// human participant is linked to a Studio member. Otherwise `fallback` is `true` and `readers`
/// is the home project's reader set.
/// `external` is `true` when the channel is shared outside this workspace (Slack Connect) or
/// could not be verified as internal (fail-closed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedAudience {
    pub(crate) readers: Vec<Uuid>,
    pub(crate) fallback: bool,
    pub(crate) external: bool,
}

/// Per-turn channel classification and membership state reused across `conversation_is_external`,
/// `audience_moved`, and `narrow` within a single `route()` call.
///
/// Created fresh per turn and dropped when `route()` returns; underlying Slack lookups are backed
/// by short-TTL (20s) single-flight caches invalidated immediately on membership/sharing events.
#[derive(Default)]
pub(crate) struct TurnChannel {
    info: Option<super::slack::ChannelInfo>,
    people: Option<Option<Vec<Person>>>,
}

impl TurnChannel {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    async fn info(&mut self, install: &Install, conversation: &str) -> super::slack::ChannelInfo {
        if let Some(info) = self.info {
            return info;
        }
        let info = match install.provider.channel_info(install, conversation).await {
            Ok(info) => info,
            Err(error) => {
                tracing::info!(%error, install = %install.id, "conversation info unknown: failing closed");
                super::slack::ChannelInfo {
                    external: true,
                    closed_audience: false,
                }
            }
        };
        self.info = Some(info);
        info
    }

    /// Whether `conversation` is shared outside this workspace or cannot be verified as internal.
    pub(crate) async fn is_external(&mut self, install: &Install, conversation: &str) -> bool {
        self.info(install, conversation).await.external
    }

    /// Resolves the conversation's audience and external-sharing flag, reusing any
    /// `conversations.info` and `conversations.members` lookups already performed in this turn.
    pub(crate) async fn readers_with_fallback(
        &mut self,
        state: &AppState,
        install: &Install,
        org: Uuid,
        project: Uuid,
        conversation: &str,
    ) -> AppResult<ResolvedAudience> {
        let info = self.info(install, conversation).await;
        if self.people.is_none() {
            let resolved_people = if info.closed_audience {
                match install
                    .provider
                    .closed_private_members(install, conversation, MAX_MEMBERS)
                    .await
                {
                    Ok(Some(ids)) => match people_from_ids(state, install, ids).await {
                        Ok(people) => Some(people),
                        Err(error) => {
                            tracing::info!(%error, install = %install.id, "chat audience unknown: reads kept to the project's readers");
                            None
                        }
                    },
                    Ok(None) => None,
                    Err(error) => {
                        tracing::info!(%error, install = %install.id, "chat audience unknown: reads kept to the project's readers");
                        None
                    }
                }
            } else {
                None
            };
            self.people = Some(resolved_people);
        }
        let (mut readers, fallback) = match self.people.as_ref().and_then(|p| p.as_ref()) {
            Some(people) if !people.contains(&Person::Unlinked) => (
                people
                    .iter()
                    .filter_map(|person| match person {
                        Person::Linked(actor) => Some(*actor),
                        _ => None,
                    })
                    .collect(),
                false,
            ),
            _ => (project_readers(state, org, project).await?, true),
        };
        readers.sort_unstable();
        readers.dedup();
        Ok(ResolvedAudience {
            readers,
            fallback,
            external: info.external,
        })
    }
}

/// The members whose read access bounds what the app may surface in the shared `conversation`
/// (feature faee83e1 section 3.3): the linked members there. With an unlinked person, a public,
/// shared or larger conversation, or any failure to tell, every member who can read the bound
/// `project` instead, so only what all of them may read is surfaced. Sorted, without repeats;
/// more than 500 makes every read refuse.
#[cfg(test)]
pub(crate) async fn readers_with_fallback(
    state: &AppState,
    install: &Install,
    org: Uuid,
    project: Uuid,
    conversation: &str,
) -> AppResult<ResolvedAudience> {
    TurnChannel::new()
        .readers_with_fallback(state, install, org, project, conversation)
        .await
}

#[cfg(test)]
pub(crate) async fn readers(
    state: &AppState,
    install: &Install,
    org: Uuid,
    project: Uuid,
    conversation: &str,
) -> AppResult<Vec<Uuid>> {
    Ok(
        readers_with_fallback(state, install, org, project, conversation)
            .await?
            .readers,
    )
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
    all_active_have(state, org_id, resource_id, permission, true).await
}

/// [`resource_permission_for_all_active_members`] without guests, who can never read a project:
/// whether `org_id` has a full member and every full member has `permission`.
pub(crate) async fn resource_permission_for_all_full_members(
    state: &AppState,
    org_id: Uuid,
    resource_id: Uuid,
    permission: &str,
) -> AppResult<bool> {
    all_active_have(state, org_id, resource_id, permission, false).await
}

async fn all_active_have(
    state: &AppState,
    org_id: Uuid,
    resource_id: Uuid,
    permission: &str,
    guests: bool,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS ( \
            SELECT 1 FROM memberships m \
            JOIN users u ON u.id=m.user_id \
            WHERE m.org_id=$1 AND m.active AND u.active AND ($4 OR m.kind='member') \
         ) AND NOT EXISTS ( \
            SELECT 1 FROM memberships m \
            JOIN users u ON u.id=m.user_id \
            WHERE m.org_id=$1 AND m.active AND u.active AND ($4 OR m.kind='member') \
              AND NOT authz_permission_valid($1,m.user_id,$2,$3,false,ARRAY[]::uuid[]) \
         )",
    )
    .bind(org_id)
    .bind(resource_id)
    .bind(permission)
    .bind(guests)
    .fetch_one(&state.pool)
    .await?)
}

fn linked_actors_from_people(people: Vec<Person>) -> Option<Vec<Uuid>> {
    let mut actors = Vec::new();
    for person in people {
        match person {
            Person::App | Person::Bot => {}
            Person::Linked(actor) => actors.push(actor),
            Person::Unlinked => return None,
        }
    }
    Some(actors)
}

/// Returns every linked human member's actor UUID in a private channel or group DM already
/// verified as a closed audience via `conversations.info` in the same turn (≤`MAX_MEMBERS`, no
/// unlinked humans, bots/apps ignored), or `None` when it is too large or contains an unlinked
/// person. Only fetches live `conversations.members`.
pub(crate) async fn private_linked_actors_verified_closed(
    state: &AppState,
    install: &Install,
    conversation: &str,
) -> AppResult<Option<Vec<Uuid>>> {
    let Some(ids) = install
        .provider
        .closed_private_members(install, conversation, MAX_MEMBERS)
        .await?
    else {
        return Ok(None);
    };
    let people = people_from_ids(state, install, ids).await?;
    Ok(linked_actors_from_people(people))
}

/// Whether everyone who reads `conversation` may read `documents` and the thread they show on,
/// when they show on one.
/// `user` is the other person of a direct message. Anyone who is not a linked member, and any
/// conversation whose readers cannot be told, answers `false`.
pub(crate) async fn reads_document(
    state: &AppState,
    install: &Install,
    conversation: &str,
    kind: super::slack::UnfurlChannel,
    user: &str,
    (org, project, thread): (Uuid, Uuid, Option<Uuid>),
    documents: Vec<Uuid>,
) -> AppResult<bool> {
    let actors = match kind {
        super::slack::UnfurlChannel::DirectIm => linked_actor(state, install.id, user)
            .await?
            .map(|actor| vec![actor]),
        super::slack::UnfurlChannel::ClosedPrivate => {
            private_linked_actors_verified_closed(state, install, conversation).await?
        }
        _ => None,
    };
    let Some(actors) = actors.filter(|actors| !actors.is_empty()) else {
        return Ok(false);
    };
    for actor in &actors {
        if !reads_all(state, *actor, org, project, thread.as_slice()).await? {
            return Ok(false);
        }
    }
    let asked = documents.len();
    let readable =
        crate::knowledge_files::readable_by_all(state, org, project, &actors, documents).await?;
    Ok(readable.len() == asked)
}

/// Whether a thread's entry may be copied into `conversation`. An entry about a document whose
/// access is narrower than its thread's is copied only where everyone may read that document;
/// every other entry follows the thread. Anything that cannot be checked is not copied.
pub(crate) async fn may_copy_entry(
    state: &AppState,
    install: &Install,
    conversation: &str,
    thread: Uuid,
    entry: &serde_json::Value,
) -> bool {
    match copies_entry(state, install, conversation, thread, entry).await {
        Ok(copies) => copies,
        Err(error) => {
            tracing::info!(%error, install = %install.id, "thread entry kept out of chat: readers unknown");
            false
        }
    }
}

async fn copies_entry(
    state: &AppState,
    install: &Install,
    conversation: &str,
    thread: Uuid,
    entry: &serde_json::Value,
) -> AppResult<bool> {
    use crate::thread_conversation::readers;
    let documents = readers::documents(std::slice::from_ref(entry));
    if !readers::narrowed(&state.pool, &documents).await? {
        return Ok(true);
    }
    let place: Option<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT org_id,project_id FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?;
    let Some((org, Some(project))) = place else {
        return Ok(false);
    };
    let info = super::slack::api::call(
        &install.token,
        "conversations.info",
        serde_json::json!({"channel": conversation}),
    )
    .await?;
    let channel = &info["channel"];
    let user = channel["user"].as_str().unwrap_or_default();
    let kind = super::slack::unfurl_channel_kind(channel, user);
    let place = (org, project, Some(thread));
    reads_document(state, install, conversation, kind, user, place, documents).await
}

/// Whether `actor` has project-level `read` permission on `(org_id, project_id)`.
pub(crate) async fn actor_reads_project(
    state: &AppState,
    actor: Uuid,
    org_id: Uuid,
    project_id: Uuid,
) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar("SELECT authz_permission_valid($1,$2,$3,'read',false,ARRAY[]::uuid[])")
            .bind(org_id)
            .bind(actor)
            .bind(project_id)
            .fetch_one(&state.pool)
            .await?,
    )
}

/// Batched lookup of live linked members for `users` on `install` in a single SQL query.
pub(crate) async fn linked_actors(
    state: &AppState,
    install: Uuid,
    users: &[String],
) -> AppResult<HashMap<String, Uuid>> {
    if users.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT l.external_user_id, l.actor_id \
         FROM chat_links l \
         JOIN agent_connections c ON c.id = l.connection_id \
         WHERE l.install_id = $1 \
           AND l.external_user_id = ANY($2) \
           AND l.revoked_at IS NULL \
           AND c.revoked_at IS NULL \
           AND c.expires_at > now()",
    )
    .bind(install)
    .bind(users)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.into_iter().collect())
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

/// Whether `conversation` is shared outside this workspace (e.g. Slack Connect) or cannot be
/// verified as internal. Fails closed: a Slack API error or unknown provider counts as external.
pub(crate) async fn conversation_is_external(install: &Install, conversation: &str) -> bool {
    match install.provider {
        super::Provider::Slack => {
            super::slack::shared_with_others(&install.token, conversation).await != Some(false)
        }
    }
}

/// Whether a platform-telemetry read on a private-Signals project is allowed for this chat
/// origin. Answers `true` only when no chat-origin row exists for `conversation`/`thread`, or
/// every matching row has `external = false`. Any database error fails closed (`false`).
pub(crate) async fn chat_origin_allows_platform(
    state: &AppState,
    conversation: Option<Uuid>,
    thread: Option<Uuid>,
) -> bool {
    if let Some(conv_id) = conversation {
        let ask_external: Result<Option<bool>, sqlx::Error> = sqlx::query_scalar(
            "SELECT a.external \
             FROM agent_conversations c \
             JOIN chat_ask_audiences a \
               ON a.org_id = c.org_id \
              AND a.actor_id = c.creator_id \
              AND a.creation_operation = c.creation_operation \
             WHERE c.id = $1",
        )
        .bind(conv_id)
        .fetch_optional(&state.pool)
        .await;
        match ask_external {
            Ok(Some(true)) => return false,
            Ok(Some(false)) | Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, conversation = %conv_id, "chat-origin platform guard failed closed on chat_ask_audiences");
                return false;
            }
        }
    }
    if conversation.is_some() || thread.is_some() {
        let all_internal: Result<Option<bool>, sqlx::Error> = sqlx::query_scalar(
            "SELECT bool_and(NOT t.external) \
             FROM intelligence_channel_threads t \
             WHERE ($1::uuid IS NOT NULL AND t.conversation_id = $1) \
                OR ($2::uuid IS NOT NULL AND t.resource_id = $2) \
                OR ($1::uuid IS NOT NULL AND t.resource_id IN ( \
                       SELECT thread_id FROM agent_conversations WHERE id = $1 AND thread_id IS NOT NULL \
                       UNION \
                       SELECT thread_id FROM team_work WHERE conversation_id = $1 \
                   ))",
        )
        .bind(conversation)
        .bind(thread)
        .fetch_one(&state.pool)
        .await;
        match all_internal {
            Ok(Some(false)) => return false,
            Ok(Some(true)) | Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, ?conversation, ?thread, "chat-origin platform guard failed closed on intelligence_channel_threads");
                return false;
            }
        }
    }
    true
}

/// Platform-telemetry origin guard for an [`crate::intelligence::ExecutionContext`] (Chief or a
/// thread's delivery agent) on a private-Signals project. Refuses (`false`) when any matching
/// chat-origin row has `external = true`, or when the context carries an external grant whose
/// conversation/thread origin cannot be resolved.
pub(crate) async fn execution_context_allows_platform(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
) -> bool {
    if context.external_grant_id.is_some() {
        let Some(conv_id) = context.conversation_id else {
            return false;
        };
        let exists: Result<bool, sqlx::Error> =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations WHERE id = $1)")
                .bind(conv_id)
                .fetch_one(&state.pool)
                .await;
        match exists {
            Ok(true) => {}
            Ok(false) => return false,
            Err(error) => {
                tracing::warn!(%error, conversation = %conv_id, "chat-origin platform guard failed closed resolving conversation");
                return false;
            }
        }
    }
    chat_origin_allows_platform(state, context.conversation_id, context.resource_id).await
}

/// Whether `actor` can read every thread, in `org_id` and `project_id`.
pub(super) async fn reads_all(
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
    use super::{ConversationAudience, InlineBlocked};
    use crate::chat::slack::ChannelInfo;

    fn audience(
        external: bool,
        closed: bool,
        members: Option<usize>,
        cannot_read: usize,
    ) -> ConversationAudience {
        ConversationAudience {
            info: ChannelInfo {
                external,
                closed_audience: closed,
            },
            members,
            linked: 2,
            cannot_read,
            unlinked_human: false,
        }
    }

    #[test]
    fn conversation_picture_shows_in_an_internal_channel_with_unlinked_people() {
        // 5 members, 2 linked who both read: the 3 others (unlinked or bots) do not block it.
        assert_eq!(audience(false, true, Some(5), 0).blocked(), None);
    }

    #[test]
    fn conversation_picture_stays_a_link_in_slack_connect() {
        assert_eq!(
            audience(true, true, Some(5), 0).blocked(),
            Some(InlineBlocked::External)
        );
    }

    #[test]
    fn conversation_picture_stays_a_link_in_a_public_or_too_large_channel() {
        assert_eq!(
            audience(false, false, None, 0).blocked(),
            Some(InlineBlocked::Public)
        );
        assert_eq!(
            audience(false, true, None, 0).blocked(),
            Some(InlineBlocked::TooLarge)
        );
    }

    #[test]
    fn conversation_picture_stays_a_link_when_a_linked_member_cannot_read() {
        assert_eq!(
            audience(false, true, Some(5), 1).blocked(),
            Some(InlineBlocked::MemberCannotRead)
        );
    }

    use super::{Member, everyone_reads};

    /// A thread's entry is copied into a channel as before, except one about a document whose
    /// access is narrower than its thread's: that needs a channel where everyone may read it.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_channel_gets_an_entry_only_when_its_readers_may_read_the_document()
    -> anyhow::Result<()> {
        use crate::{
            chat::{Install, Provider},
            system_mcp::events::{roleplay_eval::teammate, tests as events},
            thread_conversation::readers::fixture,
        };
        use axum::{Json, Router, extract::Path, routing::post};
        use serde_json::json;
        use uuid::Uuid;

        let stub = Router::new().route(
            "/{method}",
            post(|Path(method): Path<String>, body: String| async move {
                Json(match method.as_str() {
                    "conversations.info" => json!({"ok": true, "channel": {
                        "is_channel": true, "is_private": !body.contains("CPUBLIC"), "is_member": true}}),
                    "conversations.members" => json!({"ok": true, "members": if body.contains("CREADERS") {
                        vec!["UBOT", "UANA"]
                    } else if body.contains("CSTRANGER") {
                        vec!["UBOT", "UANA", "USTRANGER"]
                    } else {
                        vec!["UBOT", "UANA", "UBOB"]
                    }}),
                    "users.info" => json!({"ok": true, "user": {"is_bot": false}}),
                    _ => json!({"ok": false, "error": "unknown_method"}),
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        // SAFETY: isolated database tests run in a separate process.
        unsafe {
            std::env::set_var(
                "STUDIO_SLACK_API_URL",
                format!("http://{}", listener.local_addr()?),
            )
        };
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, stub).await;
        });
        studio_db::test_util::isolated("channel_entry_readers", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let ana = events::member(&state, "Ana").await?;
            let bob = teammate(&state, &ana, "Bob").await?;
            let install = Install {
                id: Uuid::new_v4(),
                provider: Provider::Slack,
                token: "xoxb-test".into(),
                app_user_id: "UBOT".into(),
                app_version: crate::chat::slack::MANIFEST_VERSION,
                managed: true,
            };
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,project_id,app_version) VALUES($1,$2,'slack','T1','UBOT','tok',$3,$4)")
                .bind(install.id).bind(ana.org_id).bind(ana.project_id).bind(install.app_version).execute(&pool).await?;
            for (user, to) in [("UANA", &ana), ("UBOB", &bob)] {
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
                    .bind(Uuid::new_v4()).bind(install.id).bind(user).bind(to.actor_id).bind(to.id).execute(&pool).await?;
            }
            let thread: Uuid = crate::workspace::create_thread_as(
                &state,
                ana.actor_id,
                crate::workspace::CreateThread {
                    org_id: ana.org_id,
                    project_id: Some(ana.project_id),
                    idea: "Checkout".into(),
                    operation_id: "start".into(),
                    attachment_ids: Vec::new(),
                },
            )
            .await?["id"]
                .as_str()
                .expect("thread id")
                .parse()?;
            let open = fixture::document(&state, &ana, thread).await?;
            let refused = fixture::document(&state, &ana, thread).await?;
            fixture::deny(&state, &bob, refused).await?;
            let kept = fixture::document(&state, &ana, thread).await?;
            fixture::keep_to(&state, &ana, kept).await?;
            for channel in ["CREADERS", "CSTRANGER", "CBOTH", "CPUBLIC"] {
                for (entry, narrow) in [
                    (json!({"about": null, "data": {}}), false),
                    (json!({"about": {"kind": "document", "id": open}, "data": {}}), false),
                    (json!({"about": {"kind": "document", "id": refused}, "data": {}}), true),
                    (json!({"about": {"kind": "document", "id": kept}, "data": {}}), true),
                    (json!({"about": null, "data": {"documentId": refused}}), true),
                ] {
                    let copied = super::may_copy_entry(&state, &install, channel, thread, &entry).await;
                    assert_eq!(copied, !narrow || channel == "CREADERS", "{channel}: {entry}");
                }
            }
            Ok(())
        })
        .await?;
        server.abort();
        Ok(())
    }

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

    #[tokio::test]
    async fn conversation_is_external_fails_closed_on_shared_flags_and_errors() -> anyhow::Result<()>
    {
        use axum::{Json, Router, extract::Path, routing::post};
        use serde_json::json;

        const CHILD: &str = "STUDIO_CHAT_ORIGIN_EXTERNAL_TEST_CHILD";
        let test_name = "chat::audience::tests::conversation_is_external_fails_closed_on_shared_flags_and_errors";
        if std::env::var(CHILD).as_deref() != Ok(test_name) {
            let output = tokio::process::Command::new(std::env::current_exe()?)
                .args([test_name, "--exact", "--nocapture"])
                .env(CHILD, test_name)
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let app = Router::new().route(
            "/{method}",
            post(|Path(method): Path<String>, body: String| async move {
                if method != "conversations.info" {
                    return Json(json!({"ok": false, "error": "unknown_method"}));
                }
                if body.contains("C_PLAIN_PRIVATE") {
                    Json(json!({
                        "ok": true,
                        "channel": {
                            "id": "C_PLAIN_PRIVATE",
                            "is_private": true,
                            "is_shared": false,
                            "is_ext_shared": false,
                            "is_org_shared": false,
                            "is_pending_ext_shared": false
                        }
                    }))
                } else if body.contains("C_EXT_SHARED") {
                    Json(json!({"ok": true, "channel": {"id": "C_EXT_SHARED", "is_private": true, "is_ext_shared": true}}))
                } else if body.contains("C_PENDING_EXT") {
                    Json(json!({"ok": true, "channel": {"id": "C_PENDING_EXT", "is_private": true, "is_pending_ext_shared": true}}))
                } else if body.contains("C_ORG_SHARED") {
                    Json(json!({"ok": true, "channel": {"id": "C_ORG_SHARED", "is_private": true, "is_org_shared": true}}))
                } else if body.contains("C_SHARED") {
                    Json(json!({"ok": true, "channel": {"id": "C_SHARED", "is_private": true, "is_shared": true}}))
                } else {
                    Json(json!({"ok": false, "error": "channel_not_found"}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &url);
        }

        let install = crate::chat::Install {
            id: uuid::Uuid::new_v4(),
            provider: crate::chat::Provider::Slack,
            app_user_id: "UAPP".into(),
            token: "xoxb-test".into(),
            app_version: 0,
            managed: true,
        };
        assert!(
            !super::conversation_is_external(&install, "C_PLAIN_PRIVATE").await,
            "plain private channel is internal"
        );
        for channel in [
            "C_EXT_SHARED",
            "C_PENDING_EXT",
            "C_ORG_SHARED",
            "C_SHARED",
            "C_API_ERROR",
        ] {
            assert!(
                super::conversation_is_external(&install, channel).await,
                "{channel} must count as external"
            );
        }
        server.abort();
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_chat_origin_allows_platform_guard() -> anyhow::Result<()> {
        use crate::intelligence::ExecutionContext;
        use crate::system_mcp::events::tests::{member, state_for};
        use uuid::Uuid;

        studio_db::test_util::isolated("chat_origin_guard", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let owner = member(&state, "Guard owner").await?;
            let insert_conv = |pool: sqlx::PgPool, id: Uuid, thread: Option<Uuid>, op: &'static str| async move {
                sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
                    .bind(id).bind(owner.org_id).bind(thread.unwrap_or(owner.project_id)).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
                sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,$6,'system-agent')")
                    .bind(id).bind(owner.org_id).bind(thread).bind(owner.project_id).bind(owner.actor_id).bind(op).execute(&pool).await?;
                anyhow::Ok(())
            };
            let web_conv = Uuid::new_v4();
            insert_conv(pool.clone(), web_conv, None, "web-op").await?;
            assert!(
                super::chat_origin_allows_platform(&state, Some(web_conv), Some(owner.project_id)).await,
                "Studio web conversation with no chat-origin row is allowed"
            );

            // External ask in chat_ask_audiences -> refused
            let ext_conv = Uuid::new_v4();
            insert_conv(pool.clone(), ext_conv, None, "ask-ext").await?;
            sqlx::query("INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external) VALUES($1,$2,'ask-ext',ARRAY[$2],true)")
                .bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
            assert!(
                !super::chat_origin_allows_platform(&state, Some(ext_conv), Some(owner.project_id)).await,
                "external chat_ask_audiences row is refused"
            );

            // Internal ask in chat_ask_audiences -> allowed
            let int_conv = Uuid::new_v4();
            insert_conv(pool.clone(), int_conv, None, "ask-int").await?;
            sqlx::query("INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external) VALUES($1,$2,'ask-int',ARRAY[$2],false)")
                .bind(owner.org_id).bind(owner.actor_id).execute(&pool).await?;
            assert!(
                super::chat_origin_allows_platform(&state, Some(int_conv), Some(owner.project_id)).await,
                "internal chat_ask_audiences row is allowed"
            );

            // Thread with external intelligence_channel_threads row -> refused via thread, conversation, or team_work
            let thread = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(thread).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'T','B','delivery')")
                .bind(thread).execute(&pool).await?;
            let deliv_conv = Uuid::new_v4();
            insert_conv(pool.clone(), deliv_conv, Some(thread), "deliv-op").await?;
            sqlx::query("INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,conversation_id,initiating_actor_id,audience,external) VALUES($1,$2,'T1','CEXT:1.1',$3,$4,$5,ARRAY[$5],true)")
                .bind(owner.org_id).bind(Uuid::new_v4()).bind(thread).bind(deliv_conv).bind(owner.actor_id).execute(&pool).await?;
            assert!(
                !super::chat_origin_allows_platform(&state, Some(deliv_conv), Some(thread)).await,
                "external channel thread is refused"
            );
            assert!(
                !super::chat_origin_allows_platform(&state, None, Some(thread)).await,
                "external channel thread refused by thread id alone"
            );

            // Unresolvable chat origin on ExecutionContext -> refused
            let unresolvable = ExecutionContext {
                organization_id: owner.org_id,
                actor_id: owner.actor_id,
                initiating_actor_id: owner.actor_id,
                conversation_id: None,
                audience: vec![owner.actor_id],
                project_id: Some(owner.project_id),
                resource_id: None,
                policy_revision: 1,
                external_grant_id: Some(owner.id),
                capabilities: vec![],
            };
            assert!(
                !super::execution_context_allows_platform(&state, &unresolvable).await,
                "external grant with no conversation or resource cannot resolve origin"
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_linked_actors_batching_and_concurrent_is_bot_short_circuit()
    -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path, routing::post};
        use serde_json::json;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use uuid::Uuid;

        const CHILD: &str = "STUDIO_AUDIENCE_BATCH_TEST_CHILD";
        let test_name = "chat::audience::tests::postgres_linked_actors_batching_and_concurrent_is_bot_short_circuit";
        if std::env::var(CHILD).as_deref() != Ok(test_name) {
            let output = tokio::process::Command::new(std::env::current_exe()?)
                .args([test_name, "--exact", "--ignored", "--nocapture"])
                .env(CHILD, test_name)
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let info_calls = Arc::new(AtomicUsize::new(0));
        let members_calls = Arc::new(AtomicUsize::new(0));
        let info_c = info_calls.clone();
        let members_c = members_calls.clone();
        let app = Router::new().route(
            "/{method}",
            post(move |Path(method): Path<String>, body: String| {
                let info_c = info_c.clone();
                let members_c = members_c.clone();
                async move {
                    match method.as_str() {
                        "conversations.info" => {
                            info_c.fetch_add(1, Ordering::SeqCst);
                            Json(json!({
                                "ok": true,
                                "channel": {"id": "C_PRIV", "is_private": true}
                            }))
                        }
                        "conversations.members" => {
                            members_c.fetch_add(1, Ordering::SeqCst);
                            Json(json!({
                                "ok": true,
                                "members": ["UAPP", "U_L1", "U_L2", "U_BOT1", "U_BOT2"]
                            }))
                        }
                        "users.info" => {
                            if body.contains("U_BOT") {
                                Json(json!({"ok": true, "user": {"is_bot": true}}))
                            } else if body.contains("U_HUMAN") {
                                Json(json!({"ok": true, "user": {"is_bot": false}}))
                            } else {
                                Json(json!({"ok": false, "error": "user_not_found"}))
                            }
                        }
                        _ => Json(json!({"ok": true})),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &url);
        }

        let res = studio_db::test_util::isolated("audience_batch", |pool| async move {
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let m1 = crate::system_mcp::events::tests::member(&state, "M1").await?;
            let m2 = crate::system_mcp::events::tests::member(&state, "M2").await?;
            let install_id = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UAPP','token-ref',1)")
                .bind(install_id).bind(m1.org_id).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_L1',$3,$4)")
                .bind(Uuid::new_v4()).bind(install_id).bind(m1.actor_id).bind(m1.id).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_L2',$3,$4)")
                .bind(Uuid::new_v4()).bind(install_id).bind(m2.actor_id).bind(m2.id).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id,revoked_at) VALUES($1,$2,'U_REVOKED',$3,$4,now())")
                .bind(Uuid::new_v4()).bind(install_id).bind(m1.actor_id).bind(m1.id).execute(&pool).await?;

            // 1. Batched linked_actors returns live links and excludes revoked/missing ones.
            let batch = super::linked_actors(
                &state,
                install_id,
                &["U_L1".into(), "U_L2".into(), "U_REVOKED".into(), "U_NONE".into()],
            )
            .await?;
            assert_eq!(batch.len(), 2);
            assert_eq!(batch.get("U_L1"), Some(&m1.actor_id));
            assert_eq!(batch.get("U_L2"), Some(&m2.actor_id));

            let install = crate::chat::Install {
                id: install_id,
                provider: crate::chat::Provider::Slack,
                app_user_id: "UAPP".into(),
                token: "xoxb-test".into(),
                app_version: 1,
                managed: true,
            };

            // 2. people_from_ids handles linked + concurrent bots, short-circuits on unlinked human,
            //    and fails closed on Slack API error.
            let ok_people = super::people_from_ids(
                &state,
                &install,
                vec!["UAPP".into(), "U_L1".into(), "U_L2".into(), "U_BOT1".into(), "U_BOT2".into()],
            )
            .await?;
            assert!(ok_people.contains(&super::Person::App));
            assert!(ok_people.contains(&super::Person::Linked(m1.actor_id)));
            assert!(ok_people.contains(&super::Person::Linked(m2.actor_id)));
            assert_eq!(
                ok_people.iter().filter(|p| **p == super::Person::Bot).count(),
                2
            );

            let short_circuited = super::people_from_ids(
                &state,
                &install,
                vec!["U_L1".into(), "U_BOT1".into(), "U_HUMAN".into(), "U_BOT2".into()],
            )
            .await?;
            assert_eq!(short_circuited, vec![super::Person::Unlinked]);

            let err_res = super::people_from_ids(
                &state,
                &install,
                vec!["U_L1".into(), "U_ERR".into()],
            )
            .await;
            assert!(err_res.is_err(), "is_bot API error must fail closed");

            // 3. private_linked_actors_verified_closed skips conversations.info completely.
            let actors = super::private_linked_actors_verified_closed(&state, &install, "C_PRIV")
                .await?
                .expect("closed private actors");
            assert_eq!(info_calls.load(Ordering::SeqCst), 0, "must skip duplicate conversations.info");
            assert_eq!(members_calls.load(Ordering::SeqCst), 1);
            assert_eq!(actors.len(), 2);
            assert!(actors.contains(&m1.actor_id));
            assert!(actors.contains(&m2.actor_id));

            Ok(())
        })
        .await;
        server.abort();
        res
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_standalone_prototype_inlines_only_for_an_internal_channel_of_readers()
    -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Path, routing::post};
        use serde_json::json;
        use uuid::Uuid;

        const CHILD: &str = "STUDIO_AUDIENCE_CONVERSATION_TEST_CHILD";
        let test_name = "chat::audience::tests::postgres_standalone_prototype_inlines_only_for_an_internal_channel_of_readers";
        if std::env::var(CHILD).as_deref() != Ok(test_name) {
            let output = tokio::process::Command::new(std::env::current_exe()?)
                .args([test_name, "--exact", "--ignored", "--nocapture"])
                .env(CHILD, test_name)
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        // Each case has its own channel: Slack lookups are cached for 20s per channel.
        let app = Router::new().route(
            "/{method}",
            post(|Path(method): Path<String>, body: String| async move {
                let is = |name: &str| body.contains(name);
                Json(match method.as_str() {
                    "conversations.info" if is("C_INFO_ERROR") => {
                        json!({"ok": false, "error": "channel_not_found"})
                    }
                    "conversations.info" => json!({"ok": true, "channel": {
                        "is_private": !is("C_PUBLIC") && !is("G_MPIM"),
                        "is_mpim": is("G_MPIM"),
                        "is_ext_shared": is("C_CONNECT"),
                        "is_org_shared": is("C_ORG"),
                        "is_pending_ext_shared": is("C_PENDING"),
                    }}),
                    "conversations.members" if is("C_MEMBERS_ERROR") => {
                        json!({"ok": false, "error": "fetch_members_failed"})
                    }
                    "conversations.members" => {
                        let mut members =
                            vec!["UAPP".to_owned(), "U_OWNER".into(), "U_READER".into()];
                        for (channel, extra) in [
                            ("C_BOT", "U_BOT"),
                            ("C_GUEST", "U_GUEST"),
                            ("C_OUTSIDER", "U_OUTSIDER"),
                            ("C_SUSPENDED", "U_SUSPENDED"),
                            ("C_USER_ERROR", "U_ERROR"),
                            ("C_MIXED", "U_GUEST"),
                            ("C_MIXED", "U_OUTSIDER"),
                        ] {
                            if is(channel) {
                                members.push(extra.into());
                            }
                        }
                        if is("C_LARGE") {
                            members.extend((0..super::MAX_MEMBERS).map(|n| format!("U_BOT{n}")));
                        }
                        json!({"ok": true, "members": members})
                    }
                    "users.info" if is("U_BOT") => json!({"ok": true, "user": {"is_bot": true}}),
                    "users.info" if is("U_GUEST") => json!({"ok": true, "user": {"is_bot": false}}),
                    _ => json!({"ok": false, "error": "user_not_found"}),
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_SLACK_API_URL", &url);
        }

        let res = studio_db::test_util::isolated("audience_conversation", |pool| async move {
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let owner = crate::system_mcp::events::tests::member(&state, "Owner").await?;
            let install_id = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UAPP','token-ref',1)")
                .bind(install_id).bind(owner.org_id).execute(&pool).await?;
            let owner_link = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_OWNER',$3,$4)")
                .bind(owner_link).bind(install_id).bind(owner.actor_id).bind(owner.id).execute(&pool).await?;
            for (user, reads, suspended) in [
                ("U_READER", true, false),
                ("U_OUTSIDER", false, false),
                ("U_SUSPENDED", true, true),
            ] {
                let (actor, connection) = (Uuid::new_v4(), Uuid::new_v4());
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(actor).bind(user).execute(&pool).await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id,active,suspended_at) VALUES($1,$2,true,CASE WHEN $3 THEN now() END)")
                    .bind(owner.org_id).bind(actor).bind(suspended).execute(&pool).await?;
                if reads {
                    crate::media::tests::grant(&pool, owner.org_id, owner.project_id, actor, &["read"]).await;
                }
                sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',$1::text,now()+interval '1 hour')")
                    .bind(connection).bind(actor).bind(owner.org_id).bind(owner.project_id).execute(&pool).await?;
                sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
                    .bind(Uuid::new_v4()).bind(install_id).bind(user).bind(actor).bind(connection).execute(&pool).await?;
            }

            let invocation = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'conversation',true,$4)")
                .bind(invocation).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,'standalone-prototype')")
                .bind(invocation).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id).execute(&pool).await?;
            crate::media::tests::grant(&pool, owner.org_id, invocation, owner.actor_id, &["read"]).await;
            sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'C_OK','1700.1',$2,$3,'ev','answered')")
                .bind(install_id).bind(owner_link).bind(invocation).execute(&pool).await?;

            let install = crate::chat::Install {
                id: install_id,
                provider: crate::chat::Provider::Slack,
                app_user_id: "UAPP".into(),
                token: "xoxb-test".into(),
                app_version: 1,
                managed: true,
            };
            // (channel, inline, someone with no link, so the post offers a share link)
            for (channel, inline, unlinked_human) in [
                ("C_OK", true, false),
                ("G_MPIM", true, false),
                ("C_BOT", true, false),
                ("C_PUBLIC", false, false),
                ("C_CONNECT", false, false),
                ("C_ORG", false, false),
                ("C_PENDING", false, false),
                // Unlinked people no longer block a conversation picture in an internal channel,
                // but they are counted so the post offers a share link.
                ("C_GUEST", true, true),
                ("C_MIXED", false, false),
                ("C_OUTSIDER", false, false),
                ("C_SUSPENDED", false, false),
                ("C_LARGE", false, false),
                ("C_INFO_ERROR", false, false),
                ("C_MEMBERS_ERROR", false, false),
                // Slack could not say whether this one is a bot: counted as a person.
                ("C_USER_ERROR", true, true),
            ] {
                assert_eq!(
                    super::may_inline_conversation(&state, &install, &owner, channel, invocation).await,
                    super::ConversationInline { inline, unlinked_human },
                    "{channel}"
                );
            }
            assert!(
                !super::may_inline_conversation(&state, &install, &owner, "C_OK", Uuid::new_v4())
                    .await
                    .inline,
                "an unknown conversation"
            );
            Ok(())
        })
        .await;
        server.abort();
        res
    }
}

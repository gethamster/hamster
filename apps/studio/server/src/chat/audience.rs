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

/// Resolved audience for a shared chat conversation.
/// `fallback` is `false` only when the provider returned a closed private membership where every
/// human participant is linked to a Studio member. Otherwise `fallback` is `true` and `readers`
/// is the home project's reader set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedAudience {
    pub(crate) readers: Vec<Uuid>,
    pub(crate) fallback: bool,
}

/// The members whose read access bounds what the app may surface in the shared `conversation`
/// (feature faee83e1 section 3.3): the linked members there. With an unlinked person, a public,
/// shared or larger conversation, or any failure to tell, every member who can read the bound
/// `project` instead, so only what all of them may read is surfaced. Sorted, without repeats;
/// more than 500 makes every read refuse.
pub(crate) async fn readers_with_fallback(
    state: &AppState,
    install: &Install,
    org: Uuid,
    project: Uuid,
    conversation: &str,
) -> AppResult<ResolvedAudience> {
    let people = match people(state, install, conversation).await {
        Ok(people) => people,
        Err(error) => {
            tracing::info!(%error, install = %install.id, "chat audience unknown: reads kept to the project's readers");
            None
        }
    };
    let (mut readers, fallback) = match people {
        Some(people) if !people.contains(&Person::Unlinked) => (
            people
                .into_iter()
                .filter_map(|person| match person {
                    Person::Linked(actor) => Some(actor),
                    _ => None,
                })
                .collect(),
            false,
        ),
        _ => (project_readers(state, org, project).await?, true),
    };
    readers.sort_unstable();
    readers.dedup();
    Ok(ResolvedAudience { readers, fallback })
}

#[cfg(test)]
pub(crate) async fn readers(
    state: &AppState,
    install: &Install,
    org: Uuid,
    project: Uuid,
    conversation: &str,
) -> AppResult<Vec<Uuid>> {
    Ok(readers_with_fallback(state, install, org, project, conversation)
        .await?
        .readers)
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
            project_id: None,
            app_version: 0,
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
}

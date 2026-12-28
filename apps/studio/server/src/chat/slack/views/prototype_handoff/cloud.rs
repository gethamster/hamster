//! `Build in cloud sandbox`: the prototype is attached to a project thread and a delivery starts
//! there with `team_work::start_in_thread`, the start an accepted decision's cloud build uses.
//!
//! The modal closes at once and the queue worker runs this, because starting a delivery takes
//! longer than Slack's 3-second `view_submission` limit. Every check `form()` made runs again.
use super::*;
use crate::team_work::{self, ThreadStart};

/// Why a cloud build cannot start now, or `None` when it can: the member's rights to create,
/// edit, approve and run work in the project, a thread free of other work, a repository, and a
/// coding model.
pub(super) async fn blocker(
    state: &AppState,
    grant: &Grant,
    org: Uuid,
    project: Uuid,
    thread: Option<Uuid>,
) -> AppResult<Option<CloudBlock>> {
    blocked(state, grant, org, project, thread, true).await
}

/// [`blocker`] for a chat ask (`team.delegate`). A member without approve is not blocked
/// there: the ask drafts its scope for an approver to accept, as before this check.
pub(crate) async fn delivery_blocker(
    state: &AppState,
    grant: &Grant,
    org: Uuid,
    project: Uuid,
) -> AppResult<Option<CloudBlock>> {
    blocked(state, grant, org, project, None, false).await
}

async fn blocked(
    state: &AppState,
    grant: &Grant,
    org: Uuid,
    project: Uuid,
    thread: Option<Uuid>,
    approve: bool,
) -> AppResult<Option<CloudBlock>> {
    // `git_merge` is what changing the project's Source settings needs; one read for all four.
    let rights = state
        .authz
        .permissions(
            grant.actor_id,
            org,
            project,
            &["create", "edit", "execute", "git_merge"],
        )
        .await?;
    let needed: &[&str] = if thread.is_some() {
        &["edit", "execute"]
    } else {
        &["create", "edit", "execute"]
    };
    if !needed.iter().all(|right| rights.allows(right))
        || (approve
            && crate::knowledge_files::acceptance::member_may(state, grant, "approve")
                .await?
                .is_none())
    {
        return Ok(Some(CloudBlock::Permission));
    }
    if let Some(thread) = thread {
        let busy: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1)")
                .bind(thread)
                .fetch_one(&state.pool)
                .await?;
        if busy {
            return Ok(Some(CloudBlock::Running(thread)));
        }
    }
    use crate::source::readiness::BuildSource;
    let gap = match crate::source::readiness::build_source(&state.pool, org, project).await? {
        BuildSource::Ready => None,
        BuildSource::NoRepository { github_connected } => Some(if github_connected {
            SourceGap::NoRepository
        } else {
            SourceGap::GitHubNotConnected
        }),
        BuildSource::OurGitInactive => Some(SourceGap::OurGitInactive),
    };
    if let Some(gap) = gap {
        let can_connect = match gap.right() {
            "git_merge" => rights.allows("git_merge"),
            right => state
                .authz
                .permissions(grant.actor_id, org, org, &[right])
                .await?
                .allows(right),
        };
        return Ok(Some(CloudBlock::Source { gap, can_connect }));
    }
    let mut readiness = json!({});
    crate::source::readiness::with_subscription(&state.pool, org, grant.actor_id, &mut readiness)
        .await?;
    if readiness["codingSubscription"] != true && readiness["hostedCoding"] != true {
        return Ok(Some(CloudBlock::Model));
    }
    Ok(None)
}

/// The direct message sent when the delivery could not start. `receipt` sends Markdown.
fn start_failed(origin: &str, media_id: Uuid, thread_url: &str) -> String {
    format!(
        "{} {PRODUCT_NAME} could not start the cloud sandbox build. Click Build prototype again to retry. Meanwhile, [open the prototype in {PRODUCT_NAME}]({}) or [open its thread]({thread_url}).",
        Status::Attention.icon(),
        prototype_url(origin, media_id)
    )
}

/// The delivery's start message. The sandbox mounts the thread's media read-only, so the
/// prototype is a file there, not a System MCP read.
fn cloud_brief(title: &str, media_id: Uuid, note: Option<&str>) -> String {
    let mut brief = format!(
        "Implement this prototype (“{title}”) from Slack. The full HTML is in your sandbox at `/sandbox/media/items/{media_id}.html` (read-only). Build it in the project's code, verify the result, and raise the change here."
    );
    if let Some(note) = note.map(str::trim).filter(|s| !s.is_empty()) {
        brief.push_str("\n\nNote from member:\n");
        brief.push_str(note);
    }
    brief
}

/// Starts the cloud build a submitted `Build prototype` modal chose, then replies in Slack as a
/// local send does. A refusal is sent to the member as a direct message, since the modal has
/// closed. Returns whether the event was handled.
#[allow(clippy::too_many_arguments)]
pub(in crate::chat::slack::views) async fn submit_cloud(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    media_id: Uuid,
    title: &str,
    source: Option<(String, String)>,
    fields: &Value,
) -> AppResult<bool> {
    let project_id = grant.project_id;
    let origin = state.config.origin();
    let refuse = |message: String| async move {
        receipt(state, install, event_id, grant, user, &message, false).await?;
        Ok(true)
    };

    // Mandatory ACL checklist (1-5), fail closed, as when the modal opened.
    if !worker::slack_member_proven(state, install, grant).await? {
        return refuse(NON_MEMBER_NOTICE.to_owned()).await;
    }
    let (org_id, item) =
        match share::verify_prototype_scope(state, install, project_id, media_id).await {
            Ok(found) => found,
            Err(AppError::Forbidden | AppError::NotFound) => {
                return refuse(NO_ACCESS_NOTICE.to_owned()).await;
            }
            Err(error) => return Err(error),
        };
    if item.kind != Kind::Html
        || item.state != State::Ready
        || !share_link::is_chief_prototype(&state.pool, item.id).await?
    {
        return refuse(NON_PROTOTYPE_NOTICE.to_owned()).await;
    }
    if item.uploader != grant.actor_id && !media::can_read(state, grant.actor_id, &item).await? {
        return refuse(NO_ACCESS_NOTICE.to_owned()).await;
    }
    let display_title = if title.trim().is_empty() {
        share::prototype_title(&item.caption)
    } else {
        title.to_owned()
    };

    let existing =
        find_reusable_thread_pool(state, grant.actor_id, org_id, project_id, media_id).await?;
    let existing_id = existing.as_ref().map(|(id, _)| *id);
    if let Some(block) = blocker(state, grant, org_id, project_id, existing_id).await? {
        return refuse(block.markdown(origin, project_id)).await;
    }

    let (thread_id, reused_existing) = match existing_id {
        Some(thread_id) => (thread_id, true),
        None => {
            attach_to_new_thread(
                state,
                grant,
                org_id,
                project_id,
                &item,
                &display_title,
                event_id,
            )
            .await?
        }
    };

    // The member's own rights within this connection's project, as a decision's build runs.
    let scoped = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(org_id, project_id, grant.id)),
        ..state.clone()
    };
    let brief = cloud_brief(&display_title, media_id, word(&fields["note"]));
    let outcome = team_work::start_in_thread(
        &scoped,
        grant,
        thread_id,
        &format!("proto-cloud:{event_id}"),
        &display_title,
        &brief,
        None,
    )
    .await;
    let url = thread_url(origin, thread_id);
    match outcome {
        Ok(ThreadStart::Started) => {}
        Ok(ThreadStart::AlreadyHasWork) => {
            return refuse(CloudBlock::Running(thread_id).markdown(origin, project_id)).await;
        }
        Ok(ThreadStart::MemberLacks(_)) => {
            return refuse(CloudBlock::Permission.markdown(origin, project_id)).await;
        }
        Err(error) => {
            tracing::warn!(%error, thread_id = %thread_id, "Slack prototype cloud build not started");
            return refuse(start_failed(origin, media_id, &url)).await;
        }
    }

    // Saved before Slack is told, so a retry of this event never starts or announces it twice.
    sqlx::query(
        "UPDATE chat_events SET envelope=envelope||jsonb_build_object('receiptQuiet',true) \
         WHERE install_id=$1 AND event_id=$2",
    )
    .bind(install.id)
    .bind(event_id)
    .execute(&state.pool)
    .await?;
    confirm_in_slack(
        state.clone(),
        install.clone(),
        Handoff {
            org: org_id,
            actor: grant.actor_id,
            user: user.to_owned(),
            title: display_title,
            thread: thread_id,
            reused_existing,
            source,
            destination: Destination::Cloud,
        },
    )
    .await;
    Ok(true)
}

/// Creates the project thread and attaches the prototype to it, so the delivery sandbox mounts
/// it, and whether an existing thread was reused instead. A retry of the same event returns the
/// same thread.
async fn attach_to_new_thread(
    state: &AppState,
    grant: &Grant,
    org_id: Uuid,
    project_id: Uuid,
    item: &media::Item,
    title: &str,
    event_id: &str,
) -> AppResult<(Uuid, bool)> {
    let media_id = item.id;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("proto-handoff:{media_id}"))
        .execute(&mut *tx)
        .await?;
    // A send that committed while this one waited for the lock already holds a thread.
    if let Some((thread_id, _)) =
        find_reusable_thread_in_tx(state, &mut tx, grant.actor_id, org_id, project_id, media_id)
            .await?
    {
        tx.rollback().await?;
        return Ok((thread_id, true));
    }
    let thread_id = workspace::create_thread_in_tx(
        state,
        &mut tx,
        grant.actor_id,
        CreateThread {
            org_id,
            project_id: Some(project_id),
            idea: format!("Implement prototype: {title}"),
            operation_id: format!("proto-cloud-thread:{event_id}"),
            attachment_ids: Vec::new(),
        },
        None,
        Some(title),
    )
    .await?;
    media::attach_in_tx(
        &mut tx,
        item,
        grant.actor_id,
        &media::Target::new(media::TargetRef::Thread(thread_id), media::Source::Chief),
    )
    .await?;
    conversation::record_media(&mut tx, media_id).await?;
    tx.commit().await?;
    workspace::log_thread_created(grant.actor_id, org_id, Some(project_id), thread_id);
    Ok((thread_id, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_and_failure_direct_messages_use_markdown_links() {
        let (project, media, thread) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let origin = "https://hamster.example.com/";
        let url = format!("https://hamster.example.com/threads/{thread}");
        let source = |gap, can_connect| CloudBlock::Source { gap, can_connect };
        let mut messages: Vec<String> = [
            CloudBlock::Permission,
            CloudBlock::Running(thread),
            source(SourceGap::NoRepository, true),
            CloudBlock::Model,
        ]
        .into_iter()
        .map(|block| block.markdown(origin, project))
        .collect();
        messages.push(start_failed(origin, media, &url));
        for message in &messages {
            assert!(!message.contains("<http"), "{message}");
            assert!(!message.contains('|'), "{message}");
            assert!(
                !message.lines().any(|l| l.trim_start().starts_with('>')),
                "{message}"
            );
        }
        assert!(messages[1].contains(&format!("[Open its thread in Hamster]({url})")));
        assert!(messages[2].contains("[Connect a repository](https://hamster.example.com/"));
        assert!(messages[3].contains(
            "[Settings → Inference](https://hamster.example.com/#settings/personal-inference)"
        ));
        assert!(!messages[4].contains("read media/"), "{}", messages[4]);
        assert!(messages[4].contains(&format!(
            "[open the prototype in Hamster](https://hamster.example.com/api/v1/media/{media})"
        )));
        assert!(messages[4].ends_with(&format!("[open its thread]({url}).")));
        // The modal keeps Slack mrkdwn links.
        assert!(
            CloudBlock::Running(thread)
                .text(origin, project)
                .contains(&format!("<{url}|Open its thread in Hamster>"))
        );
    }

    /// Who can fix a missing or broken Source is named, and the words that send them there are
    /// a link straight to the project's Source settings.
    #[test]
    fn source_refusals_name_who_acts_and_link_the_settings() {
        let project = Uuid::new_v4();
        let origin = "https://hamster.example.com";
        let settings = crate::source::readiness::settings_url(origin, project);
        for (gap, admin, member) in [
            (
                SourceGap::NoRepository,
                "Connect a repository",
                "Ask a project admin to connect one",
            ),
            (
                SourceGap::GitHubNotConnected,
                "Connect GitHub and choose a repository",
                "Ask an organization admin to connect a repository",
            ),
            (
                SourceGap::OurGitInactive,
                "Reconnect it",
                "Ask an organization admin to reconnect it",
            ),
        ] {
            let text = CloudBlock::Source {
                gap,
                can_connect: true,
            }
            .text(origin, project);
            assert!(text.contains(&format!("<{settings}|{admin}>")), "{text}");
            assert!(!text.contains("Ask a project admin"), "{text}");
            let text = CloudBlock::Source {
                gap,
                can_connect: false,
            }
            .text(origin, project);
            assert!(text.contains(member), "{text}");
            assert!(
                !text.contains("Connect GitHub"),
                "only an organization admin installs GitHub: {text}"
            );
            assert!(
                text.contains(&format!("<{settings}|project Source settings>")),
                "{text}"
            );
        }
        assert_eq!(SourceGap::NoRepository.right(), "git_merge");
        assert_eq!(SourceGap::GitHubNotConnected.right(), "manage_org");
        assert_eq!(SourceGap::OurGitInactive.right(), "manage_org");
        let inactive = CloudBlock::Source {
            gap: SourceGap::OurGitInactive,
            can_connect: true,
        };
        assert!(
            inactive
                .text(origin, project)
                .contains("Our Git connection is not active")
        );
    }

    #[test]
    fn cloud_brief_points_at_the_mounted_html_not_a_system_mcp_read() {
        let media = Uuid::new_v4();
        let brief = cloud_brief("Pricing Simulator", media, Some("  Use Tailwind tokens. "));
        assert!(
            brief.contains(&format!("`/sandbox/media/items/{media}.html`")),
            "{brief}"
        );
        assert!(!brief.contains("read media/"), "{brief}");
        assert!(
            brief.ends_with("Note from member:\nUse Tailwind tokens."),
            "{brief}"
        );
        assert!(!cloud_brief("Pricing", media, Some("  ")).contains("Note from member"));
    }
}

//! Moves a thread that opened with no work in routing's best guess (`project_unsure`) to the
//! project its member then names, so "it is in System" builds there. Only such a record moves:
//! nothing ran on it and nobody else follows it, so nothing of it stays in the guessed project.
use super::*;

/// What Chief tells the member when the record cannot move.
fn refused(origin: &str, thread: Uuid, why: &str) -> AppError {
    let url = crate::system_mcp::links::thread(origin, &thread.to_string());
    AppError::ConflictWithRecovery {
        message: format!("Hamster cannot move this thread to the project you named: {why}"),
        recovery: format!(
            "Open [the thread in Hamster]({url}) and ask Hamster to build it in the project it is in, or start a new ask in the right project."
        ),
    }
}

/// What Chief tells the member who named project `project`, where they may read but not open
/// threads. `moving`: a guessed thread stays where it is; otherwise no thread opened. The
/// project's access page names who can help.
pub(crate) async fn cannot_create(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    moving: bool,
) -> AppError {
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
            .bind(project)
            .bind(org)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten();
    let name = name.unwrap_or_else(|| "that project".into());
    let access = crate::system_mcp::links::project_settings(
        state.config.origin(),
        project,
        crate::system_mcp::links::ProjectSettingsPage::Access,
    );
    let (message, other) = if moving {
        (
            format!(
                "Hamster cannot move this thread to {name}: you cannot open threads in {name}. The thread stays where it is."
            ),
            "ask Hamster to build it in the project it is in",
        )
    } else {
        (
            format!(
                "Hamster cannot open this thread in {name}: you cannot open threads in {name}. No thread was opened."
            ),
            "name a project you can open threads in",
        )
    };
    AppError::ConflictWithRecovery {
        message,
        recovery: format!(
            "Ask an admin of {name} for access on [its access page]({access}), or {other}."
        ),
    }
}

/// What Chief tells the member when the guessed record was closed before they named a project.
pub(crate) fn closed(state: &AppState, thread: Uuid) -> AppError {
    let url = crate::system_mcp::links::thread(state.config.origin(), &thread.to_string());
    AppError::ConflictWithRecovery {
        message: "Hamster cannot move this thread to the project you named: it is closed.".into(),
        recovery: format!(
            "Reopen [the thread in Hamster]({url}) and name the project again, or start a new ask in the right project."
        ),
    }
}

/// Moves `thread` to `to` for `actor`. A thread already in `to` is a replay and changes nothing.
/// `state` checks the member's rights across projects: create in `to`, read in the guessed one.
pub(crate) async fn guessed_record(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    to: Uuid,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    delegate_claim::fence(&mut tx).await?;
    let from: Uuid = sqlx::query_scalar(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread' FOR UPDATE",
    )
    .bind(thread)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?
    .flatten()
    .ok_or(AppError::NotFound)?;
    if from == to {
        return Ok(());
    }
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT data->'delivery'->>'reason' FROM audit_events WHERE resource_id=$1 \
         AND action IN ('thread.origin','thread.delivery_hold') ORDER BY created_at DESC,id DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    if reason.as_deref() != Some(delivery_gate::Hold::ProjectUnsure.as_str()) {
        return Err(refused(
            state.config.origin(),
            thread,
            "it was not opened in a guessed project.",
        ));
    }
    let worked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1) \
             OR EXISTS(SELECT 1 FROM team_delegations WHERE thread_id=$1)",
    )
    .bind(thread)
    .fetch_one(&mut *tx)
    .await?;
    if worked {
        return Err(refused(
            state.config.origin(),
            thread,
            "work already started on it.",
        ));
    }
    // Only the asking member: no other member, follower, message author or teammate message.
    let shared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workspace_thread_members WHERE thread_id=$1 AND user_id<>$2) \
             OR EXISTS(SELECT 1 FROM thread_subscriptions WHERE thread_id=$1 AND member_id<>$2) \
             OR EXISTS(SELECT 1 FROM workspace_messages WHERE thread_id=$1 AND author_id<>$2) \
             OR EXISTS(SELECT 1 FROM team_messages WHERE thread_id=$1)",
    )
    .bind(thread)
    .bind(actor)
    .fetch_one(&mut *tx)
    .await?;
    if shared {
        return Err(refused(
            state.config.origin(),
            thread,
            "other people already follow it where it is.",
        ));
    }
    // Checked while the thread is locked, so the move and the rights agree.
    match state.authz.check(actor, org, to, "create").await {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => {
            return Err(cannot_create(state, org, to, true).await);
        }
        Err(error) => return Err(error),
    }
    match state.authz.check(actor, org, from, "read").await {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound) => {
            return Err(refused(
                state.config.origin(),
                thread,
                "you can no longer read the project it is in.",
            ));
        }
        Err(error) => return Err(error),
    }
    sqlx::query("UPDATE resources SET project_id=$2, parent_id=CASE WHEN parent_id=$3 THEN $2 ELSE parent_id END WHERE id=$1")
        .bind(thread)
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    // Its attachments, its activity feed (notifications) and lesson hints follow it; hints from
    // the guessed project's knowledge are dropped and derived again where it now is.
    sqlx::query("UPDATE resources SET project_id=$2 WHERE parent_id=$1 AND project_id=$3")
        .bind(thread)
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE thread_activity SET project_id=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM thread_lesson_triggers WHERE thread_id=$1")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,'thread.project_moved',$4)")
        .bind(org)
        .bind(actor)
        .bind(thread)
        .bind(json!({"from": from, "to": to, "actorId": actor}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    retire_list_cards(state, thread).await;
    tracing::info!(%thread, %from, %to, "guessed record moved to the named project");
    Ok(())
}

/// Removes the thread's card from the Slack thread lists it was posted to for the guessed
/// project; the next sweep posts it where its new project lists threads. A card Slack keeps
/// (an outage) stays tracked, so a later move or edit still finds it.
async fn retire_list_cards(state: &AppState, thread: Uuid) {
    let cards: Vec<(Uuid, String, String)> = match sqlx::query_as(
        "SELECT install_id,channel_id,parent_ts FROM slack_thread_list_rows WHERE resource_id=$1",
    )
    .bind(thread)
    .fetch_all(&state.pool)
    .await
    {
        Ok(cards) => cards,
        Err(error) => {
            tracing::warn!(%error, %thread, "moved thread: its list cards could not be read");
            return;
        }
    };
    for (install, channel, ts) in cards {
        let removed = match crate::chat::install(state, install).await {
            Ok(Some(found)) => crate::chat::slack::api::delete_message(&found.token, &channel, &ts)
                .await
                .map(|_| ()),
            // A revoked install has no card to keep in step.
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        match removed {
            Ok(()) => {
                if let Err(error) = sqlx::query(
                    "DELETE FROM slack_thread_list_rows WHERE install_id=$1 AND resource_id=$2",
                )
                .bind(install)
                .bind(thread)
                .execute(&state.pool)
                .await
                {
                    tracing::warn!(%error, %thread, "moved thread: list card row not cleared");
                }
            }
            Err(error) => {
                tracing::warn!(%error, %thread, %install, "moved thread: old list card not removed")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_move_links_the_thread_it_stays_in() {
        let thread = Uuid::nil();
        let AppError::ConflictWithRecovery { message, recovery } = refused(
            "https://hamster.example",
            thread,
            "work already started on it.",
        ) else {
            panic!("a refused move has a recovery");
        };
        assert!(
            message.ends_with("work already started on it."),
            "{message}"
        );
        assert!(
            recovery.contains(&format!(
                "[the thread in Hamster](https://hamster.example/threads/{thread})"
            )),
            "{recovery}"
        );
        assert!(!recovery.contains("Chief"), "{recovery}");
    }
}

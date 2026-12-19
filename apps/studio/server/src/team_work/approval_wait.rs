//! A member who may not approve asks Hamster to build: the plan is drafted as a proposed scope,
//! the thread opens with no work, and the plan waits on the thread for someone who may approve
//! it. What the person hears, what the thread shows, and who can approve.
use super::*;

/// The most approvers the reply names.
const NAMED: usize = 3;

/// Members who may approve on the thread's project, by name, at most [`NAMED`]; `more` when
/// there are others. A failed lookup names nobody, so the reply still says what to do.
pub(super) struct Approvers {
    pub(super) ids: Vec<Uuid>,
    pub(super) names: Vec<String>,
    pub(super) more: bool,
    /// The project, by name, linked to its access page, where approvers are chosen.
    pub(super) project: String,
}

pub(super) async fn approvers(state: &AppState, org: Uuid, project: Uuid) -> Approvers {
    let pool = &state.pool;
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id,u.name FROM users u JOIN memberships m ON m.user_id=u.id \
         WHERE m.org_id=$1 AND m.active AND u.active AND authz_member_valid($1,u.id) \
         AND authz_permission_valid($1,u.id,$2,'approve',false,ARRAY[]::uuid[]) \
         ORDER BY u.name,u.id LIMIT $3",
    )
    .bind(org)
    .bind(project)
    .bind(NAMED as i64 + 1)
    .fetch_all(pool)
    .await
    .inspect_err(|error| tracing::warn!(%error, %project, "approvers unreadable"))
    .unwrap_or_default();
    let more = rows.len() > NAMED;
    let (ids, names) = rows.into_iter().take(NAMED).unzip();
    let name: Option<String> =
        sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
            .bind(project)
            .bind(org)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    let access = crate::system_mcp::links::project_settings(
        state.config.origin(),
        project,
        crate::system_mcp::links::ProjectSettingsPage::Access,
    );
    let project = format!("[{}]({access})", name.as_deref().unwrap_or("this project"));
    Approvers {
        ids,
        names,
        more,
        project,
    }
}

/// " (Ana, Ben or another approver)": who can approve, or nothing when nobody is known.
fn who(names: &[String], more: bool) -> String {
    let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
    if names.is_empty() {
        return String::new();
    }
    if more {
        names.push("another approver");
    }
    let listed = match names.as_slice() {
        [one] => (*one).to_owned(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
        [] => unreachable!(),
    };
    format!(" ({listed})")
}

fn waiting(approvers: &Approvers) -> String {
    format!(
        "The plan is drafted, but the build has not started: it is waiting for someone who can approve plans in {}{} to accept it.",
        approvers.project,
        who(&approvers.names, approvers.more)
    )
}

/// What the person who asked hears: the plan waits for an approver, with a link to its thread.
pub(super) fn reply(approvers: &Approvers, thread_url: &str) -> String {
    format!(
        "{} [Review the plan]({thread_url}). When it is accepted, ask here again to start the build.",
        waiting(approvers)
    )
}

/// Why a new plan was drafted: the earlier one on the thread was rejected or retired. Ends in a
/// space, so the waiting reply follows it.
pub(super) fn replaced(why: &str, thread_url: &str) -> String {
    format!(
        "The earlier plan was {why}, so Hamster drafted a new one on [the thread]({thread_url}). "
    )
}

/// What the thread says, under the plan, so anyone who opens it sees why nothing runs.
pub(super) fn thread_note(approvers: &Approvers) -> String {
    format!(
        "{} When it is accepted, ask Hamster to start the build.",
        waiting(approvers)
    )
}

/// The scope drafted for this thread when it first waited for approval. A later hold of the
/// same thread (a newer message that did not say to build) keeps the reason but not the scope.
pub(super) async fn drafted_scope(pool: &sqlx::PgPool, thread: Uuid) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT (data->'delivery'->>'scopeId')::uuid FROM audit_events WHERE resource_id=$1 \
         AND action IN ('thread.origin','thread.delivery_hold') AND data->'delivery'->>'scopeId' IS NOT NULL \
         ORDER BY created_at DESC,id DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_optional(pool)
    .await?
    .flatten())
}

/// Whether the plan drafted for `thread` was rejected, retired or removed since, so nobody can
/// accept it any more.
pub(super) async fn plan_dropped(state: &AppState, thread: Uuid) -> AppResult<bool> {
    let Some(file) = drafted_scope(&state.pool, thread).await? else {
        return Ok(false);
    };
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&state.pool)
        .await?;
    let Some(project) = project else {
        return Ok(false);
    };
    use crate::knowledge_files::okf::Status;
    let status = crate::knowledge_files::request_scope::status(state, project, file).await?;
    Ok(!matches!(status, Some(Status::Accepted | Status::Proposed)))
}

/// Puts the drafted plan on the thread for its decision, naming who may approve, and says on
/// the thread that no build runs until then. Both apply once per thread and plan.
pub(super) async fn put_on_thread(
    state: &AppState,
    grant: &Grant,
    thread: Uuid,
    published: &crate::knowledge_files::request_scope::Published,
    approvers: &Approvers,
) -> AppResult<()> {
    crate::knowledge_files::acceptance::propose_drafted(
        state,
        grant,
        thread,
        published.file,
        published.revision,
        &approvers.ids,
    )
    .await?;
    let note = thread_note(approvers);
    let mut conn = state.pool.acquire().await?;
    crate::thread_conversation::record(
        &mut conn,
        crate::thread_conversation::Entry {
            org: grant.org_id,
            project: Some(grant.project_id),
            thread: Some(thread),
            actor: Some(grant.actor_id),
            kind: "comment",
            subject: None,
            addressed: approvers.ids.clone(),
            body: Some(&note),
            data: json!({}),
            operation: format!("approval-wait:{thread}:{}", published.file),
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://hamster.example/#thread=7";
    const ACCESS: &str = "https://hamster.example/#settings/projects/p/access";

    fn approvers(list: &[&str], more: bool) -> Approvers {
        Approvers {
            ids: Vec::new(),
            names: list.iter().map(|name| (*name).to_owned()).collect(),
            more,
            project: format!("[System]({ACCESS})"),
        }
    }

    #[test]
    fn reply_says_nothing_started_names_approvers_and_links_the_thread() {
        let text = reply(&approvers(&["Ana", "Ben"], false), URL);
        assert_eq!(
            text,
            "The plan is drafted, but the build has not started: it is waiting for someone who can approve plans in [System](https://hamster.example/#settings/projects/p/access) (Ana or Ben) to accept it. [Review the plan](https://hamster.example/#thread=7). When it is accepted, ask here again to start the build."
        );
        for word in [
            "Chief",
            "Studio",
            "underway",
            "working on",
            "started on",
            "approve on",
        ] {
            assert!(!text.contains(word), "{word} in {text}");
        }
    }

    #[test]
    fn reply_without_known_approvers_still_says_who_and_what_next() {
        let text = reply(&approvers(&[], false), URL);
        assert!(text.contains(&format!(
            "someone who can approve plans in [System]({ACCESS}) to accept it."
        )));
        assert!(text.contains(&format!("[Review the plan]({URL})")));
        assert!(text.contains("build has not started"));
    }

    #[test]
    fn many_approvers_are_capped_with_another_approver() {
        let names = |list: &[&str]| list.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            who(&names(&["Ana", "Ben", "Cy"]), true),
            " (Ana, Ben, Cy or another approver)"
        );
        assert_eq!(who(&names(&["Ana"]), false), " (Ana)");
    }

    #[test]
    fn thread_note_says_the_build_waits_and_has_no_self_link() {
        let text = thread_note(&approvers(&["Ana"], false));
        assert!(text.starts_with("The plan is drafted, but the build has not started"));
        assert!(text.contains("(Ana)"));
        assert!(text.contains(&format!("[System]({ACCESS})")));
        assert!(text.ends_with("ask Hamster to start the build."));
        assert!(!text.contains("Review the plan"));
    }
}

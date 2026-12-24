//! `threads.handoff`: Chief hands a thread to the member's own local agent, on the member's
//! word ("build it on my Mac", or the option they picked).
//!
//! It is the targeted local build the proposal acceptance (`knowledge_files::build`) and the
//! Slack prototype handoff already write: one server-worded comment by the member, addressed to
//! one receiver (`build::receiver`), which reaches that agent as the member's own words
//! (`yours: true`, `system_mcp::events::activity`). It authorizes nothing the member's own
//! comment would not: it starts no delivery, accepts no scope and merges nothing. When no local
//! agent listens, it records nothing and says how to connect one.
use super::Entry;
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
    knowledge_files::build,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// The `via` of a handoff entry.
pub(crate) const VIA: &str = "local_handoff";

/// How long the member's note may be.
const NOTE_MAX: usize = 2000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    thread_id: Uuid,
    operation_id: String,
    note: Option<String>,
}

/// The scope a thread's delivery was bound to, as `{id, title, path}`; `None` for a record
/// thread, whose brief is its scope.
async fn bound_scope(state: &AppState, thread: Uuid) -> AppResult<Option<Value>> {
    let scope: Option<Value> = sqlx::query_scalar(
        "SELECT scope_binding->'scope' FROM team_work WHERE thread_id=$1 AND scope_binding ? 'scope'",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    Ok(scope.filter(Value::is_object).map(|scope| {
        let id = scope["fileId"].as_str().or(scope["id"].as_str());
        json!({"id": id, "title": scope["title"], "path": scope["path"]})
    }))
}

/// The instruction the local agent receives. Only this text is an instruction; the member's
/// note is quoted after it as their words.
fn brief(scope: Option<&Value>, note: Option<&str>) -> String {
    let start = match scope
        .and_then(|s| s["title"].as_str())
        .filter(|t| !t.trim().is_empty())
    {
        Some(title) => format!("start from its accepted scope “{}”", title.trim()),
        None => "start from the thread's brief and guidance".to_owned(),
    };
    let mut text = format!(
        "Build this thread on my computer: join it from your checkout, {start}, verify the result and raise the change here."
    );
    if let Some(note) = note {
        text.push_str(&format!("\n\nMy note: {note}"));
    }
    text
}

fn not_connected(state: &AppState, thread: Uuid) -> Value {
    let origin = state.config.origin().trim_end_matches('/');
    json!({
        "handedOff": false,
        "threadId": thread,
        "reason": "no_local_agent",
        "message": "No local agent of yours is listening for this project, so nothing was sent.",
        "connect": format!("{origin}/#settings/agents"),
        "guidance": "Tell the member plainly that no local agent of theirs is connected, and give the one step: connect their local agent (Claude Code, Codex or their coordinator) with the agent kit and turn on its updates in Settings → Agents at the connect link, then ask again. Do not start a delivery in its place.",
    })
}

/// `threads.handoff`, Chief's native tool. The member must be the one speaking in their own
/// conversation with Chief (not a delivery thread's), and needs `comment` on the thread.
pub(crate) async fn native(
    state: &AppState,
    context: &ExecutionContext,
    args: &Value,
) -> AppResult<Value> {
    let input: Request = serde_json::from_value(args.clone()).map_err(|error| {
        AppError::Invalid(format!(
            "Provide threadId, operationId and an optional note: {error}."
        ))
    })?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty());
    if note.is_some_and(|note| note.chars().count() > NOTE_MAX) {
        return Err(AppError::Invalid(format!(
            "Keep the note to {NOTE_MAX} characters. Nothing was sent."
        )));
    }
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    let actor = context.actor_id;
    let org = context.organization_id;
    // The member's own word, in their own conversation: never a delivery's, never for someone
    // else in a shared conversation.
    if actor != context.initiating_actor_id
        || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM team_work WHERE conversation_id=$1)",
        )
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?
    {
        return Err(AppError::Forbidden);
    }
    let project: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread' AND ($3::uuid IS NULL OR project_id=$3)",
    )
    .bind(input.thread_id)
    .bind(org)
    .bind(context.project_id)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let Some(project) = project else {
        return Err(AppError::NotFound);
    };
    let thread = input.thread_id;
    let mut tx = state.pool.begin().await?;
    for right in ["read", "comment"] {
        state
            .authz
            .check_in_tx(&mut tx, actor, org, thread, right)
            .await?;
    }
    let Some(receiver) = build::receiver(&mut *tx, actor, org, project, Some(thread)).await? else {
        tx.rollback().await?;
        return Ok(not_connected(state, thread));
    };
    let scope = bound_scope(state, thread).await?;
    let body = brief(scope.as_ref(), note);
    let entry = super::record(
        &mut tx,
        Entry {
            org,
            project: Some(project),
            thread: Some(thread),
            actor: Some(actor),
            kind: "comment",
            subject: None,
            addressed: Vec::new(),
            body: Some(&body),
            data: json!({
                "via": VIA,
                "forAgent": true,
                "buildReceiver": receiver,
                "scopeId": scope.as_ref().and_then(|s| s["id"].as_str()),
            }),
            operation: format!("local-handoff:{actor}:{}", input.operation_id),
        },
    )
    .await?;
    tx.commit().await?;
    let delivery: Option<String> =
        sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?;
    let running = delivery
        .as_deref()
        .is_some_and(|state| !matches!(state, "failed" | "completed" | "stopped"));
    let origin = state.config.origin().trim_end_matches('/');
    Ok(json!({
        "handedOff": true,
        "threadId": thread,
        "entryId": entry,
        "scope": scope,
        "deliveryRunning": running,
        "studioUrl": format!("{origin}/threads/{thread}"),
        "guidance": if running {
            "Sent to the member's local agent as their own words. A delivery sandbox is still working this thread: stop it only if the member said so, or the two will build the same work."
        } else {
            "Sent to the member's local agent as their own words. It joins the thread from their checkout and posts progress there. Tell the member in one line, with the thread link."
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_brief_is_server_worded_and_quotes_the_note_after_it() {
        let scope = json!({"id": "s", "title": " Remove the Delivery model setting ", "path": "scopes/x.md"});
        let text = brief(Some(&scope), Some("Use my usual branch."));
        assert!(text.starts_with("Build this thread on my computer: join it from your checkout, start from its accepted scope “Remove the Delivery model setting”"));
        assert!(text.ends_with("\n\nMy note: Use my usual branch."));
        let bare = brief(None, None);
        assert!(bare.contains("start from the thread's brief and guidance"));
        assert!(!bare.contains("My note"));
    }
}

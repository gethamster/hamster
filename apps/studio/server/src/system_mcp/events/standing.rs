//! Where a thread stands now, as the `thread.updated` event a sweep would send for it.
use super::{
    observe::{ThreadKey, change_unsettled, show_sandbox_wait, thread_payload},
    scoped,
};
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
    integrations::external_agents,
    system_mcp::links,
    team_work::CHANGE_UNAVAILABLE,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// The `thread.updated` data that says where `thread` stands, read as `connection` reads it.
/// `None` when that connection can't read it, when nothing has happened on it to tell, or when it
/// finished and its change could not be read: that change may still wait for a review.
pub(crate) async fn thread_now(
    state: &AppState,
    connection: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Option<Value>> {
    let guard = agent_access::operation_guard(state, connection).await?;
    let status = read(state, connection, project, thread).await;
    guard.commit().await?;
    let mut status = match status {
        Ok(status) => status,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    if status[CHANGE_UNAVAILABLE] == true && status["state"] == "completed" {
        return Ok(None);
    }
    links::annotate("team.get", &mut status, state.config.origin(), project);
    show_sandbox_wait(&mut status);
    // The changes of a thread that spans several repositories have no single one: the one that
    // still waits for a review speaks for it, else the last.
    if status["sourceChange"].is_null()
        && let Some(changes) = status["sourceChanges"].as_array()
        && let Some(change) = changes
            .iter()
            .find(|change| change["state"] == "pending")
            .or(changes.last())
    {
        status["sourceChange"] = change.clone();
    }
    if change_unsettled(&status) {
        status["sourceChange"] = Value::Null;
    }
    // A wait in line for a sandbox is what the thread waits for, whatever it did before.
    let change = match status["sandboxQueue"] == true {
        true => Some("progress"),
        false => ThreadKey::of(&status).standing(),
    };
    let Some(change) = change else {
        return Ok(None);
    };
    let mut data = thread_payload(change, &status);
    data["studioUrl"] = json!(format!(
        "{}/threads/{thread}",
        state.config.public_origin.trim_end_matches('/')
    ));
    Ok(Some(data))
}

async fn read(state: &AppState, connection: Uuid, project: Uuid, thread: Uuid) -> AppResult<Value> {
    let grant = agent_access::active_grant(state, connection, project).await?;
    // The dispatcher holds every operation's future: kept off the caller's stack.
    Box::pin(external_agents::execute(
        &scoped(state, &grant),
        &grant,
        "team.get",
        &json!({ "threadId": thread }),
    ))
    .await
}

//! Close thread: every place in Slack that closes a thread opens this one form, which asks what
//! Studio's own form asks (`web/src/ThreadClosure.tsx`) and saves with the same close.
//! `workspace/lifecycle.rs` holds the rules; its refusals show in the form, so nothing typed is lost.
use super::*;
use crate::{chat::notice::review, workspace::lifecycle};

const REASON: &str = "hamster_close_reason";
const REPLACED_BY: &str = "hamster_close_replaced_by";
const NOTE: &str = "hamster_close_note";
/// The reasons and their words, as `ThreadClosure.tsx` lists them. The first is chosen at the start.
const REASONS: [(&str, &str); 3] = [
    ("finished", "Finished"),
    ("replaced", "Replaced by another thread"),
    ("dropped", "Dropped"),
];
/// Slack allows this many options in one group of a menu.
const GROUP: usize = 100;
const LOADING: &str = "Loading threads…";
const NOT_LISTED: &str =
    "The other threads could not be listed. Choose another reason, then this one again.";

/// Where the form was opened, so that place shows the thread closed.
#[derive(Serialize, Deserialize)]
pub(super) enum Place {
    Home,
    SidePanel,
    /// The delivery card's click, as `notice::review` reads it.
    Card(Value),
}

pub(super) fn handles(action: &str) -> bool {
    action == REASON
        || matches!(
            action,
            review::CLOSE | crate::chat::slack::FLEXPANE_THREAD_CLOSE_ACTION_ID
        )
}

/// Whether a click opens the form: a Close thread button, or that choice in a Home menu.
pub(super) fn opens(action: &str, raw: &Value) -> bool {
    (action != REASON && handles(action)) || home_choice(action, raw).is_some()
}

/// A reason chosen in the open form.
pub(super) fn chooses_reason(action: &str) -> bool {
    action == REASON
}

/// The thread of a Home menu's Close thread choice, `close:<thread>` or `close:t:<thread>`.
fn home_choice(action: &str, raw: &Value) -> Option<Uuid> {
    if !matches!(action, home::blocks::ROW | home::THREAD_ACTION) {
        return None;
    }
    let thread = word(&raw["actions"][0]["selected_option"]["value"])?.strip_prefix("close:")?;
    thread.strip_prefix("t:").unwrap_or(thread).parse().ok()
}

pub(super) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    action: &str,
    raw: &Value,
) -> AppResult<Value> {
    let (thread, place) = if action == review::CLOSE {
        let team = team_id(raw).ok_or(AppError::Forbidden)?;
        let (thread, click) = review::close_click(&state.pool, install, team, user, raw).await?;
        (thread, Place::Card(click))
    } else if let Some(thread) = home_choice(action, raw) {
        (thread, Place::Home)
    } else {
        let thread = id(&raw["actions"][0]["value"]).ok_or(AppError::Forbidden)?;
        (thread, Place::SidePanel)
    };
    let (org, project, title): (Uuid, Uuid, Option<String>) = sqlx::query_as(
        "SELECT r.org_id, r.project_id, COALESCE(w.title, r.data->>'title') \
         FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id \
         WHERE r.id=$1 AND r.kind='thread' AND r.project_id IS NOT NULL",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    if org != person.org {
        return Err(AppError::Forbidden);
    }
    let grant = grant(state, install.id, user, project, person.connection).await?;
    state
        .authz
        .check(grant.actor_id, org, thread, "read")
        .await?;
    if !worker::slack_member_proven(state, install, &grant).await? {
        return Ok(notice(NOT_PROVEN));
    }
    if !review::can_close_thread(state, grant.actor_id, org, project, thread).await? {
        return Ok(notice(lifecycle::NOT_ALLOWED));
    }
    let mut conn = state.pool.acquire().await?;
    let closed = lifecycle::closed_as(&mut conn, thread).await?;
    drop(conn);
    if closed.is_some() {
        return Ok(notice(
            "This thread is already closed. Reopen it first to close it for another reason.",
        ));
    }
    let title = title.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let options: Vec<Value> = REASONS
        .iter()
        .map(|(key, label)| option(label, key))
        .collect();
    let mut reason = input(
        "Why",
        json!({"type":"radio_buttons","action_id":REASON,"initial_option":options[0],"options":options}),
        false,
    );
    // Choosing Replaced adds the list of threads.
    reason["dispatch_action"] = json!(true);
    modal(
        Form {
            user: user.to_owned(),
            connection: grant.id,
            request: Request::CloseThread {
                project,
                thread,
                place,
            },
        },
        TITLE,
        SUBMIT_LABEL,
        vec![
            section(&format!("Thread · {}", cut(title.unwrap_or("Thread"), 180))),
            section(
                "Closed is the end of the thread. New related work then starts a new thread that follows from it.",
            ),
            reason,
            // Slack adds "(optional)" to the label.
            input(
                "Note",
                json!({"type":"plain_text_input","action_id":NOTE,"multiline":true,"max_length":500}),
                true,
            ),
        ],
    )
}

const TITLE: &str = "Close this thread";
const SUBMIT_LABEL: &str = "Close thread";
const NOT_PROVEN: &str =
    "Slack could not verify your workspace membership. Close this thread in Hamster.";

/// The list of threads belongs to Replaced only, as in Studio: a chosen reason adds or removes it.
/// Slack keeps what the other fields hold, because their IDs stay the same.
pub(super) async fn choose_reason(
    state: &AppState,
    install: &Install,
    user: &str,
    raw: &Value,
) -> AppResult<()> {
    let view = &raw["view"];
    let form: Form =
        serde_json::from_str(word(&view["private_metadata"]).ok_or(AppError::Forbidden)?)
            .map_err(|_| AppError::Forbidden)?;
    let Request::CloseThread {
        project, thread, ..
    } = form.request
    else {
        return Err(AppError::Forbidden);
    };
    if form.user != user {
        return Err(AppError::Forbidden);
    }
    let token = &install.token;
    let view_id = word(&view["id"]).ok_or(AppError::Forbidden)?;
    let hash = word(&view["hash"]);
    if raw["actions"][0]["selected_option"]["value"] != "replaced" {
        // Every choice updates the form, so a list still loading for an earlier one is refused.
        let updated =
            api::views_update_with_hash(token, view_id, hash, with_list(view, None)).await;
        if !matches!(updated, Ok(true)) {
            // The form changed since this click, so a list may show: no list is always safe.
            api::views_update(token, view_id, with_list(view, None)).await?;
        }
        return Ok(());
    }
    let loading = with_list(view, Some(message(LOADING)));
    let shown = match api::views_update_response(token, view_id, hash, loading).await {
        Ok(shown) => shown,
        Err(error) => {
            tracing::warn!(%error, "Slack close form did not show that threads load");
            None
        }
    };
    // Each update names the view it changes. Slack refuses it once a newer choice changed the form.
    let hash = shown
        .as_ref()
        .and_then(|answer| word(&answer["view"]["hash"]))
        .or(hash);
    let listed = async {
        let grant = grant(state, install.id, user, project, form.connection).await?;
        let list = with_list(view, Some(picker(state, &grant, thread).await?));
        api::views_update_with_hash(token, view_id, hash, list).await
    }
    .await;
    match listed {
        Ok(true) => return Ok(()),
        Ok(false) => tracing::warn!("Slack refused the thread list of a close form"),
        Err(error) => tracing::warn!(%error, "Slack close form could not list threads"),
    }
    let failed = with_list(view, Some(message(NOT_LISTED)));
    api::views_update_with_hash(token, view_id, hash, failed).await?;
    Ok(())
}

/// The open form with `list` under the reasons, in place of what was there.
fn with_list(view: &Value, list: Option<Value>) -> Value {
    let mut blocks = view["blocks"].as_array().cloned().unwrap_or_default();
    blocks.retain(|block| block["block_id"] != REPLACED_BY);
    let at = blocks
        .iter()
        .position(|block| block["block_id"] == REASON)
        .map_or(blocks.len(), |at| at + 1);
    blocks.splice(at..at, list);
    json!({"type":"modal","callback_id":FORM,"private_metadata":view["private_metadata"],
        "title":plain(TITLE),"submit":plain(SUBMIT_LABEL),"close":plain("Cancel"),"blocks":blocks})
}

fn message(text: &str) -> Value {
    let mut block = section(text);
    block["block_id"] = json!(REPLACED_BY);
    block
}

/// The project's other threads the member can read, newest first.
async fn picker(state: &AppState, grant: &Grant, thread: Uuid) -> AppResult<Value> {
    let threads =
        crate::workspace::thread_titles(state, grant.actor_id, grant.org_id, grant.project_id)
            .await?;
    let options: Vec<Value> = threads
        .iter()
        .filter(|(id, title)| *id != thread && !title.trim().is_empty())
        .map(|(id, title)| option(title.trim(), &id.to_string()))
        .collect();
    if options.is_empty() {
        return Ok(message("This project has no other thread to choose."));
    }
    let mut menu = json!({"type":"static_select","action_id":REPLACED_BY,"placeholder":plain("Choose the thread")});
    if options.len() <= GROUP {
        menu["options"] = json!(options);
    } else {
        menu["option_groups"] = options
            .chunks(GROUP)
            .enumerate()
            .map(|(n, group)| {
                let first = n * GROUP + 1;
                let last = n * GROUP + group.len();
                json!({"label":plain(&format!("Threads {first} to {last}")),"options":group})
            })
            .collect();
    }
    Ok(input("The thread that replaces it", menu, false))
}

/// The payload of the close, as Studio sends it, or the field to correct.
fn payload(values: &Value) -> Result<Value, (&'static str, String)> {
    let reason =
        selection(values, REASON).ok_or((REASON, "Choose why the thread closes.".into()))?;
    let mut payload = json!({"reason":reason,"note":word(&values[NOTE][NOTE]["value"])});
    if reason == "replaced" {
        let Some(other) = selection(values, REPLACED_BY) else {
            return Err(if values.get(REPLACED_BY).is_some() {
                (
                    REPLACED_BY,
                    "Choose the thread that replaces this one.".into(),
                )
            } else {
                // The form shows no list yet.
                (
                    REASON,
                    "No replacing thread is chosen. Choose another reason, then this one again to see the threads."
                        .into(),
                )
            });
        };
        payload["replacedBy"] = json!(other);
    }
    Ok(payload)
}

/// Which field a refusal belongs to, and what it says.
fn refusal(error: AppError, replaced: bool) -> (&'static str, String) {
    match error {
        AppError::Invalid(reason) if replaced => (REPLACED_BY, reason),
        AppError::Invalid(reason)
        | AppError::Conflict(reason)
        | AppError::ForbiddenBecause(reason) => (REASON, reason),
        AppError::Unauthorized => (REASON, LINK.into()),
        AppError::Forbidden | AppError::NotFound => (REASON, lifecycle::NOT_ALLOWED.into()),
        error => {
            tracing::warn!(%error, "Slack close form not saved");
            (
                REASON,
                "Hamster couldn't close this thread. Try again in a moment.".into(),
            )
        }
    }
}

/// Closes the thread as `workspace::execute_command` does, without its answer: that is the whole
/// thread page, which reads the Source host and can outlast the 3 seconds Slack waits. Nothing
/// fails after the commit, so an error means the thread was not closed here.
async fn save(
    state: &AppState,
    grant: &Grant,
    thread: Uuid,
    operation: &str,
    payload: &Value,
) -> AppResult<()> {
    let (org, actor) = (grant.org_id, grant.actor_id);
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, thread, "comment")
        .await?;
    // This also locks the thread, so of two people closing it at once the first close stands.
    sqlx::query("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    lifecycle::close_in_tx(state, &mut tx, org, actor, thread, operation, payload).await?;
    let data = json!({"operationId": operation});
    crate::workspace::audit(&mut tx, org, actor, thread, "close", data).await?;
    tx.commit().await?;
    Ok(())
}

/// Saves a submitted form while Slack waits, so a refusal shows in it. None for any other form.
pub(super) async fn submit_view(
    state: &AppState,
    install: Uuid,
    user: &str,
    team: &str,
    raw: &Value,
) -> AppResult<Option<Response>> {
    let view = &raw["view"];
    let Some(Form {
        user: opened_by,
        connection,
        request:
            Request::CloseThread {
                project,
                thread,
                place,
            },
    }) = word(&view["private_metadata"]).and_then(|form| serde_json::from_str(form).ok())
    else {
        return Ok(None);
    };
    if opened_by != user {
        return Ok(Some(StatusCode::UNAUTHORIZED.into_response()));
    }
    let operation = format!(
        "slack-close-{}",
        word(&view["id"]).ok_or(AppError::Forbidden)?
    );
    let errors = |(key, reason): (&str, String)| {
        Json(json!({"response_action":"errors","errors":{(key):reason}})).into_response()
    };
    let payload = match payload(&view["state"]["values"]) {
        Ok(payload) => payload,
        Err(error) => return Ok(Some(errors(error))),
    };
    let Some(install) = crate::chat::install(state, install).await? else {
        return Ok(Some(StatusCode::UNAUTHORIZED.into_response()));
    };
    let replaced = payload["reason"] == "replaced";
    let (state, user, team) = (state.clone(), user.to_owned(), team.to_owned());
    let trigger = word(&raw["trigger_id"]).map(str::to_owned);
    // Its own task: Slack can drop the request, and the place still has to show the thread closed.
    let saved = tokio::spawn(async move {
        let grant = grant(&state, install.id, &user, project, connection).await?;
        if !worker::slack_member_proven(&state, &install, &grant).await? {
            return Err(AppError::ForbiddenBecause(NOT_PROVEN.into()));
        }
        save(&state, &grant, thread, &operation, &payload).await?;
        // The thread is closed. The clicked place redraws now, the other cards from the mark.
        tokio::spawn(async move {
            crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
            match place {
                Place::Home => {}
                Place::SidePanel => {
                    if let Some(trigger) = trigger {
                        crate::chat::unfurl::show_flexpane_thread(
                            &state, &install, &grant, &trigger, thread,
                        )
                        .await;
                    }
                }
                Place::Card(click) => review::show_closed(&state, &install, &team, click).await,
            }
            home_changed(&state, connection).await;
        });
        Ok(())
    })
    .await
    .unwrap_or_else(|error| Err(AppError::Unavailable(error.to_string())));
    Ok(Some(match saved {
        Ok(()) => Json(json!({"response_action":"clear"})).into_response(),
        Err(error) => errors(refusal(error, replaced)),
    }))
}

#[cfg(test)]
mod tests;

//! Close thread: every place in Slack that closes a thread opens this one form, which asks what
//! Studio's own form asks (`web/src/ThreadClosure.tsx`) and saves through the same command.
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
    let mut blocks = view["blocks"].as_array().cloned().unwrap_or_default();
    let before = blocks.len();
    blocks.retain(|block| block["block_id"] != REPLACED_BY);
    let chosen = &raw["actions"][0]["selected_option"];
    if chosen["value"] == "replaced" {
        let grant = grant(state, install.id, user, project, form.connection).await?;
        let picker = match picker(state, &grant, thread).await {
            Ok(picker) => picker,
            Err(error) => {
                tracing::warn!(%error, "Slack close form could not list threads");
                message(NOT_LISTED)
            }
        };
        let at = blocks
            .iter()
            .position(|block| block["block_id"] == REASON)
            .map_or(blocks.len(), |at| at + 1);
        blocks.insert(at, picker);
    } else if blocks.len() == before {
        return Ok(());
    }
    let next = json!({"type":"modal","callback_id":FORM,"private_metadata":view["private_metadata"],
        "title":plain(TITLE),"submit":plain(SUBMIT_LABEL),"close":plain("Cancel"),"blocks":blocks});
    // An older answer must not replace a newer one, so the update names the view it changes.
    api::views_update_with_hash(
        &install.token,
        word(&view["id"]).ok_or(AppError::Forbidden)?,
        word(&view["hash"]),
        next,
    )
    .await?;
    Ok(())
}

fn message(text: &str) -> Value {
    let mut block = section(text);
    block["block_id"] = json!(REPLACED_BY);
    block
}

/// The project's other threads the member can read, newest first.
async fn picker(state: &AppState, grant: &Grant, thread: Uuid) -> AppResult<Value> {
    let (threads, _) = crate::workspace::list_thread_page(
        state,
        grant.actor_id,
        Some(grant.org_id),
        Some(grant.project_id),
        None,
        crate::workspace::MAX_PAGE,
    )
    .await?;
    let own = thread.to_string();
    let options: Vec<Value> = threads
        .iter()
        .filter_map(|other| Some((word(&other["id"])?, word(&other["title"])?)))
        .filter(|(id, _)| *id != own)
        .map(|(id, title)| option(title, id))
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

/// The command's payload, as Studio sends it, or the field to correct.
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
    let view_id = word(&view["id"]).ok_or(AppError::Forbidden)?;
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
    let saved = async {
        let grant = grant(state, install.id, user, project, connection).await?;
        if !worker::slack_member_proven(state, &install, &grant).await? {
            return Err(AppError::ForbiddenBecause(NOT_PROVEN.into()));
        }
        crate::workspace::execute_command(
            state,
            grant.actor_id,
            thread,
            crate::workspace::Command {
                operation_id: format!("slack-close-{view_id}"),
                expected_version: None,
                action: "close".into(),
                payload,
            },
        )
        .await?;
        Ok(grant)
    }
    .await;
    let grant = match saved {
        Ok(grant) => grant,
        Err(error) => return Ok(Some(errors(refusal(error, replaced)))),
    };
    // The thread is closed. Its own events redraw the other cards; the clicked place redraws now.
    let (state, team) = (state.clone(), team.to_owned());
    let trigger = word(&raw["trigger_id"]).map(str::to_owned);
    tokio::spawn(async move {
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
    Ok(Some(
        Json(json!({"response_action":"clear"})).into_response(),
    ))
}

#[cfg(test)]
mod tests;

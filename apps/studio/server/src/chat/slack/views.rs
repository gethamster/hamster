//! Private Slack surfaces. Only a signed interaction can open a view. Trigger IDs
//! are exchanged immediately, never stored or left waiting behind a Chief turn.
mod close;
mod decision;
mod flexpane;
mod home;
mod mention;
pub(crate) mod prototype_handoff;
pub(in crate::chat) mod question;
pub(in crate::chat) mod share;
mod shortcut;
pub(crate) mod telemetry_setup;

use super::{api, cut};
use crate::{
    AppState,
    agent_access::Grant,
    chat::{Install, project_routing, worker},
    error::{AppError, AppResult},
    system_mcp::events::updates,
};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
pub(super) use home::inbox::from_table;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const GLOBAL: &str = "hamster_start";
pub(crate) const MESSAGE: &str = "hamster_message";
pub(crate) const CARD: &str = "hamster_review_card";
pub(crate) const MENTION_REPLY: &str = "hamster_mention_reply";
pub(crate) const INTERACTION: &str = "slack_view";
pub(crate) const SUBMIT: &str = "slack_view_submit";
pub(crate) const DECIDE: &str = "slack_view_decide";
const REVIEW: &str = "hamster_review";
const FORM: &str = "hamster_submit";
const LINK: &str = "Link your account first. Send /hamster updates in a direct message to Hamster.";
const RETRY: &str = "Hamster couldn't load your work. Open Home and try again.";
/// A form that takes longer than this to load says so instead of staying on the placeholder.
const LOAD_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
/// The longest wait before trying a Slack form again, even when Slack asks for more.
const WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// The `(channel, thread_ts)` a clicked message belongs to: its thread, or itself as the root.
fn clicked_thread(raw: &Value) -> Option<(String, String)> {
    let channel = word(&raw["channel"]["id"])?;
    let ts = word(&raw["message"]["thread_ts"]).or_else(|| word(&raw["message"]["ts"]))?;
    Some((channel.to_owned(), ts.to_owned()))
}

fn plain(text: &str) -> Value {
    json!({"type":"plain_text","text":system_secret_redact::redact_secrets(text)})
}

fn section(text: &str) -> Value {
    json!({"type":"section","text":plain(&cut(text, 2900))})
}

pub(super) fn button(label: &str, action: &str, value: &str) -> Value {
    json!({"type":"button","action_id":action,"text":plain(label),"value":value})
}

fn option(label: &str, value: &str) -> Value {
    json!({"text":plain(&cut(label,75)),"value":value})
}

fn select(id: &str, options: Vec<Value>, selected: Option<&str>) -> Value {
    let mut menu = json!({"type":"static_select","action_id":id,"options":options});
    if let Some(initial) = selected.and_then(|v| options.iter().find(|o| o["value"] == v)) {
        menu["initial_option"] = initial.clone();
    }
    menu
}

fn input(label: &str, element: Value, optional: bool) -> Value {
    json!({"type":"input","block_id":element["action_id"],"label":plain(label),
        "optional":optional,"element":element})
}

fn word(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn id(value: &Value) -> Option<Uuid> {
    word(value)?.parse().ok()
}

fn notice(message: &str) -> Value {
    json!({"type":"modal","title":plain("Hamster"),"close":plain("Close"),"blocks":[section(message)]})
}

#[derive(Serialize, Deserialize)]
struct Form {
    user: String,
    connection: Uuid,
    request: Request,
}

#[derive(Serialize, Deserialize)]
enum Request {
    Answer(question::Target),
    Start {
        source: Option<shortcut::Quote>,
    },
    Decide {
        project: Uuid,
        document: Uuid,
        revision: Uuid,
        cloud: Option<Uuid>,
        local: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<(String, String)>,
    },
    SharePrototype {
        project: Uuid,
        media: Uuid,
        title: String,
    },
    SendPrototypeLocal {
        project: Uuid,
        media: Uuid,
        title: String,
        /// The `(channel, thread_ts)` of the message whose button was clicked.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<(String, String)>,
        /// Whether the modal offered a cloud sandbox build. A modal opened before it existed
        /// offered only the local agent.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cloud: bool,
        /// Whether the modal offered the member's local agent.
        #[serde(default = "offered", skip_serializing_if = "Clone::clone")]
        local: bool,
    },
    ThreadComment {
        project: Uuid,
        thread: Uuid,
    },
    MentionReply {
        project: Uuid,
        prompt: Uuid,
    },
    /// A reply to a teammate message from Home, or none to mark it seen.
    MessageReply {
        project: Uuid,
        message: Uuid,
    },
    /// Approve & merge, or Request changes, confirmed from Home at the head it showed.
    ReviewChange {
        project: Uuid,
        change: String,
        head: String,
        /// The base commit the change had when the form opened, which GitHub approvals need.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base: Option<String>,
        approve: bool,
        /// The `(channel, thread_ts)` of the table it was opened from, where the reply goes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<(String, String)>,
    },
    CloseIncident {
        project: Uuid,
        incident: Uuid,
    },
    CloseThread {
        project: Uuid,
        thread: Uuid,
        place: close::Place,
    },
    /// Set it up under a telemetry answer: add an application as this member.
    TelemetrySetUp {
        project: Uuid,
        /// The `(channel, thread_ts)` of the card, where the reply goes.
        source: Option<(String, String)>,
        /// The card's own `ts`. A form opened before forms carried it has none, and its card
        /// stays as it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<String>,
        /// The card offered another application, so a failure shows that offer again.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        another: bool,
    },
}

fn offered() -> bool {
    true
}

fn modal(form: Form, title: &str, submit: &str, blocks: Vec<Value>) -> AppResult<Value> {
    let metadata = serde_json::to_string(&form).map_err(anyhow::Error::from)?;
    if metadata.chars().count() > 3000 {
        return Ok(notice(
            "This message is too long. Use Ask Hamster and include the relevant part.",
        ));
    }
    Ok(
        json!({"type":"modal","callback_id":FORM,"private_metadata":metadata,
        "title":plain(title),"submit":plain(submit),"close":plain("Cancel"),"blocks":blocks}),
    )
}

pub(super) fn handles(key: &str) -> bool {
    question::index(key).is_some()
        || matches!(
            key,
            CARD | REVIEW
                | GLOBAL
                | MENTION_REPLY
                | question::TYPE
                | super::FLEXPANE_THREAD_COMMENT_ACTION_ID
                | super::FLEXPANE_INCIDENT_CLOSE_ACTION_ID
        )
        || close::handles(key)
        || share::handles(key)
        || prototype_handoff::handles(key)
        || telemetry_setup::handles(key)
        || home::handles(key)
}

fn team_id(raw: &Value) -> Option<&str> {
    let top = word(&raw["team"]["id"]);
    let user_team = word(&raw["user"]["team_id"]);
    if let (Some(a), Some(b)) = (top, user_team)
        && a != b
    {
        return None;
    }
    top.or(user_team)
}

/// Slack sends shortcuts, views and buttons to one URL. Other actions continue
/// through the existing channel-bound click parser.
pub(super) fn interaction(raw: Value) -> Option<(String, Value)> {
    let action = match word(&raw["type"])? {
        "message_action" if raw["callback_id"] == MESSAGE => MESSAGE,
        "shortcut" if raw["callback_id"] == GLOBAL => GLOBAL,
        "view_submission" if raw["view"]["callback_id"] == FORM => FORM,
        "block_actions" => word(&raw["actions"][0]["action_id"]).filter(|key| handles(key))?,
        _ => return None,
    };
    let team = team_id(&raw)?;
    Some((
        INTERACTION.to_owned(),
        json!({"kind":INTERACTION,"action":action,"team":team,"user":word(&raw["user"]["id"])?,
        "raw":raw}),
    ))
}

pub(crate) async fn receive(
    state: &AppState,
    install: Uuid,
    workspace: &str,
    event: Value,
) -> AppResult<Response> {
    if event["team"] != workspace {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let user = word(&event["user"]).ok_or(AppError::Forbidden)?;
    if event["action"] == FORM {
        let raw = &event["raw"];
        if let Some(answer) = close::submit_view(state, install, user, workspace, raw).await? {
            return Ok(answer);
        }
        return enqueue(state, install, user, &raw["view"]).await;
    }
    if let Some(i) = word(&event["action"]).and_then(question::index) {
        let raw = &event["raw"];
        let clicked = word(&raw["actions"][0]["action_ts"]).ok_or(AppError::Forbidden)?;
        let target = question::Target::from_click(raw)?;
        let person = match member(state, install, user, workspace).await {
            Ok(person) => person,
            Err(AppError::Unauthorized) => {
                let mut link = event;
                link["action"] = json!(question::TYPE);
                dispatch(state, install, link);
                return Ok(StatusCode::OK.into_response());
            }
            Err(e) => return Err(e),
        };
        let form = Form {
            user: user.to_owned(),
            connection: person.connection,
            request: Request::Answer(target),
        };
        queue(
            state,
            install,
            &format!("choice:{clicked}:{user}"),
            form,
            json!({"index":i}),
        )
        .await?;
        return Ok(StatusCode::OK.into_response());
    }
    dispatch(state, install, event);
    Ok(StatusCode::OK.into_response())
}

/// Something the member behind `connection` follows changed: redraw the Slack Home they
/// last opened, if any.
pub(crate) async fn home_changed(state: &AppState, connection: Uuid) {
    home::refresh::changed(state, connection).await;
}

pub(crate) fn opened(state: &AppState, install: Uuid, event: &Value) {
    if event["event"]["tab"] == "home"
        && let (Some(team), Some(user)) = (word(&event["team_id"]), word(&event["event"]["user"]))
    {
        dispatch(
            state,
            install,
            json!({"team":team,"user":user,"action":home::OVERVIEW,
                "raw":{"view":{"hash":event["event"]["view"]["hash"],
                               "private_metadata":event["event"]["view"]["private_metadata"]}}}),
        );
    }
}

fn dispatch(state: &AppState, install_id: Uuid, event: Value) {
    let state = state.clone();
    tokio::spawn(async move {
        if let Err(error) = show(&state, install_id, &event).await {
            tracing::warn!(%install_id,%error,"Slack view was not displayed");
        }
    });
}

async fn show(state: &AppState, install_id: Uuid, event: &Value) -> AppResult<()> {
    let started = std::time::Instant::now();
    let Some(install) = crate::chat::install(state, install_id).await? else {
        return Ok(());
    };
    let user = word(&event["user"]).ok_or(AppError::Forbidden)?;
    let raw = &event["raw"];
    let action = word(&event["action"]).ok_or(AppError::Forbidden)?;
    if share::is_revoke_action(action) {
        share::revoke(state, &install, user, raw).await?;
        tracing::info!(
            action,
            elapsed_ms = started.elapsed().as_millis(),
            "Slack prototype share revoked"
        );
        return Ok(());
    }
    if telemetry_setup::acts_inline(action) {
        return telemetry_setup::act(state, &install, user, action, raw).await;
    }
    if close::chooses_reason(action) {
        return close::choose_reason(state, &install, user, raw).await;
    }
    if action == telemetry_setup::ENVIRONMENT {
        return telemetry_setup::environment_changed(state, &install, user, raw).await;
    }
    if !matches!(
        action,
        GLOBAL
            | MESSAGE
            | telemetry_setup::SET_UP
            | CARD
            | REVIEW
            | MENTION_REPLY
            | home::REVIEW
            | question::TYPE
            | super::FLEXPANE_THREAD_COMMENT_ACTION_ID
            | super::FLEXPANE_INCIDENT_CLOSE_ACTION_ID
    ) && !share::is_share_action(action)
        && !prototype_handoff::is_send_local_action(action)
        && !home::inbox::opens_form(action, raw)
        && !close::opens(action, raw)
    {
        home::publish(state, &install, user, event).await?;
        tracing::info!(
            action,
            elapsed_ms = started.elapsed().as_millis(),
            "Slack Home published"
        );
        return Ok(());
    }
    let trigger = word(&raw["trigger_id"]).ok_or(AppError::Forbidden)?;
    let render = |result| match result {
        Ok(view) => view,
        Err(AppError::Unauthorized) => notice(LINK),
        Err(AppError::NotFound) if action == question::TYPE => notice(question::CLOSED),
        Err(AppError::Forbidden | AppError::NotFound) => {
            notice("You can't open this item. Check your access in Hamster.")
        }
        Err(error) => {
            tracing::warn!(%error,"Slack form unavailable");
            notice(RETRY)
        }
    };
    // A fast views.update can reach the Slack client before it mounts the
    // placeholder. Open a ready form in one request when the reads are local.
    // A message needs Slack channel checks, so exchange its trigger immediately.
    let pending = load(state, &install, user, action, raw);
    tokio::pin!(pending);
    let ready = if action == MESSAGE {
        None
    } else {
        tokio::time::timeout(std::time::Duration::from_millis(120), &mut pending)
            .await
            .ok()
    };
    let deferred = ready.is_none();
    let initial = ready
        .map(render)
        .unwrap_or_else(|| notice("Checking your access…"));
    let Some(opened) = api::views_open_response(&install.token, trigger, initial).await? else {
        return Ok(());
    };
    tracing::info!(
        action,
        elapsed_ms = started.elapsed().as_millis(),
        "Slack form opened"
    );
    if deferred {
        let loaded = tokio::time::timeout(LOAD_LIMIT, pending).await;
        let view = render(loaded.unwrap_or_else(|_| {
            Err(AppError::Unavailable(
                "The form took too long to load.".into(),
            ))
        }));
        if let Some(view_id) = opened["view"]["id"].as_str().filter(|s| !s.is_empty()) {
            let hash = opened["view"]["hash"].as_str().filter(|s| !s.is_empty());
            let origin = state.config.origin();
            if !replace_placeholder(&install.token, view_id, hash, view, origin).await {
                tracing::warn!(
                    action,
                    elapsed_ms = started.elapsed().as_millis(),
                    "Slack form not shown"
                );
                return Ok(());
            }
        }
    }
    tracing::info!(
        action,
        elapsed_ms = started.elapsed().as_millis(),
        "Slack form ready"
    );
    Ok(())
}

struct Member {
    actor: Uuid,
    org: Uuid,
    connection: Uuid,
    project: Uuid,
    /// The member's own direct-message project (`/hamster project` or Home), if they chose one.
    dm_project: Option<Uuid>,
}

async fn member(state: &AppState, install: Uuid, user: &str, team: &str) -> AppResult<Member> {
    let (actor,org,connection,project,dm_project) = sqlx::query_as(
        "SELECT l.actor_id,c.org_id,c.id,c.project_id,l.dm_project_id FROM chat_links l
         JOIN chat_installs i ON i.id=l.install_id AND i.revoked_at IS NULL AND i.workspace_id=$3
         JOIN agent_connections c ON c.id=l.connection_id AND c.actor_id=l.actor_id AND c.org_id=i.org_id
         WHERE i.id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL
           AND c.revoked_at IS NULL AND c.expires_at>now()")
        .bind(install).bind(user).bind(team).fetch_optional(&state.pool).await?.ok_or(AppError::Unauthorized)?;
    Ok(Member {
        actor,
        org,
        connection,
        project,
        dm_project,
    })
}

async fn grant(
    state: &AppState,
    install: Uuid,
    user: &str,
    project: Uuid,
    connection: Uuid,
) -> AppResult<Grant> {
    match worker::flexpane_grant_for_project(state, install, user, project).await? {
        worker::FlexpaneGrant::Granted(g) if g.id == connection => Ok(g),
        _ => Err(AppError::Forbidden),
    }
}

/// Puts the loaded form in place of the placeholder and returns whether a view replaced it.
/// Slack refuses a just-uploaded evidence image until it has processed the file, and a call can
/// fail in transit, so this waits (as long as Slack asks, up to [`WAIT_LIMIT`]) and tries again,
/// then leaves out the images. If that fails too, the modal says so and links to Hamster.
async fn replace_placeholder(
    token: &str,
    view_id: &str,
    hash: Option<&str>,
    view: Value,
    origin: &str,
) -> bool {
    let failed = not_shown(origin, &view);
    let plain = home::without_images(view.clone());
    let mut wait = std::time::Duration::ZERO;
    for (attempt, body) in [&view, &view, &view, &view, &plain, &failed]
        .into_iter()
        .enumerate()
    {
        tokio::time::sleep(wait).await;
        wait = match api::views_update_with_hash(token, view_id, hash, body.clone()).await {
            Ok(true) => return true,
            Ok(false) if attempt < 3 => std::time::Duration::from_millis(1500),
            Ok(false) => std::time::Duration::ZERO,
            Err(error) => {
                tracing::warn!(%error, attempt, "Slack form update failed");
                std::time::Duration::from_secs(api::retry_secs(&error, 2).unsigned_abs())
                    .min(WAIT_LIMIT)
            }
        };
    }
    false
}

/// What the modal says when the loaded `view` could not be shown: a link to the item the view
/// links to, or to Hamster when it has none.
fn not_shown(origin: &str, view: &Value) -> Value {
    let text = view.to_string();
    let origin = origin.trim_end_matches('/');
    // A form's own "Open in Hamster" button comes last; other forms name their item first.
    let button = format!("\"url\":\"{origin}/");
    let link = format!("<{origin}/");
    let url = text
        .rfind(&button)
        .map(|at| at + button.len())
        .or_else(|| text.find(&link).map(|at| at + link.len()))
        .and_then(|at| text[at..].split(['"', '|', '>']).next())
        .map_or_else(|| origin.to_owned(), |path| format!("{origin}/{path}"));
    let mut view = notice("Hamster couldn't show this here. Open it in Hamster instead.");
    view["blocks"][0]["accessory"] = json!({"type":"button","action_id":home::blocks::OPEN,
        "text":plain("Open in Hamster"),"url":url});
    view
}

#[cfg(test)]
pub(in crate::chat) async fn load_incident_close_fixture(
    state: &AppState,
    install: &Install,
    user: &str,
    raw: &Value,
) -> AppResult<Value> {
    load(
        state,
        install,
        user,
        super::FLEXPANE_INCIDENT_CLOSE_ACTION_ID,
        raw,
    )
    .await
}

async fn load(
    state: &AppState,
    install: &Install,
    user: &str,
    action: &str,
    raw: &Value,
) -> AppResult<Value> {
    let person = member(
        state,
        install.id,
        user,
        team_id(raw).ok_or(AppError::Forbidden)?,
    )
    .await?;
    if raw["view"]["type"] == "home" {
        let previous = word(&raw["view"]["private_metadata"])
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_default();
        if id(&previous["connection"]) != Some(person.connection) {
            return Err(AppError::Unauthorized);
        }
    }
    if close::opens(action, raw) {
        close::form(state, install, user, &person, action, raw).await
    } else if share::is_share_action(action) {
        share::form(state, install, user, &person, raw).await
    } else if prototype_handoff::is_send_local_action(action) {
        prototype_handoff::form(state, install, user, &person, raw).await
    } else if action == question::TYPE {
        question::Target::from_click(raw)?
            .form(state, install, user, person.connection)
            .await
    } else if action == MENTION_REPLY {
        mention::form(state, install, user, &person, raw).await
    } else if action == super::FLEXPANE_THREAD_COMMENT_ACTION_ID {
        flexpane::comment_form(state, install, user, &person, raw).await
    } else if action == super::FLEXPANE_INCIDENT_CLOSE_ACTION_ID {
        flexpane::close_incident_form(state, install, user, &person, raw).await
    } else if action == telemetry_setup::SET_UP {
        telemetry_setup::form(state, install, user, &person, raw).await
    } else if matches!(action, GLOBAL | MESSAGE) {
        shortcut::form(state, install, user, &person, raw).await
    } else if home::inbox::opens_form(action, raw) {
        home::inbox::form(state, install, user, &person, raw).await
    } else if action == home::REVIEW {
        home::review::form(state, install, user, &person, raw).await
    } else {
        decision::form(state, install, user, &person, action, raw).await
    }
}

/// Whether the member keeps Slack's Chat tab for their own conversations: Home shows what their
/// form did, so a line that only confirms it is not sent as a direct message.
async fn home_only(state: &AppState, org: Uuid, actor: Uuid) -> AppResult<bool> {
    Ok(updates::effective_slack(&state.pool, org, actor).await? == "none")
}

/// Saves what a submitted form did, so a retry never runs it again, then tells the member in a
/// direct message. `done` is a plain success: on Home only it is saved and not sent. A failure
/// is always sent, because the form has closed by then.
async fn receipt(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    message: &str,
    done: bool,
) -> AppResult<()> {
    let quiet = done && home_only(state, grant.org_id, grant.actor_id).await?;
    sqlx::query(
        "UPDATE chat_events SET envelope=envelope||jsonb_build_object('receipt',$3::text,'receiptQuiet',$4::boolean) \
         WHERE install_id=$1 AND event_id=$2",
    )
    .bind(install.id)
    .bind(event_id)
    .bind(message)
    .bind(quiet)
    .execute(&state.pool)
    .await?;
    if !quiet {
        super::post_direct(&install.token, user, message).await?;
    }
    Ok(())
}

fn selection<'a>(values: &'a Value, key: &str) -> Option<&'a str> {
    word(&values[key][key]["selected_option"]["value"])
}

/// The response goes straight to Slack for inline errors. Only the submitted
/// fields and binding enter the queue, never a trigger, token or response URL.
async fn enqueue(state: &AppState, install: Uuid, user: &str, view: &Value) -> AppResult<Response> {
    let form: Form =
        serde_json::from_str(word(&view["private_metadata"]).ok_or(AppError::Forbidden)?)
            .map_err(|_| AppError::Forbidden)?;
    if form.user != user {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let view_id = word(&view["id"]).ok_or(AppError::Forbidden)?;
    let values = &view["state"]["values"];
    if let Request::SharePrototype {
        project,
        media,
        title,
    } = form.request
    {
        return share::submit_view(
            state,
            install,
            user,
            form.connection,
            project,
            media,
            &title,
            values,
        )
        .await;
    }
    if let Request::SendPrototypeLocal {
        project,
        media,
        title,
        source,
        cloud,
        local,
    } = &form.request
    {
        let errors = |(key, reason): (&str, &str)| {
            Ok(Json(json!({"response_action":"errors","errors":{(key):reason}})).into_response())
        };
        let Some(destination) = prototype_handoff::destination(values, *cloud, *local) else {
            return errors(("destination", "Choose where to build this prototype."));
        };
        if destination == prototype_handoff::Destination::Cloud {
            // Starting a delivery takes longer than Slack's 3-second limit: the worker starts
            // it and replies in Slack, so the modal closes at once.
            let note = match prototype_handoff::note(values) {
                Ok(note) => note,
                Err(error) => return errors(error),
            };
            queue(
                state,
                install,
                &format!("view:{view_id}"),
                form,
                json!({"destination":"cloud","note":note}),
            )
            .await?;
            return Ok(Json(json!({"response_action":"clear"})).into_response());
        }
        let (project, media, title, source) = (*project, *media, title.clone(), source.clone());
        return prototype_handoff::submit_view(
            state,
            install,
            user,
            form.connection,
            view_id,
            project,
            media,
            &title,
            source,
            values,
        )
        .await;
    }
    let fields = match &form.request {
        Request::Answer(target) => {
            target
                .validate(state, install, user, form.connection, values)
                .await?
        }
        Request::Start { source } => shortcut::fields(values, source.is_some()),
        Request::Decide { cloud, local, .. } => decision::fields(values, *cloud, *local),
        // `receive` saved a close already: its form answers while Slack waits.
        Request::CloseThread { .. } => return Err(AppError::Forbidden),
        Request::SharePrototype { .. } | Request::SendPrototypeLocal { .. } => unreachable!(),
        Request::ThreadComment { .. } | Request::MentionReply { .. } => {
            flexpane::comment_fields(values)
        }
        Request::CloseIncident { .. } => flexpane::close_incident_fields(values),
        Request::TelemetrySetUp { .. } => telemetry_setup::fields(values),
        Request::MessageReply { .. } => home::inbox::fields(values),
        Request::ReviewChange { .. } => Ok(json!({})),
    };
    let fields = match fields {
        Ok(fields) => fields,
        Err((key, reason)) => {
            return Ok(
                Json(json!({"response_action":"errors","errors":{(key):reason}})).into_response(),
            );
        }
    };
    queue(state, install, &format!("view:{view_id}"), form, fields).await?;
    Ok(Json(json!({"response_action":"clear"})).into_response())
}

async fn queue(
    state: &AppState,
    install: Uuid,
    key: &str,
    form: Form,
    fields: Value,
) -> AppResult<()> {
    let decision = !matches!(form.request, Request::Start { .. });
    let kind = if decision { DECIDE } else { SUBMIT };
    let event = json!({"kind":kind,"form":form,"fields":fields});
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(install).bind(key).bind(event).execute(&state.pool).await?;
    if decision {
        worker::wake_actions();
    } else {
        worker::wake_messages();
    }
    Ok(())
}

type Fields = Result<Value, (&'static str, &'static str)>;

pub(crate) async fn submit(
    state: &AppState,
    install: &Install,
    event_id: &str,
    event: &Value,
) -> AppResult<bool> {
    let form: Form = serde_json::from_value(event["form"].clone()).map_err(anyhow::Error::from)?;
    let fields = &event["fields"];
    let project = match &form.request {
        Request::Answer(target) => {
            return target
                .submit(
                    state,
                    install,
                    &form.user,
                    form.connection,
                    event_id,
                    fields,
                )
                .await;
        }
        Request::Start { .. } => id(&fields["project"]).ok_or(AppError::Forbidden)?,
        Request::Decide { project, .. }
        | Request::ThreadComment { project, .. }
        | Request::MentionReply { project, .. }
        | Request::MessageReply { project, .. }
        | Request::ReviewChange { project, .. }
        | Request::CloseIncident { project, .. }
        | Request::TelemetrySetUp { project, .. } => *project,
        // Only a cloud build is queued; a local send finished when the modal was submitted.
        Request::SendPrototypeLocal { project, .. } if fields["destination"] == "cloud" => *project,
        Request::CloseThread { .. }
        | Request::SharePrototype { .. }
        | Request::SendPrototypeLocal { .. } => return Ok(false),
    };
    let user = &form.user;
    let grant = match grant(state, install.id, user, project, form.connection).await {
        Ok(grant) => grant,
        Err(AppError::Forbidden | AppError::Unauthorized | AppError::NotFound) => return Ok(false),
        Err(error) => return Err(error),
    };
    if event["receiptQuiet"] == true {
        return Ok(true);
    }
    if let Some(message) = word(&event["receipt"]) {
        let message = &telemetry_setup::finish(state, install, event_id, message).await?;
        if let (Some(channel), Some(thread_ts)) = (
            word(&event["receiptTarget"]["channel"]),
            word(&event["receiptTarget"]["threadTs"]),
        ) {
            telemetry_setup::post_reply(state, install, event_id, channel, thread_ts, message)
                .await?;
        } else {
            super::post_direct(&install.token, user, message).await?;
        }
        return Ok(true);
    }
    match form.request {
        Request::Answer(_) | Request::CloseThread { .. } | Request::SharePrototype { .. } => {
            unreachable!()
        }
        Request::SendPrototypeLocal {
            media,
            title,
            source,
            ..
        } => {
            prototype_handoff::submit_cloud(
                state, install, event_id, &grant, user, media, &title, source, fields,
            )
            .await
        }
        Request::Start { source } => {
            shortcut::start(state, install, event_id, &grant, user, source, fields).await
        }
        Request::Decide {
            document,
            revision,
            cloud,
            source,
            ..
        } => {
            decision::submit(
                state, install, event_id, &grant, user, document, revision, cloud, source, fields,
            )
            .await
        }
        Request::ThreadComment { thread, .. } => {
            flexpane::submit_comment(state, install, event_id, &grant, user, thread, fields).await
        }
        Request::MentionReply { prompt, .. } => {
            mention::submit(state, install, event_id, &grant, user, prompt, fields).await
        }
        Request::MessageReply { message, .. } => {
            home::inbox::submit(state, install, event_id, &grant, user, message, fields).await
        }
        Request::ReviewChange {
            change,
            head,
            base,
            approve,
            source,
            ..
        } => {
            home::inbox::review_submit(
                state, install, event_id, &grant, user, &change, &head, base, approve, source,
            )
            .await
        }
        Request::CloseIncident { incident, .. } => {
            flexpane::submit_close_incident(
                state, install, event_id, &grant, user, incident, fields,
            )
            .await
        }
        Request::TelemetrySetUp {
            source,
            card,
            another,
            ..
        } => {
            telemetry_setup::submit(
                state,
                install,
                event_id,
                &grant,
                source,
                card.as_deref(),
                another,
                fields,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::slack;

    #[test]
    fn shortcut_and_card_clicks_stay_in_the_originating_workspace() {
        let parse = |payload: Value| {
            let body = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish();
            slack::action(body.as_bytes()).map(|(_, v)| v)
        };
        for (kind, callback) in [("shortcut", GLOBAL), ("message_action", MESSAGE)] {
            let mut raw =
                json!({"type":kind,"callback_id":callback,"user":{"id":"U1"},"team":{"id":"T1"}});
            assert_eq!(parse(raw.clone()).unwrap()["action"], callback);
            raw["user"]["team_id"] = json!("T2");
            assert!(parse(raw).is_none());
        }
        let click = json!({"type":"block_actions","user":{"id":"U1"},"team":{"id":"T1"},
            "view":{"type":"home"},"actions":[{"action_id":home::TASKS,"value":"view"}]});
        assert_eq!(parse(click).unwrap()["action"], home::TASKS);
        let submission = json!({"type":"view_submission","user":{"id":"U1"},"team":{"id":"T1"},
            "view":{"callback_id":FORM,"id":"V1","state":{"values":{}}}});
        assert_eq!(parse(submission).unwrap()["raw"]["view"]["id"], "V1");
        let prompt = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let options = [
            ("accept", "Accept"),
            ("reject", "Reject"),
            ("build", "Accept & build"),
            ("local", "Accept & build locally"),
        ]
        .map(|(id, label)| json!({"id":id,"label":label,"revision":revision}));
        let card = slack::prompt_card_blocks(
            &json!({"kind":"decision","title":"Release"}),
            prompt,
            &options,
            "",
        );
        let buttons = card.iter().find(|b| b["type"] == "actions").unwrap()["elements"]
            .as_array()
            .unwrap();
        assert_eq!(buttons.len(), 5);
        assert!(
            buttons
                .iter()
                .any(|b| b["action_id"] == CARD && b["value"] == format!("{prompt}:{revision}"))
        );
        assert!(
            buttons
                .iter()
                .any(|b| b["value"] == format!("{prompt}:local:{revision}"))
        );
    }

    #[test]
    fn decision_requires_offered_build_and_a_reason_to_reject() {
        let mut values = json!({"choice":{"choice":{"selected_option":{"value":"reject"}}},"reason":{"reason":{"value":"  "}}});
        assert_eq!(
            decision::fields(&values, None, false).unwrap_err().0,
            "reason"
        );
        values["reason"]["reason"]["value"] = json!("Missing a cost estimate.");
        assert_eq!(
            decision::fields(&values, None, false).unwrap()["reason"],
            "Missing a cost estimate."
        );
        values["choice"]["choice"]["selected_option"]["value"] = json!("local");
        assert!(decision::fields(&values, None, true).is_err());
        assert!(decision::fields(&values, Some(Uuid::nil()), false).is_err());
        assert_eq!(
            decision::fields(&values, Some(Uuid::nil()), true).unwrap()["action"],
            "local"
        );
    }

    #[test]
    fn flexpane_modal_actions_handle_user_team_id_fallback_and_validate_fields() {
        let parse = |payload: Value| {
            let body = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish();
            slack::action(body.as_bytes()).map(|(_, v)| v)
        };
        let thread_id = Uuid::new_v4();
        let project_id = Uuid::new_v4();
        let incident_id = Uuid::new_v4();

        // Flexpane block_actions may omit top-level team.id and only set user.team_id.
        let comment_click = json!({
            "type": "block_actions",
            "user": {"id": "U1", "team_id": "T1"},
            "trigger_id": "TRIG_COMMENT",
            "actions": [{
                "action_id": slack::FLEXPANE_THREAD_COMMENT_ACTION_ID,
                "value": thread_id.to_string()
            }]
        });
        let parsed =
            parse(comment_click).expect("comment modal click parsed without top-level team.id");
        assert_eq!(parsed["action"], slack::FLEXPANE_THREAD_COMMENT_ACTION_ID);
        assert_eq!(parsed["team"], "T1");

        let incident_click = json!({
            "type": "block_actions",
            "user": {"id": "U1", "team_id": "T1"},
            "trigger_id": "TRIG_INC",
            "actions": [{
                "action_id": slack::FLEXPANE_INCIDENT_CLOSE_ACTION_ID,
                "value": format!("{project_id}:{incident_id}")
            }]
        });
        let parsed =
            parse(incident_click).expect("incident modal click parsed without top-level team.id");
        assert_eq!(parsed["action"], slack::FLEXPANE_INCIDENT_CLOSE_ACTION_ID);
        assert_eq!(parsed["team"], "T1");

        // Differing team.id and user.team_id must still fail closed.
        let mismatched = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U1", "team_id": "T2"},
            "trigger_id": "TRIG_MISMATCH",
            "actions": [{
                "action_id": slack::FLEXPANE_THREAD_COMMENT_ACTION_ID,
                "value": thread_id.to_string()
            }]
        });
        assert!(parse(mismatched).is_none());

        // Missing both team.id and user.team_id must fail closed.
        let no_team = json!({
            "type": "block_actions",
            "user": {"id": "U1"},
            "trigger_id": "TRIG_NONE",
            "actions": [{
                "action_id": slack::FLEXPANE_INCIDENT_CLOSE_ACTION_ID,
                "value": format!("{project_id}:{incident_id}")
            }]
        });
        assert!(parse(no_team).is_none());

        // Field validation for Thread Comment modal.
        let empty_comment = json!({"comment":{"comment":{"value":"   "}}});
        assert_eq!(
            flexpane::comment_fields(&empty_comment).unwrap_err().0,
            "comment"
        );
        let valid_comment = json!({"comment":{"comment":{"value":"Looks good, shipping now."}}});
        assert_eq!(
            flexpane::comment_fields(&valid_comment).unwrap()["text"],
            "Looks good, shipping now."
        );
        let too_long_comment = json!({"comment":{"comment":{"value":"x".repeat(crate::integrations::conversations::MESSAGE_MAX + 1)}}});
        assert_eq!(
            flexpane::comment_fields(&too_long_comment).unwrap_err().0,
            "comment"
        );

        // Field validation for Close Incident modal.
        let empty_reason = json!({"reason":{"reason":{"value":"  "}}});
        assert_eq!(
            flexpane::close_incident_fields(&empty_reason)
                .unwrap_err()
                .0,
            "reason"
        );
        let too_long_reason = json!({"reason":{"reason":{"value":"r".repeat(2049)}}});
        assert_eq!(
            flexpane::close_incident_fields(&too_long_reason)
                .unwrap_err()
                .0,
            "reason"
        );
        let valid_reason = json!({"reason":{"reason":{"value":"Rolled back bad deploy."}}});
        assert_eq!(
            flexpane::close_incident_fields(&valid_reason).unwrap()["reason"],
            "Rolled back bad deploy."
        );
    }

    #[test]
    fn decide_request_backwards_compat_and_receipt_markdown_links() {
        let project = Uuid::new_v4();
        let document = Uuid::new_v4();
        let revision = Uuid::new_v4();
        let thread_id = Uuid::new_v4();

        // Legacy in-flight Request::Decide without `source` deserializes cleanly.
        let legacy = json!({
            "Decide": {
                "project": project,
                "document": document,
                "revision": revision,
                "cloud": thread_id,
                "local": false
            }
        });
        let parsed: Request = serde_json::from_value(legacy).expect("legacy Request::Decide");
        match parsed {
            Request::Decide { source, .. } => assert!(source.is_none()),
            _ => panic!("expected Request::Decide"),
        }

        // Receipt with sync link uses Markdown links (for Slack `markdown` blocks), zero `&lt;`/`&gt;`, zero quote indents.
        let sync = crate::chat::thread_list::SyncThreadLink {
            channel_id: "CSYNC".into(),
            parent_ts: "1700.0001".into(),
            permalink: "https://slack.com/archives/CSYNC/p17000001".into(),
            studio_url: format!("https://foundry.tryhamster.com/threads/{thread_id}"),
        };
        let receipt = decision::format_receipt(
            "Cloud delivery queued on this thread.",
            Some(&sync),
            Some(&sync.studio_url),
        );
        assert!(
            receipt.contains("[Follow in Slack](https://slack.com/archives/CSYNC/p17000001)"),
            "{receipt}"
        );
        assert!(
            receipt.contains(&format!(
                "[Open in {}]({})",
                studio_core::PRODUCT_NAME,
                sync.studio_url
            )),
            "{receipt}"
        );
        assert!(
            !receipt.contains("&lt;") && !receipt.contains("&gt;"),
            "{receipt}"
        );
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"markdown_text": receipt})),
            None
        );

        // Slack Connect / external suppression passes None for both sync_link and studio_url.
        let ext_receipt =
            decision::format_receipt("Cloud delivery queued on this thread.", None, None);
        assert!(!ext_receipt.contains("Follow in Slack"), "{ext_receipt}");
        assert!(!ext_receipt.contains("Open in "), "{ext_receipt}");
        assert_eq!(
            crate::chat::slack::markdown::find_quote_indent(&json!({"markdown_text": ext_receipt})),
            None
        );
    }

    #[test]
    fn mention_reply_button_and_interaction_fail_closed_and_stay_quote_free() {
        let parse = |payload: Value| {
            let body = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("payload", &payload.to_string())
                .finish();
            slack::action(body.as_bytes()).map(|(_, v)| v)
        };
        let prompt_id = Uuid::new_v4();
        let url = "https://foundry.example/#thread=123";
        let card = json!({
            "kind": "comment_mention",
            "context": "Ana mentioned you",
            "quote": "@Edwin can you review?",
            "open": "Open thread",
            "thread": {"title": "DM routing fix", "url": url},
        });
        let blocks = slack::prompt_card_blocks(&card, prompt_id, &[], url);
        assert_eq!(
            slack::markdown::find_quote_indent(&json!({"blocks": blocks})),
            None
        );
        let actions = blocks
            .iter()
            .find(|b| b["type"] == "actions")
            .expect("actions block")["elements"]
            .as_array()
            .expect("elements");
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0]["action_id"], MENTION_REPLY);
        assert_eq!(actions[0]["text"]["text"], "Reply on thread");
        assert_eq!(actions[0]["value"], prompt_id.to_string());
        assert_eq!(actions[1]["action_id"], "open_link");
        assert_eq!(actions[1]["text"]["text"], "Open thread");

        let click = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U1", "team_id": "T1"},
            "trigger_id": "TRIG_MENTION",
            "actions": [{
                "action_id": MENTION_REPLY,
                "value": prompt_id.to_string(),
            }]
        });
        let parsed = parse(click).expect("mention reply click parsed");
        assert_eq!(parsed["action"], MENTION_REPLY);
        assert_eq!(parsed["team"], "T1");

        let mismatch = json!({
            "type": "block_actions",
            "team": {"id": "T1"},
            "user": {"id": "U1", "team_id": "T2"},
            "trigger_id": "TRIG_MISMATCH",
            "actions": [{
                "action_id": MENTION_REPLY,
                "value": prompt_id.to_string(),
            }]
        });
        assert!(parse(mismatch).is_none());
    }
}

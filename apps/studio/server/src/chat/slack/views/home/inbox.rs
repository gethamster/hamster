//! What Needs you does in Slack: acknowledge a teammate message, mark them all seen, approve or
//! request changes from a review's menu, and the View and Reply forms, so the member can read
//! and answer an item without leaving Slack.
use super::super::{
    AppState, Fields, Form, Install, Member, Request, cut, grant, id, input, modal, notice, plain,
    receipt, word,
};
use super::blocks::{ROW, escape};
use super::model::age;
use super::needs::{ACK, REPLY, SEEN};
use crate::{
    agent_access::Grant,
    chat::worker,
    error::{AppError, AppResult},
    system_mcp::links,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

/// The most characters a reply carries: Slack refuses an input longer than 3,000, below the
/// 4,000 a teammate message allows.
const REPLY_MAX: usize = 3000;

fn mrkdwn(text: &str) -> Value {
    json!({"type":"mrkdwn","text":system_secret_redact::redact_secrets(text),"verbatim":true})
}

fn message_id(key: &str) -> Option<Uuid> {
    key.strip_prefix("i:")?.parse().ok()
}

/// The menu choice, or the button value, of a click.
fn choice(raw: &Value) -> &str {
    word(&raw["actions"][0]["selected_option"]["value"])
        .or_else(|| word(&raw["actions"][0]["value"]))
        .unwrap_or("")
}

/// Whether a Home click opens a form instead of redrawing Home.
pub(in crate::chat::slack::views) fn opens_form(action: &str, raw: &Value) -> bool {
    action == REPLY
        || (action == ROW && {
            let picked = choice(raw);
            picked.starts_with("view:") || picked.starts_with("reply:")
        })
}

async fn acknowledge(state: &AppState, grant: &Grant, message: Uuid) -> AppResult<()> {
    let args = json!({"operationId": format!("slack-home-seen-{message}"), "messageId": message});
    match crate::team_messages::execute(state, grant, "messages.respond", &args).await {
        // Gone or no longer readable: nothing waits on the member any more.
        Ok(_) | Err(AppError::NotFound) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Acknowledges every message that waits for the member and that they can still read.
pub(super) async fn mark_all_seen(state: &AppState, grant: &Grant) -> AppResult<usize> {
    let pending: Vec<Uuid> = sqlx::query_scalar(
        "SELECT r.message_id FROM team_message_recipients r JOIN team_messages t ON t.id=r.message_id
         WHERE r.recipient_id=$2 AND r.state='pending' AND t.org_id=$1 ORDER BY t.created_at",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .fetch_all(&state.pool)
    .await?;
    let mut seen = 0;
    for message in pending {
        let args =
            json!({"operationId": format!("slack-home-seen-{message}"), "messageId": message});
        match crate::team_messages::execute(state, grant, "messages.respond", &args).await {
            Ok(_) => seen += 1,
            Err(AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(seen)
}

/// Runs what a Needs you click asks for. Returns whether it changed anything.
pub(super) async fn act(
    state: &AppState,
    grant: &Grant,
    clicked: &str,
    selected: &str,
    value: &str,
    action_ts: &str,
) -> AppResult<bool> {
    if clicked == SEEN {
        let seen = mark_all_seen(state, grant).await?;
        tracing::info!(seen, "Slack Home marked all messages seen");
        return Ok(true);
    }
    let ack = match clicked {
        ACK => Some(value),
        ROW => selected.strip_prefix("ack:"),
        _ => None,
    };
    if let Some(message) = ack.and_then(message_id) {
        acknowledge(state, grant, message).await?;
        return Ok(true);
    }
    if clicked != ROW {
        return Ok(false);
    }
    for (verb, capability) in [("approve", "changes.approve"), ("reject", "changes.reject")] {
        let Some((head, change)) = selected
            .strip_prefix(&format!("{verb}:"))
            .and_then(|rest| rest.split_once(":c:"))
        else {
            continue;
        };
        let args = json!({"changeId": change, "headSha": head,
            "operationId": format!("slack-home-{verb}-{change}-{action_ts}")});
        match worker::run(state, grant, capability, args).await {
            Ok(_) => {}
            // A newer push or a settled change: Home redraws with what is current.
            Err(
                error @ (AppError::Conflict(_)
                | AppError::ConflictWithRecovery { .. }
                | AppError::Invalid(_)),
            ) => {
                tracing::info!(%error, verb, "Slack Home review action refused");
            }
            Err(error) => return Err(error),
        }
        return Ok(true);
    }
    Ok(false)
}

/// The full message with its thread and a reply box. Empty, the submit marks it seen.
pub(super) fn message_modal(
    form: Form,
    message: &Value,
    thread: Option<(&str, &str)>,
    recent: Vec<Value>,
    now: DateTime<Utc>,
) -> AppResult<Value> {
    let from = word(&message["from"]["name"]).unwrap_or("A teammate");
    let sent = word(&message["sentAt"])
        .and_then(|t| t.parse::<DateTime<Utc>>().ok())
        .map(|at| format!("  ·  {} ago", age(at, now).replace("just now", "moments")))
        .unwrap_or_default();
    let body = word(&message["body"]).unwrap_or("");
    let mut blocks = vec![
        json!({"type":"context","elements":[mrkdwn(&format!("*{}*{sent}", escape(from)))]}),
        json!({"type":"section","text":mrkdwn(&escape(&cut(body, 2900)))}),
    ];
    if let Some((title, url)) = thread {
        blocks.push(json!({"type":"divider"}));
        blocks.push(json!({"type":"context","elements":[mrkdwn(&format!(
            "On <{url}|{}>", escape(&cut(title, 150))))]}));
        blocks.extend(recent);
    }
    let fyi = thread.is_none();
    blocks.push(input(
        "Reply",
        json!({"type":"plain_text_input","action_id":"text","multiline":true,
            "max_length":REPLY_MAX,"placeholder":plain(&format!("Write to {from}. Leave empty to mark it seen."))}),
        true,
    ));
    let submit = if fyi { "Got it" } else { "Reply" };
    let mut view = modal(form, "Message", submit, blocks)?;
    view["blocks"].as_array_mut().map(|b| b.truncate(100));
    Ok(view)
}

/// A mention or a loop-in with its thread, answered by a comment on the thread.
fn mention_modal(
    form: Form,
    from: &str,
    said: &str,
    title: &str,
    url: &str,
    recent: Vec<Value>,
) -> AppResult<Value> {
    let mut blocks = vec![
        json!({"type":"context","elements":[mrkdwn(&format!("*{}* mentioned you on <{url}|{}>",
            escape(from), escape(&cut(title, 150))))]}),
        json!({"type":"section","text":mrkdwn(&escape(&cut(said, 2900)))}),
    ];
    if !recent.is_empty() {
        blocks.push(json!({"type":"divider"}));
        blocks.extend(recent);
    }
    blocks.push(input(
        "Comment",
        json!({"type":"plain_text_input","action_id":"comment","multiline":true,
            "max_length":3000,"placeholder":plain("Reply on the thread")}),
        false,
    ));
    modal(form, "Mention", "Reply", blocks)
}

/// The reply form's one field: words to send, or none to mark the message seen.
pub(in crate::chat::slack::views) fn fields(values: &Value) -> Fields {
    let text = word(&values["text"]["text"]["value"]).unwrap_or_default();
    if text.chars().count() > REPLY_MAX {
        return Err(("text", "Your reply is too long."));
    }
    Ok(json!({ "text": text }))
}

/// Sends the reply, or marks the message seen, then redraws Home.
pub(in crate::chat::slack::views) async fn submit(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    message: Uuid,
    fields: &Value,
) -> AppResult<bool> {
    let mut args =
        json!({"operationId": format!("slack-home-reply-{event_id}"), "messageId": message});
    let text = word(&fields["text"]);
    if let Some(text) = text {
        args["body"] = json!(text);
    }
    let result = crate::team_messages::execute(state, grant, "messages.respond", &args).await;
    let (said, done) = match (&result, text) {
        (Ok(_), Some(_)) => ("Reply sent.", true),
        (Ok(_), None) => ("Marked as seen.", true),
        (Err(AppError::NotFound | AppError::Forbidden), _) => (
            "Hamster couldn't find this message. It may be gone or no longer shared with you.",
            false,
        ),
        (Err(AppError::Invalid(_)), _) => (
            "Hamster couldn't send this reply. Nobody else on the message is still in the project.",
            false,
        ),
        (Err(_), _) => return result.map(|_| false),
    };
    receipt(state, install, event_id, grant, user, said, done).await?;
    super::cache::evict_actor(install.id, grant.actor_id);
    super::refresh::changed(state, grant.id).await;
    Ok(true)
}

/// Opens View or Reply for the clicked row: the message or mention form here, the existing
/// decision form for a decision, and the read-only Review form for a change or a thread.
pub(in crate::chat::slack::views) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let previous = word(&raw["view"]["private_metadata"])
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    let project = id(&previous["project"]).ok_or(AppError::Forbidden)?;
    let picked = choice(raw);
    let key = picked
        .strip_prefix("view:")
        .or_else(|| picked.strip_prefix("reply:"))
        .unwrap_or(picked);
    let (kind, rest) = key.split_once(':').ok_or(AppError::Forbidden)?;
    // The existing forms read the row from the click's value.
    let mut click = raw.clone();
    click["actions"][0]["value"] = json!(key);
    match kind {
        "d" => {
            click["actions"][0]["value"] = json!(format!("{project}:{rest}"));
            super::super::decision::form(
                state,
                install,
                user,
                person,
                crate::chat::slack::views::REVIEW,
                &click,
            )
            .await
        }
        "c" | "t" | "s" => super::review::form(state, install, user, person, &click).await,
        "i" | "m" => {
            let grant = grant(state, install.id, user, project, person.connection).await?;
            let form = |request| Form {
                user: user.to_owned(),
                connection: person.connection,
                request,
            };
            let id: Uuid = rest.parse().map_err(|_| AppError::Forbidden)?;
            if kind == "i" {
                let message = crate::team_messages::execute(
                    state,
                    &grant,
                    "messages.get",
                    &json!({"messageId": id}),
                )
                .await?;
                let thread = super::super::id(&message["thread"]["threadId"]);
                let title = word(&message["thread"]["title"])
                    .unwrap_or("a thread")
                    .to_owned();
                let url = thread.map(|t| links::thread(state.config.origin(), &t.to_string()));
                let recent = match thread {
                    Some(t)
                        if state
                            .authz
                            .check(grant.actor_id, grant.org_id, t, "read")
                            .await
                            .is_ok() =>
                    {
                        super::review::events(state, t).await.unwrap_or_default()
                    }
                    _ => Vec::new(),
                };
                message_modal(
                    form(Request::MessageReply {
                        project,
                        message: id,
                    }),
                    &message,
                    url.as_deref().map(|u| (title.as_str(), u)),
                    recent,
                    Utc::now(),
                )
            } else {
                let found: Option<(Uuid, String, String, Option<String>, Option<String>)> = sqlx::query_as(
                    "SELECT e.thread_id,t.title,u.name,e.body,e.data->>'reason' FROM thread_activity e
                     JOIN workspace_threads t ON t.id=e.thread_id JOIN users u ON u.id=e.actor_id
                     WHERE e.id=$1 AND e.org_id=$2 AND $3=ANY(e.addressed)",
                )
                .bind(id)
                .bind(grant.org_id)
                .bind(grant.actor_id)
                .fetch_optional(&state.pool)
                .await?;
                let (thread, title, from, body, reason) = found.ok_or(AppError::NotFound)?;
                state
                    .authz
                    .check(grant.actor_id, grant.org_id, thread, "read")
                    .await?;
                let recent = super::review::events(state, thread)
                    .await
                    .unwrap_or_default();
                let url = links::thread(state.config.origin(), &thread.to_string());
                let said = body.or(reason).unwrap_or_default();
                mention_modal(
                    form(Request::ThreadComment { project, thread }),
                    &from,
                    &said,
                    &title,
                    &url,
                    recent,
                )
            }
        }
        _ => Ok(notice("Open this item in Hamster to see all of it.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> Form {
        Form {
            user: "U1".into(),
            connection: Uuid::nil(),
            request: Request::MessageReply {
                project: Uuid::nil(),
                message: Uuid::nil(),
            },
        }
    }

    #[test]
    fn the_view_modal_shows_the_whole_message_its_thread_and_the_same_primary_action() {
        let message = json!({"from":{"name":"Max"},"sentAt":"2026-12-19T00:00:00Z",
            "body":"Foundry is on 8b144c59 now.\nCan you re-check the <install> change?"});
        let recent =
            vec![json!({"type":"context","elements":[mrkdwn("*Eyal* · 1 h ago\nLooks fine")]})];
        let now: DateTime<Utc> = "2026-12-19T02:00:00Z".parse().unwrap();
        let view = message_modal(
            form(),
            &message,
            Some(("Slack install", "https://h/t/1")),
            recent,
            now,
        )
        .unwrap();
        let text = view.to_string();
        assert_eq!(view["submit"]["text"], "Reply");
        assert!(text.contains("*Max*  ·  2 h ago"));
        assert!(
            text.contains("Can you re-check the &lt;install&gt; change?"),
            "{text}"
        );
        assert!(text.contains("On <https://h/t/1|Slack install>"));
        assert!(text.contains("Looks fine"));
        assert_eq!(
            view["blocks"].as_array().unwrap().last().unwrap()["optional"],
            true
        );
        let fyi = message_modal(form(), &message, None, Vec::new(), now).unwrap();
        assert_eq!(fyi["submit"]["text"], "Got it");
        assert!(!fyi.to_string().contains("On <"));
    }

    #[test]
    fn an_empty_reply_marks_seen_and_an_overlong_one_is_refused() {
        assert_eq!(fields(&json!({})).unwrap(), json!({"text": ""}));
        let long = "x".repeat(REPLY_MAX + 1);
        assert!(fields(&json!({"text":{"text":{"value": long}}})).is_err());
    }

    #[test]
    fn view_and_reply_open_forms_and_other_choices_redraw_home() {
        let click = |action: &str, value: &str| json!({"actions":[{"action_id":action,"selected_option":{"value":value}}]});
        assert!(opens_form(ROW, &click(ROW, "view:i:1")));
        assert!(opens_form(ROW, &click(ROW, "reply:i:1")));
        assert!(!opens_form(ROW, &click(ROW, "snooze:i:1")));
        assert!(opens_form(REPLY, &json!({"actions":[{"value":"m:1"}]})));
        assert!(!opens_form(super::super::blocks::REVIEW, &json!({})));
    }
}

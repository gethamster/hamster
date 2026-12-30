//! What Needs you does in Slack: acknowledge a teammate message, mark them all seen, approve or
//! request changes from a review's menu, and the View and Reply forms, so the member can read
//! and answer an item without leaving Slack.
use super::super::{
    AppState, Fields, Form, Install, Member, Request, api, clicked_thread, grant, id, input, modal,
    notice, plain, receipt, telemetry_setup::save_receipt, word,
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

/// Slack text of at most `max` characters: escaped first, then cut on a character boundary
/// and never inside an entity such as `&amp;`, so the escape cannot push it past the limit.
pub(super) fn escaped_within(text: &str, max: usize) -> String {
    let escaped = escape(text);
    if escaped.chars().count() <= max {
        return escaped;
    }
    let mut out: String = escaped.chars().take(max.saturating_sub(1)).collect();
    if let Some(amp) = out.rfind('&')
        && !out[amp..].contains(';')
    {
        out.truncate(amp);
    }
    out.push('…');
    out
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

/// Whether a row's View has a form to open. A question has none: it is answered in Hamster.
pub(super) fn has_form(key: &str) -> bool {
    let forms = ["d:", "c:", "t:", "s:", "i:", "m:"];
    forms.iter().any(|kind| key.starts_with(kind))
}

/// Approve on a code-change row of the "What's waiting on me?" table, as the Home menu choice
/// that opens the confirm form. Tables already in Slack carry the same values.
pub(in crate::chat::slack) fn from_table(raw: &Value) -> Option<Value> {
    use crate::chat::card_render::{
        ASSISTANT_STATUS_ACTIONS_BLOCK_ID, ParsedStatusSelectAction, parse_status_select_value,
    };
    let action = &raw["actions"][0];
    if action["block_id"] != ASSISTANT_STATUS_ACTIONS_BLOCK_ID || clicked_thread(raw).is_none() {
        return None;
    }
    let value = match parse_status_select_value(choice(raw)) {
        Some(ParsedStatusSelectAction::ApproveChange { value, .. }) => value,
        None if action["action_id"] == crate::chat::slack::CHIEF_CARD_CHANGE_APPROVE_ACTION_ID => {
            choice(raw).to_owned()
        }
        _ => return None,
    };
    let (project, rest) = value.split_once(':')?;
    let (change, head) = rest.rsplit_once(':')?;
    let mut click = raw.clone();
    click["actions"][0] = json!({"action_id":ROW,
        "selected_option":{"value":format!("approve:{head}:c:{change}")}});
    click["view"] = json!({"private_metadata":json!({"project":project}).to_string()});
    Some(click)
}

/// Whether a Home click opens a form instead of redrawing Home.
pub(in crate::chat::slack::views) fn opens_form(action: &str, raw: &Value) -> bool {
    action == REPLY
        || (action == ROW && {
            let picked = choice(raw);
            ["view:", "reply:", "approve:", "reject:"]
                .iter()
                .any(|verb| picked.starts_with(verb))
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

/// Acknowledges exactly the messages Needs you lists: the same read and filters as Home, minus
/// rows the member snoozed, so the confirm's count matches and no hidden message is marked.
pub(super) async fn mark_all_seen(
    state: &AppState,
    grant: &Grant,
    snoozed: &std::collections::HashSet<String>,
) -> AppResult<usize> {
    let shown: Vec<Uuid> = super::data::messages(&state.pool, state.config.origin(), grant)
        .await?
        .iter()
        .filter(|row| !snoozed.contains(&row.key))
        .filter_map(|row| message_id(&row.key))
        .collect();
    let seen = sqlx::query(
        "UPDATE team_message_recipients SET state='acknowledged',responded_at=now(),acknowledged_connection=$3
         WHERE message_id=ANY($1) AND recipient_id=$2 AND state='pending'",
    )
    .bind(&shown)
    .bind(grant.actor_id)
    .bind(grant.id)
    .execute(&state.pool)
    .await?
    .rows_affected();
    Ok(seen as usize)
}

/// Runs what a Needs you click asks for. Returns whether it changed anything. Approve and
/// Request changes open a confirm form instead (see [`form`]).
pub(super) async fn act(
    state: &AppState,
    grant: &Grant,
    clicked: &str,
    selected: &str,
    value: &str,
    snoozed: &std::collections::HashSet<String>,
) -> AppResult<bool> {
    if clicked == SEEN {
        let seen = mark_all_seen(state, grant, snoozed).await?;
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
    Ok(false)
}

/// The head is the one Home showed, even when `detail` has a newer one.
fn review_form(
    project: Uuid,
    change: &str,
    head: &str,
    approve: bool,
    detail: &Value,
    source: Option<(String, String)>,
) -> Request {
    let base = word(&detail["baseSha"]).filter(|_| approve);
    Request::ReviewChange {
        project,
        change: change.to_owned(),
        head: head.to_owned(),
        base: base.map(str::to_owned),
        approve,
        source,
    }
}

/// The menu's Approve & merge or Request changes: what it acts on, and nothing until submit.
pub(super) fn review_modal(form: Form, approve: bool, title: &str, url: &str) -> AppResult<Value> {
    let (heading, submit, said) = if approve {
        (
            "Approve & merge",
            "Approve & merge",
            "This approves the change and merges it.",
        )
    } else {
        (
            "Reject change",
            "Reject",
            "This closes the change without merging it.",
        )
    };
    let blocks = vec![
        json!({"type":"section","text":mrkdwn(&format!("*<{url}|{}>*", escaped_within(title, 300)))}),
        json!({"type":"context","elements":[mrkdwn(said)]}),
    ];
    modal(form, heading, submit, blocks)
}

/// What the member reads after the confirm form: where the change now stands, or why not, with
/// its link. An approval of a change in Our Git returns before the merge, and can be held.
pub(super) fn review_outcome(
    result: &AppResult<Value>,
    approve: bool,
    url: &str,
) -> Option<(String, bool)> {
    let verb = if approve { "merge" } else { "reject" };
    let refused = |reason: &str| {
        let said =
            format!("Hamster couldn't {verb} this change: {reason} Open it to see why: {url}");
        (said, false)
    };
    Some(match result {
        Ok(change) => {
            let (said, done) = match (approve, change["state"].as_str()) {
                (true, Some("rejected")) => return Some(refused("It was rejected.")),
                (true, Some("closed")) => return Some(refused("It was closed.")),
                (true, Some("pending")) => {
                    return Some(refused("It's waiting for approval again."));
                }
                (false, _) => ("Rejected", true),
                (true, Some("merged")) => ("Approved and merged", true),
                (true, Some("approved")) => ("Approved, not merged yet", true),
                (true, Some("held")) => ("Merge blocked", false),
                (true, _) => (crate::chat::notice::review::MERGE_UNCONFIRMED, false),
            };
            (format!("{said}: {url}"), done)
        }
        Err(
            AppError::Conflict(reason)
            | AppError::Invalid(reason)
            | AppError::ConflictWithRecovery {
                message: reason, ..
            },
        ) => refused(&crate::chat::media::escape(reason)),
        Err(AppError::Forbidden | AppError::NotFound) => (
            format!("Hamster couldn't {verb} this change. Check your access: {url}"),
            false,
        ),
        Err(_) => return None,
    })
}

fn review_args(change: &str, head: &str, base: Option<&str>, event_id: &str) -> Value {
    let mut args = json!({"changeId": change, "headSha": head,
        "operationId": format!("slack-home-review-{event_id}")});
    if let Some(base) = base {
        args["baseSha"] = json!(base);
    }
    args
}

/// A refused approval names the checks when only they stop the change the member saw. A GitHub
/// change whose base moved, or a form without one, keeps the refusal: waiting for checks can't
/// make that form valid. It never lets an approval through.
fn named_refusal(
    refused: AppResult<Value>,
    head: &str,
    base: Option<&str>,
    detail: &Value,
) -> AppResult<Value> {
    let wait = &detail["checksWait"];
    let same_base =
        detail["provider"] != "github" || base.is_some_and(|base| detail["baseSha"] == base);
    match word(&wait["message"]) {
        Some(named) if detail["headSha"] == head && same_base && wait["canApprove"] == true => {
            Err(AppError::Conflict(named.into()))
        }
        _ => refused,
    }
}

/// Approves or sends back the change at the head Home showed, then tells the member.
#[allow(clippy::too_many_arguments)]
pub(in crate::chat::slack::views) async fn review_submit(
    state: &AppState,
    install: &Install,
    event_id: &str,
    grant: &Grant,
    user: &str,
    change: &str,
    head: &str,
    base: Option<String>,
    approve: bool,
    source: Option<(String, String)>,
) -> AppResult<bool> {
    let capability = if approve {
        "changes.approve"
    } else {
        "changes.reject"
    };
    let args = review_args(change, head, base.as_deref(), event_id);
    if source.is_some() {
        // Someone can become a guest while the window is open, so Slack is asked again.
        crate::chat::slack::invalidate_user_caches(user);
    }
    let result = if source.is_some() && !worker::slack_member_proven(state, install, grant).await? {
        Err(AppError::Forbidden)
    } else {
        worker::run(state, grant, capability, args).await
    };
    let url = links::change(state.config.origin(), grant.project_id, change);
    let result = match result {
        Err(AppError::Conflict(_)) if approve => {
            let detail = crate::source::change_as_member(state, grant, change).await;
            named_refusal(result, head, base.as_deref(), &detail.unwrap_or_default())
        }
        // The state read back is a newer commit's, so nothing is claimed for this one.
        Ok(now) if source.is_some() && now["headSha"] != head => Ok(json!({})),
        result => result,
    };
    let Some((said, done)) = review_outcome(&result, approve, &url) else {
        return result.map(|_| false);
    };
    if let Some((channel, thread)) = source {
        save_receipt(state, install, event_id, &said, &channel, &thread).await?;
        api::post(&install.token, &channel, Some(&thread), &said).await?;
    } else {
        receipt(state, install, event_id, grant, user, &said, done).await?;
    }
    super::cache::evict_project(install.id, grant.project_id);
    super::refresh::changed(state, grant.id).await;
    Ok(true)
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
        json!({"type":"section","text":mrkdwn(&escaped_within(body, 2900))}),
    ];
    if let Some((title, url)) = thread {
        // Slack allows 100 blocks: keep room for the thread line, the divider and the reply box.
        let mut recent = recent;
        recent.truncate(100usize.saturating_sub(blocks.len() + 3));
        blocks.push(json!({"type":"divider"}));
        blocks.push(json!({"type":"context","elements":[mrkdwn(&format!(
            "On <{url}|{}>", escaped_within(title, 150)))]}));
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
    modal(form, "Message", submit, blocks)
}

/// A mention or a loop-in with its thread, answered by a comment on the thread.
fn mention_modal(
    form: Form,
    verb: &str,
    from: &str,
    said: &str,
    title: &str,
    url: &str,
    recent: Vec<Value>,
) -> AppResult<Value> {
    let mut blocks = vec![
        json!({"type":"context","elements":[mrkdwn(&format!("*{}* {verb} on <{url}|{}>",
            escape(from), escaped_within(title, 150)))]}),
        json!({"type":"section","text":mrkdwn(&escaped_within(said, 2900))}),
    ];
    if !recent.is_empty() {
        let mut recent = recent;
        recent.truncate(100usize.saturating_sub(blocks.len() + 2));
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
    // Approve & merge or Request changes: "approve:<head>:c:<change>". Nothing merges here.
    for (verb, approve) in [("approve:", true), ("reject:", false)] {
        let Some((head, change)) = picked.strip_prefix(verb).and_then(|r| r.split_once(":c:"))
        else {
            continue;
        };
        let grant = grant(state, install.id, user, project, person.connection).await?;
        // A table is for a full member, in their direct messages. Home asks neither.
        let source = clicked_thread(raw);
        if let Some((channel, _)) = &source {
            if !crate::chat::slack::private_conversation(channel) {
                return Err(AppError::Forbidden);
            }
            let member = worker::slack_member_proven(state, install, &grant).await?;
            if let Err(reason) = worker::chief_card_action_gate(true, member) {
                return Ok(notice(&reason));
            }
        }
        let detail =
            crate::source::change_for_actor(state, grant.actor_id, grant.org_id, project, change)
                .await?;
        let title = word(&detail["title"]).unwrap_or("This change");
        let url = links::change(state.config.origin(), project, change);
        let form = Form {
            user: user.to_owned(),
            connection: person.connection,
            request: review_form(project, change, head, approve, &detail, source),
        };
        return review_modal(form, approve, title, &url);
    }
    let key = picked
        .strip_prefix("view:")
        .or_else(|| picked.strip_prefix("reply:"))
        .unwrap_or(picked);
    let (kind, rest) = key.split_once(':').ok_or(AppError::Forbidden)?;
    // The existing forms read the row from the click's value.
    let mut click = raw.clone();
    click["actions"][0]["value"] = json!(key);
    match kind {
        _ if !has_form(key) => Ok(notice("Open this item in Hamster to see all of it.")),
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
                        super::review::events(state, grant.org_id, grant.actor_id, t)
                            .await
                            .unwrap_or_default()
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
                type Found = (Uuid, String, String, String, Option<String>, Option<String>);
                let found: Option<Found> = sqlx::query_as(
                    "SELECT e.thread_id,t.title,u.name,e.kind,e.body,e.data->>'reason' FROM thread_activity e
                     JOIN workspace_threads t ON t.id=e.thread_id JOIN users u ON u.id=e.actor_id
                     WHERE e.id=$1 AND e.org_id=$2 AND $3=ANY(e.addressed)",
                )
                .bind(id)
                .bind(grant.org_id)
                .bind(grant.actor_id)
                .fetch_optional(&state.pool)
                .await?;
                let (thread, title, from, entry, body, reason) = found.ok_or(AppError::NotFound)?;
                state
                    .authz
                    .check(grant.actor_id, grant.org_id, thread, "read")
                    .await?;
                {
                    let mut conn = state.pool.acquire().await?;
                    let (entry, _, _) =
                        crate::thread_conversation::entry(&mut conn, grant.org_id, id)
                            .await?
                            .ok_or(AppError::NotFound)?;
                    if !crate::thread_conversation::readers::shows(state, &mut conn, &grant, &entry)
                        .await?
                    {
                        return Err(AppError::NotFound);
                    }
                }
                let recent = super::review::events(state, grant.org_id, grant.actor_id, thread)
                    .await
                    .unwrap_or_default();
                let url = links::thread(state.config.origin(), &thread.to_string());
                let said = body.or(reason).unwrap_or_default();
                let verb = if entry == "comment" {
                    "mentioned you"
                } else {
                    "looped you in"
                };
                mention_modal(
                    form(Request::ThreadComment { project, thread }),
                    verb,
                    &from,
                    &said,
                    &title,
                    &url,
                    recent,
                )
            }
        }
        _ => Err(AppError::Forbidden),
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
    fn escaped_text_stays_under_the_limit_and_never_splits_an_entity() {
        let body = "&<>".repeat(2000);
        let text = escaped_within(&body, 2900);
        assert!(text.chars().count() <= 2900, "{}", text.chars().count());
        let kept = text.trim_end_matches('…');
        assert!(
            kept.ends_with("&gt;") || kept.ends_with("&lt;") || kept.ends_with("&amp;"),
            "{}",
            &kept[kept.len() - 10..]
        );
        assert_eq!(escaped_within("a < b", 2900), "a &lt; b");
        let view =
            message_modal(form(), &json!({"body": body}), None, Vec::new(), Utc::now()).unwrap();
        assert!(
            view["blocks"][1]["text"]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= 3000
        );
    }

    #[test]
    fn many_thread_lines_leave_room_for_the_reply_box() {
        let line = json!({"type":"context","elements":[mrkdwn("line")]});
        let view = message_modal(
            form(),
            &json!({"body":"Hi"}),
            Some(("T", "https://h/t")),
            vec![line; 150],
            Utc::now(),
        )
        .unwrap();
        let blocks = view["blocks"].as_array().unwrap();
        assert!(blocks.len() <= 100, "{}", blocks.len());
        assert_eq!(
            blocks.last().unwrap()["block_id"],
            "text",
            "the reply box is kept"
        );
    }

    #[test]
    fn approve_from_the_menu_opens_a_confirm_and_a_refusal_says_why_with_a_link() {
        let click = json!({"actions":[{"action_id":ROW,"selected_option":{"value":"approve:abc:c:submission:1"}}]});
        assert!(opens_form(ROW, &click), "the menu never merges by itself");
        let reject = json!({"actions":[{"action_id":ROW,"selected_option":{"value":"reject:abc:c:submission:1"}}]});
        assert!(opens_form(ROW, &reject));
        let review = Form {
            user: "U1".into(),
            connection: Uuid::nil(),
            request: Request::ReviewChange {
                project: Uuid::nil(),
                change: "submission:1".into(),
                head: "abc".into(),
                base: None,
                approve: true,
                source: None,
            },
        };
        let view = review_modal(review, true, "Greet <the> reviewer", "https://h/c/1").unwrap();
        assert_eq!(view["submit"]["text"], "Approve & merge");
        assert!(
            view.to_string()
                .contains("<https://h/c/1|Greet &lt;the&gt; reviewer>")
        );
        let (said, done) = review_outcome(
            &Err(AppError::Conflict("A newer commit was pushed.".into())),
            true,
            "https://h/c/1",
        )
        .unwrap();
        assert!(!done);
        assert!(
            said.contains("couldn't merge")
                && said.contains("A newer commit was pushed.")
                && said.ends_with("https://h/c/1"),
            "{said}"
        );
        let (said, _) = review_outcome(
            &Err(AppError::Conflict("[Run](https://evil)".into())),
            true,
            "https://h/c/1",
        )
        .unwrap();
        assert!(!said.contains("]("), "GitHub's words make no link: {said}");
        let stale = || Err(AppError::Conflict("Source changed.".into()));
        let waits = |can: bool| {
            json!({"provider":"github","headSha":"abc","baseSha":"123","checksWait":
                {"message":"Waiting for build. The change can merge after all checks pass.","canApprove":can}})
        };
        let refusal = |head: &str, base: Option<&str>, detail: &Value| match named_refusal(
            stale(),
            head,
            base,
            detail,
        ) {
            Err(AppError::Conflict(reason)) => reason,
            other => panic!("still refused: {other:?}"),
        };
        let reason = |head: &str, detail: Value| refusal(head, Some("123"), &detail);
        assert!(reason("abc", waits(true)).starts_with("Waiting for build."));
        // The base moved while the form was open, or the form never had one.
        for base in [Some("456"), None] {
            assert_eq!(refusal("abc", base, &waits(true)), "Source changed.");
        }
        let mut no_base = waits(true);
        no_base["baseSha"] = Value::Null;
        for base in [Some("123"), None] {
            assert_eq!(refusal("abc", base, &no_base), "Source changed.");
        }
        // A change in Our Git is approved by its head alone.
        let mut ours = waits(true);
        ours["provider"] = json!("our_git");
        for base in [Some("456"), None] {
            assert!(refusal("abc", base, &ours).starts_with("Waiting for build."));
        }
        for (head, detail) in [
            ("def", waits(true)),
            ("abc", waits(false)),
            ("abc", json!({"headSha":"abc","checksWait":null})),
            ("abc", Value::Null),
        ] {
            assert_eq!(reason(head, detail), "Source changed.");
        }
        let (said, done) = review_outcome(&Ok(json!({})), false, "https://h/c/1").unwrap();
        assert!(done && said.starts_with("Rejected"));
        assert!(
            review_outcome(&Err(AppError::from(anyhow::anyhow!("db"))), true, "u").is_none(),
            "retried, not reported"
        );
    }

    #[test]
    fn an_approval_sends_the_head_home_showed_and_the_base_the_form_opened_with() {
        // Home showed "abc"; the change has a newer head by the time the form opens.
        let detail = json!({"title": "T", "headSha": "def", "baseSha": "123"});
        let saved = |approve: bool, detail: &Value| -> Value {
            let form = Form {
                user: "U1".into(),
                connection: Uuid::nil(),
                request: review_form(Uuid::nil(), "github:1", "abc", approve, detail, None),
            };
            let view = review_modal(form, approve, "T", "https://h/c/1").unwrap();
            serde_json::from_str(view["private_metadata"].as_str().unwrap()).unwrap()
        };
        let sent = |saved: Value| -> Value {
            let form: Form = serde_json::from_value(saved).unwrap();
            let Request::ReviewChange {
                change, head, base, ..
            } = form.request
            else {
                panic!("not a review form");
            };
            review_args(&change, &head, base.as_deref(), "ev1")
        };
        let without_base = json!({"changeId": "github:1", "headSha": "abc",
            "operationId": "slack-home-review-ev1"});

        let approval = saved(true, &detail);
        assert_eq!(
            approval["request"]["ReviewChange"],
            json!({"project": Uuid::nil(), "change": "github:1", "head": "abc",
                "base": "123", "approve": true})
        );
        assert_eq!(
            sent(approval),
            json!({"changeId": "github:1", "headSha": "abc", "baseSha": "123",
                "operationId": "slack-home-review-ev1"})
        );

        // A form saved before forms carried a base, and a change that has none.
        let old = json!({"user": "U1", "connection": Uuid::nil(), "request": {"ReviewChange":
            {"project": Uuid::nil(), "change": "github:1", "head": "abc", "approve": true}}});
        assert_eq!(saved(true, &json!({"headSha": "def"})), old);
        assert_eq!(sent(old), without_base);

        let send_back = saved(false, &detail);
        assert!(send_back["request"]["ReviewChange"].get("base").is_none());
        assert_eq!(sent(send_back), without_base);
    }

    #[test]
    fn an_approval_says_where_the_change_stands_and_a_blocked_one_is_never_quiet() {
        let said = |receipt: Value, approve: bool| {
            review_outcome(&Ok(receipt), approve, "https://h/c/1").unwrap()
        };
        for (state, words, done) in [
            (json!("merged"), "Approved and merged", true),
            (json!("approved"), "Approved, not merged yet", true),
            (json!("held"), "Merge blocked", false),
            (
                json!("rejected"),
                "Hamster couldn't merge this change: It was rejected. Open it to see why",
                false,
            ),
            (
                json!("closed"),
                "Hamster couldn't merge this change: It was closed. Open it to see why",
                false,
            ),
            (
                json!("pending"),
                "Hamster couldn't merge this change: It's waiting for approval again. Open it to see why",
                false,
            ),
            (
                json!(null),
                "Hamster couldn't confirm the merge. Check the change",
                false,
            ),
        ] {
            assert_eq!(
                said(json!({"changeId": "submission:1", "state": state}), true),
                (format!("{words}: https://h/c/1"), done)
            );
        }
        assert_eq!(
            said(json!({}), true).0,
            "Hamster couldn't confirm the merge. Check the change: https://h/c/1"
        );
        assert_eq!(
            said(json!({"state": "rejected"}), false),
            ("Rejected: https://h/c/1".to_owned(), true)
        );
    }

    #[test]
    fn a_reject_says_reject_in_its_form_and_its_refusals() {
        let review = Form {
            user: "U1".into(),
            connection: Uuid::nil(),
            request: Request::ReviewChange {
                project: Uuid::nil(),
                change: "submission:1".into(),
                head: "abc".into(),
                base: None,
                approve: false,
                source: None,
            },
        };
        let view = review_modal(review, false, "Greet the reviewer", "https://h/c/1").unwrap();
        assert_eq!(view["title"]["text"], "Reject change");
        assert_eq!(view["submit"]["text"], "Reject");
        assert_eq!(
            view["blocks"][1]["elements"][0]["text"],
            "This closes the change without merging it."
        );
        for (error, expected) in [
            (
                AppError::Conflict("A newer commit was pushed.".into()),
                "Hamster couldn't reject this change: A newer commit was pushed. Open it to see why: https://h/c/1",
            ),
            (
                AppError::Forbidden,
                "Hamster couldn't reject this change. Check your access: https://h/c/1",
            ),
        ] {
            assert_eq!(
                review_outcome(&Err(error), false, "https://h/c/1").unwrap(),
                (expected.to_owned(), false)
            );
        }
    }

    #[test]
    fn a_loop_in_does_not_read_as_a_mention() {
        let form = Form {
            user: "U1".into(),
            connection: Uuid::nil(),
            request: Request::ThreadComment {
                project: Uuid::nil(),
                thread: Uuid::nil(),
            },
        };
        let view = mention_modal(
            form,
            "looped you in",
            "Max",
            "You know the tax rules",
            "T",
            "https://h/t",
            Vec::new(),
        )
        .unwrap();
        assert!(view.to_string().contains("*Max* looped you in on"));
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

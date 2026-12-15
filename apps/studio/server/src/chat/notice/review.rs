//! Review belongs to the original delivery message. The button carries only a random
//! reference to the version stored with that message, never the sender's permissions.
use super::{Origin, cut, words};
use crate::{
    AppState,
    agent_access::Grant,
    chat::{Install, audience, slack, worker},
    error::{AppError, AppResult},
    media, source,
    system_mcp::links,
};
use adam_channel_slack::card::{
    ActionsChild, ButtonElement, ButtonStyle, CardChild, CardElement, TextStyle,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub(in crate::chat) const KIND: &str = "delivery_review";
const APPROVE: &str = "delivery_approve";
const REQUEST: &str = "delivery_request_changes";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Version {
    token: Uuid,
    change: String,
    head: String,
    base: Option<String>,
}

impl Version {
    fn matches(&self, detail: &Value, thread: Uuid) -> bool {
        detail["id"] == self.change
            && detail["threadId"] == thread.to_string()
            && detail["headSha"] == self.head
            && detail["baseSha"].as_str() == self.base.as_deref()
            && matches!(detail["state"].as_str(), Some("pending" | "held"))
    }
}

pub(super) struct Review {
    pub version: Version,
    summary: Option<String>,
    image: Option<(String, String)>,
    approve: bool,
    pub notify: bool,
}

fn ready(detail: &Value) -> bool {
    detail["state"] == "pending"
        && detail["heldReason"].is_null()
        && detail["blockers"].as_array().is_some_and(Vec::is_empty)
        && detail["merge"]["clean"] != false
        && matches!(
            detail["evidenceCheck"]["state"].as_str(),
            Some("notRequired" | "attached")
        )
        && detail["files"]
            .as_array()
            .is_some_and(|files| !files.is_empty())
        && words(&detail["repository"]).is_some()
        && words(&detail["baseBranch"]).is_some()
        && (detail["provider"] != "github" || words(&detail["baseSha"]).is_some())
}

fn summary(detail: &Value) -> Option<String> {
    words(&detail["description"])?
        .lines()
        .map(|line| line.trim().trim_start_matches(['#', '>', '-', '*', ' ']))
        .take_while(|line| {
            !line.starts_with("Lessons applied") && !line.starts_with("Not checked here")
        })
        .map(|line| line.strip_prefix("Why:").unwrap_or(line).trim())
        .map(super::sanitize_progress)
        .find(|line| {
            !line.is_empty()
                && !line.eq_ignore_ascii_case("Summary")
                && !line.eq_ignore_ascii_case("What changed")
                && Some(line.as_str()) != words(&detail["title"])
        })
        .map(|line| cut(&line, 280))
}

async fn readers(
    state: &AppState,
    install: &Install,
    origin: &Origin,
    user: &str,
    grant: &Grant,
    thread: Uuid,
    change: &str,
) -> AppResult<bool> {
    let actors = match slack::classify_unfurl_channel(&install.token, &origin.conversation, user)
        .await?
    {
        slack::UnfurlChannel::DirectIm => Some(vec![grant.actor_id]),
        slack::UnfurlChannel::ClosedPrivate => {
            audience::private_linked_actors_verified_closed(state, install, &origin.conversation)
                .await?
        }
        _ => None,
    };
    let Some(actors) = actors.filter(|ids| !ids.is_empty()) else {
        return Ok(false);
    };
    for actor in actors {
        if !audience::reads_all(state, actor, grant.org_id, grant.project_id, &[thread]).await?
            || !source::changes::readable(state, actor, grant.org_id, grant.project_id, change)
                .await?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn screenshot(
    state: &AppState,
    grant: &Grant,
    version: &Version,
) -> AppResult<Option<(String, String)>> {
    // A previous head, a before/after pair or another round's thread photo is not
    // evidence for this version. Delivery labels its working image on upload.
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT m.id,m.caption FROM media_attachments a JOIN media m ON m.id=a.media_id
         WHERE a.target_kind='change' AND a.target_id=$1 AND a.head_sha=$2 AND a.side IS NULL AND a.removed_at IS NULL
           AND m.project_id=$3 AND m.kind='image' AND m.state='ready' AND m.caption LIKE 'Work in progress · %'
         ORDER BY a.attached_at DESC LIMIT 1")
        .bind(&version.change).bind(&version.head).bind(grant.project_id).fetch_optional(&state.pool).await?;
    let Some((id, caption)) = row else {
        return Ok(None);
    };
    Ok(media::issue_member_links(state, grant.id, &[id])
        .await?
        .into_iter()
        .next()
        .map(|link| {
            let url = link.preview_url.unwrap_or(link.url);
            (
                crate::chat::thread_list::for_slack(&crate::chat::public_origin(state), &url),
                caption,
            )
        }))
}

pub(super) async fn load(
    state: &AppState,
    install: &Install,
    origin: &Origin,
    thread: Uuid,
    data: &Value,
) -> AppResult<Option<Review>> {
    let change = &data["sourceChange"];
    let (Some(user), Some(id), Some(head)) = (
        origin.starter.as_deref(),
        words(&change["id"]),
        words(&change["headSha"]),
    ) else {
        return Ok(None);
    };
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1 AND kind='thread'")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await?
            .flatten();
    let Some(project) = project else {
        return Ok(None);
    };
    let worker::FlexpaneGrant::Granted(grant) =
        worker::flexpane_grant_for_project(state, install.id, user, project).await?
    else {
        return Ok(None);
    };
    let detail = source::change_as_member(state, &grant, id).await?;
    let version = Version {
        token: Uuid::new_v4(),
        change: id.into(),
        head: head.into(),
        base: words(&detail["baseSha"]).map(str::to_owned),
    };
    if !version.matches(&detail, thread) {
        return Ok(None);
    }
    let show_content = readers(state, install, origin, user, &grant, thread, id)
        .await
        .unwrap_or(false);
    let image = if show_content {
        screenshot(state, &grant, &version)
            .await
            .unwrap_or_default()
    } else {
        None
    };
    let notify = super::notice_change(data) == "submitted"
        && crate::thread_conversation::operations::reviewers(
            &mut *state.pool.acquire().await?,
            grant.org_id,
            id,
        )
        .await?
        .is_empty();
    Ok(Some(Review {
        version,
        summary: show_content.then(|| summary(&detail)).flatten(),
        image,
        approve: super::notice_change(data) == "submitted" && ready(&detail),
        notify,
    }))
}

impl Review {
    pub(super) fn render(&self, live: &mut CardElement, install: &Install) {
        let mut body = Vec::new();
        if let Some(summary) = &self.summary {
            body.push(CardChild::Text {
                content: install.provider.escape(summary),
                style: TextStyle::Plain,
            });
        }
        if let Some((url, caption)) = &self.image {
            body.push(CardChild::Image {
                url: url.clone(),
                alt: caption.clone(),
            });
        }
        if install.app_version >= slack::MANIFEST_VERSION_ACTIONS {
            let button = |id: &str, label: &str, style| {
                ActionsChild::Button(ButtonElement {
                    id: id.into(),
                    label: label.into(),
                    value: Some(self.version.token.to_string()),
                    style,
                    visible_to: None,
                })
            };
            let mut actions = Vec::new();
            if self.approve {
                actions.push(button(APPROVE, "Approve", Some(ButtonStyle::Primary)));
            }
            actions.push(button(REQUEST, "Request changes", None));
            body.push(CardChild::Actions { children: actions });
        }
        // Put the small link beside the history, leaving the two actions prominent.
        if let [
            _,
            CardChild::Link { url, label },
            CardChild::Text {
                content,
                style: TextStyle::Muted,
            },
        ] = &mut live.children[..]
        {
            *content = format!("<{url}|{label}> · {content}");
            live.children.remove(1);
        }
        live.children.splice(1..1, body);
    }
}

pub(super) async fn point(install: &Install, origin: &Origin, ts: &str) -> AppResult<()> {
    let Some(user) = &origin.starter else {
        return Ok(());
    };
    let link = slack::api::call(
        &install.token,
        "chat.getPermalink",
        json!({"channel":origin.conversation,"message_ts":ts}),
    )
    .await?;
    let url = words(&link["permalink"]).ok_or(AppError::NotFound)?;
    let text = format!("<@{user}> <{url}|Review it here>.");
    slack::api::post_in_thread_raw_mrkdwn(
        &install.token,
        &origin.conversation,
        &origin.thread,
        &text,
    )
    .await
}

use adam_channel_slack::chat_adapter_slack::webhook::{
    SlackBlockActionsPayload, SlackViewSubmissionPayload,
};

#[derive(Serialize, Deserialize)]
struct Interaction {
    user: String,
    channel: String,
    ts: String,
    thread_ts: Option<String>,
    token: Uuid,
    approve: bool,
    // An account relink must invalidate an already open confirmation.
    actor: Option<Uuid>,
    operation: Uuid,
}

pub(in crate::chat) fn click(click: &SlackBlockActionsPayload, action: &str) -> Option<Value> {
    let approve = match action {
        APPROVE => true,
        REQUEST => false,
        _ => return None,
    };
    let interaction = Interaction {
        user: click.user_id.clone(),
        channel: click.channel_id.clone()?,
        ts: click.message_ts.clone()?,
        thread_ts: click.thread_ts.clone(),
        token: click.actions.first()?.value.as_deref()?.parse().ok()?,
        approve,
        actor: None,
        operation: Uuid::new_v4(),
    };
    Some(
        json!({"kind":KIND,"team":click.team_id.as_deref()?, "trigger":words(click.raw.get("trigger_id")?)?, "interaction":interaction}),
    )
}

pub(in crate::chat) fn submission(view: &SlackViewSubmissionPayload) -> Option<(String, Value)> {
    if view.callback_id != KIND {
        return None;
    }
    let request: Interaction = serde_json::from_str(view.private_metadata.as_deref()?).ok()?;
    if request.user != view.user_id || request.actor.is_none() {
        return None;
    }
    let note = view
        .values
        .iter()
        .find(|v| v.block_id == "feedback" && v.action_id == "note")
        .map(|v| v.value.trim());
    Some((
        format!("review:{}", request.operation),
        json!({"kind":KIND, "team":view.team_id.as_deref()?, "interaction":request,"note":note}),
    ))
}

fn plain(text: &str) -> Value {
    json!({"type":"plain_text","text":text})
}

fn notice(text: &str) -> Value {
    json!({"type":"modal","title":plain("Review change"),"close":plain("Close"),
        "blocks":[{"type":"section","text":plain(text)}]})
}

fn modal(request: &Interaction, detail: &Value, url: &str) -> AppResult<Value> {
    let mut blocks = vec![
        json!({"type":"section","text":plain(&cut(words(&detail["title"]).unwrap_or("Review change"),200))}),
    ];
    if let Some(text) = summary(detail) {
        blocks.push(json!({"type":"section","text":plain(&text)}));
    }
    if request.approve {
        let repo = words(&detail["repository"]).ok_or(AppError::NotFound)?;
        let target = words(&detail["baseBranch"]).ok_or(AppError::NotFound)?;
        let scope = format!(
            "Approving will merge this change into {target} in {repo} immediately if all checks still pass."
        );
        blocks.push(json!({"type":"section","text":plain(&scope)}));
        let files = detail["files"].as_array().ok_or(AppError::NotFound)?;
        let paths = files
            .iter()
            .filter_map(|f| words(&f["path"]))
            .take(16)
            .collect::<Vec<_>>();
        let suffix = if paths.len() < files.len() {
            "\nSee the full change for the remaining files."
        } else {
            ""
        };
        let text = format!("Affected files\n{}{}", cut(&paths.join("\n"), 1200), suffix);
        blocks.push(json!({"type":"section","text":plain(&text)}));
    }
    blocks.push(json!({"type":"context","elements":[{"type":"mrkdwn","text":format!("<{url}|Full change>")}]}));
    if !request.approve {
        blocks.push(json!({"type":"input","block_id":"feedback","label":plain("What should change?"),
            "element":{"type":"plain_text_input","action_id":"note","multiline":true,"min_length":1,"max_length":1500}}));
    }
    let label = if request.approve {
        "Approve and merge"
    } else {
        "Request changes"
    };
    Ok(
        json!({"type":"modal","callback_id":KIND,"private_metadata":serde_json::to_string(request).map_err(anyhow::Error::from)?,
        "title":plain(label),"submit":plain(label),"close":plain("Cancel"),"blocks":blocks}),
    )
}

struct Checked {
    grant: Grant,
    thread: Uuid,
    version: Version,
    detail: Value,
}

// The signed Slack payload identifies the person and the exact message. Neither a
// link nor visibility of a button grants approval or thread access.
async fn check(
    state: &AppState,
    install: &Install,
    request: &Interaction,
    team: &str,
) -> AppResult<Checked> {
    let (thread, project, value): (Uuid, Uuid, Value) = sqlx::query_as(
        "SELECT t.resource_id,r.project_id,t.notice_card->'review'
         FROM intelligence_channel_threads t JOIN resources r ON r.id=t.resource_id AND r.org_id=t.org_id
         JOIN chat_installs i ON t.connection_id=i.id AND i.org_id=t.org_id
         WHERE i.id=$1 AND i.workspace_id=$2 AND t.origin_channel=$3 AND t.notice_card->>'ts'=$4
           AND t.notice_card->'review'->>'token'=$5 AND r.kind='thread'
           AND NOT EXISTS (SELECT 1 FROM thread_closures c WHERE c.thread_id=r.id AND c.state='closed')")
        .bind(install.id).bind(team).bind(&request.channel).bind(&request.ts).bind(request.token.to_string())
        .fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let version: Version = serde_json::from_value(value).map_err(anyhow::Error::from)?;
    let worker::FlexpaneGrant::Granted(grant) =
        worker::flexpane_grant_for_project(state, install.id, &request.user, project).await?
    else {
        return Err(AppError::Forbidden);
    };
    if request.actor.is_some_and(|id| id != grant.actor_id)
        || !worker::slack_member_proven(state, install, &grant).await?
    {
        return Err(AppError::Forbidden);
    }
    crate::team_work::in_project(state, &grant, thread).await?;
    state
        .authz
        .check(grant.actor_id, grant.org_id, thread, "read")
        .await?;
    let detail = source::change_as_member(state, &grant, &version.change).await?;
    if !version.matches(&detail, thread) {
        return Err(AppError::NotFound);
    }
    if request.approve {
        if !ready(&detail) {
            return Err(AppError::Conflict("Review the current change.".into()));
        }
        if detail["canApprove"] != true {
            return Err(AppError::Forbidden);
        }
    } else {
        state
            .authz
            .check(grant.actor_id, grant.org_id, thread, "comment")
            .await?;
    }
    Ok(Checked {
        grant,
        thread,
        version,
        detail,
    })
}

async fn submit(
    state: &AppState,
    install: &Install,
    request: &Interaction,
    checked: Checked,
    note: Option<&str>,
) -> AppResult<&'static str> {
    let Checked {
        grant,
        thread,
        version,
        ..
    } = checked;
    if request.approve {
        let receipt = source::approve_as_member(
            state,
            &grant,
            &version.change,
            version.head,
            version.base,
            None,
            request.operation,
        )
        .await?;
        return Ok(match receipt["state"].as_str() {
            Some("merged") => "The change merged.",
            Some("approved") => "The change is approved.",
            _ => "The change did not merge. Check the full change for the latest status.",
        });
    }
    let Some(note) = note.filter(|s| !s.trim().is_empty() && s.chars().count() <= 1500) else {
        return Ok("Enter a short note about what should change.");
    };
    let event = format!("review-{}", request.operation);
    if !worker::attach_slack_media_to_thread(state, install, &grant, thread, &event, note, &[])
        .await?
    {
        return Err(AppError::Forbidden);
    }
    let operation = crate::workspace::comment_operation(grant.actor_id, &format!("slack-{event}"));
    let queued: bool = sqlx::query_scalar(
        "SELECT coalesce(data->>'steering'='true',false) FROM thread_activity
         WHERE org_id=$1 AND thread_id=$2 AND operation_id=$3",
    )
    .bind(grant.org_id)
    .bind(thread)
    .bind(operation)
    .fetch_one(&state.pool)
    .await?;
    Ok(if queued {
        "Your note is on the thread and queued for the running delivery."
    } else {
        "Your note went to the thread only. No delivery was started."
    })
}

fn refusal(error: &AppError) -> &'static str {
    match error {
        AppError::Forbidden | AppError::Unauthorized => {
            "You need a linked account with permission to take this action."
        }
        AppError::Conflict(_) | AppError::NotFound => {
            "This review is no longer available. Check the latest card before continuing."
        }
        _ => "I couldn't confirm the result. Check the full change before trying again.",
    }
}

pub(in crate::chat) async fn handle(
    state: &AppState,
    install: &Install,
    envelope: &Value,
) -> AppResult<bool> {
    let request: Interaction =
        serde_json::from_value(envelope["interaction"].clone()).map_err(anyhow::Error::from)?;
    let team = words(&envelope["team"]).ok_or(AppError::Forbidden)?;
    if let Some(trigger) = words(&envelope["trigger"]) {
        // Open before the trigger expires. Reading a live diff can outlast Slack's three seconds.
        let opened = slack::api::call(
            &install.token,
            "views.open",
            json!({"trigger_id":trigger,"view":notice("Checking this change…")}),
        )
        .await?;
        let view_id = words(&opened["view"]["id"]).ok_or(AppError::NotFound)?;
        let view = match check(state, install, &request, team).await {
            Ok(checked) => {
                let url = links::change(
                    state.config.origin(),
                    checked.grant.project_id,
                    &checked.version.change,
                );
                let bound = Interaction {
                    actor: Some(checked.grant.actor_id),
                    ..request
                };
                modal(&bound, &checked.detail, &url)?
            }
            Err(error) => notice(refusal(&error)),
        };
        slack::api::call(
            &install.token,
            "views.update",
            json!({"view_id":view_id,"view":view}),
        )
        .await?;
    } else if request.actor.is_some() {
        let outcome = match check(state, install, &request, team).await {
            Ok(checked) => {
                submit(state, install, &request, checked, words(&envelope["note"])).await
            }
            Err(error) => Err(error),
        };
        let text = outcome.unwrap_or_else(|error| {
            tracing::warn!(%error,"delivery review was not confirmed");
            refusal(&error)
        });
        // A failed private receipt must not replay a completed review.
        if let Err(error) = slack::api::post_private(
            &install.token,
            &request.channel,
            &request.user,
            request.thread_ts.as_deref(),
            text,
        )
        .await
        {
            tracing::warn!(%error,"delivery review receipt not shown");
        }
    }
    Ok(true)
}

#[cfg(test)]
pub(super) fn fixture() -> Review {
    Review {
        version: Version {
            token: Uuid::new_v4(),
            change: "chg-1".into(),
            head: "abc1234567890def".into(),
            base: None,
        },
        summary: Some("Load the soundfont before playing the first note.".into()),
        image: Some((
            "https://example.com/preview".into(),
            "Work in progress · Piano keys".into(),
        )),
        approve: true,
        notify: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detail(thread: Uuid) -> Value {
        json!({"state":"pending","id":"chg-1","threadId":thread,"headSha":"abc1234567890def",
            "title":"CSV export","description":"## Summary\n> Why: Stream rows instead of buffering the file.\nTests passed.",
            "repository":"demo","baseBranch":"main","blockers":[],"files":[{"path":"export.rs","additions":223}],
            "evidenceCheck":{"state":"attached"}})
    }

    #[test]
    fn blocked_or_outdated_changes_cannot_be_approved() {
        let thread = Uuid::new_v4();
        let detail = detail(thread);
        let version = fixture().version;
        assert!(version.matches(&detail, thread) && ready(&detail));
        assert!(!version.matches(&detail, Uuid::new_v4()));
        for (field, value) in [
            ("headSha", json!("moved")),
            ("baseSha", json!("new")),
            ("state", json!("merged")),
        ] {
            let mut other = detail.clone();
            other[field] = value;
            assert!(!version.matches(&other, thread));
        }
        for (field, value) in [
            ("state", json!("held")),
            ("blockers", json!(["Waiting"])),
            ("evidenceCheck", json!({"state":"missing"})),
            ("merge", json!({"clean":false})),
        ] {
            let mut other = detail.clone();
            other[field] = value;
            assert!(!ready(&other));
        }
    }

    fn parse(value: Value) -> Option<(String, Value)> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &value.to_string())
            .finish();
        slack::action(body.as_bytes())
    }

    #[test]
    fn private_review_binds_the_click_and_submission_to_one_person_and_operation() {
        let detail = detail(Uuid::new_v4());
        for action in [APPROVE, REQUEST] {
            let click = json!({"type":"block_actions","user":{"id":"U1"},"team":{"id":"T1"},"channel":{"id":"C1"},
                "message":{"ts":"3.000100"},"trigger_id":"trigger","actions":[{"action_id":action,"action_ts":"4.1","type":"button","value":Uuid::new_v4()}]});
            let (_, event) = parse(click).unwrap();
            assert!(worker::is_fast_event(&event));
            let mut request: Interaction =
                serde_json::from_value(event["interaction"].clone()).unwrap();
            assert_eq!(request.approve, action == APPROVE);
            request.actor = Some(Uuid::new_v4());
            let mut view = modal(&request, &detail, "https://example.com/change").unwrap();
            let text = view["blocks"].to_string();
            assert!(
                text.contains("Stream rows") && !text.contains("Why:") && !text.contains("223")
            );
            if request.approve {
                assert!(
                    text.contains("export.rs") && text.contains("main") && text.contains("demo")
                );
            } else {
                assert!(text.contains("plain_text_input"));
                view["state"] = json!({"values":{"feedback":{"note":{"type":"plain_text_input","value":"  Keep the header  "}}}});
            }
            let mut payload =
                json!({"type":"view_submission","team":{"id":"T1"},"user":{"id":"U1"},"view":view});
            let (key, submitted) = parse(payload.clone()).unwrap();
            assert_eq!(key, format!("review:{}", request.operation));
            assert_eq!(
                submitted["interaction"]["token"],
                event["interaction"]["token"]
            );
            if !request.approve {
                assert_eq!(submitted["note"], "Keep the header");
            }
            payload["user"]["id"] = json!("U2");
            assert!(parse(payload).is_none());
        }
    }
}

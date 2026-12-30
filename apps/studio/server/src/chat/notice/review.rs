//! Review belongs to the original delivery message. The button carries only a random
//! reference to the version stored with that message, never the sender's permissions.
use super::{CardState, Origin, cut, words};
use crate::{
    AppState,
    agent_access::Grant,
    chat::{Install, audience, slack, worker},
    error::{AppError, AppResult},
    media, source,
    system_mcp::links,
};
use adam_channel_slack::card::{
    ActionsChild, ButtonElement, ButtonStyle, CardChild, CardElement, LinkButtonElement, TextStyle,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

pub(in crate::chat) const KIND: &str = "delivery_review";
pub(super) const APPROVE: &str = "delivery_approve";
pub(super) const REQUEST: &str = "delivery_request_changes";
/// Said before a change's link when nothing tells whether its merge went through. Slack Home
/// says the same.
pub(in crate::chat) const MERGE_UNCONFIRMED: &str =
    "Hamster couldn't confirm the merge. Check the change";
const STOP: &str = "delivery_stop";
const RETRY: &str = "delivery_retry";
const SUBMIT: &str = "delivery_submit";
pub(in crate::chat) const CLOSE: &str = "delivery_close_thread";
const REOPEN: &str = "delivery_reopen_thread";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Version {
    pub(super) token: Uuid,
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
    pub(super) summary: Option<String>,
    image: Option<(String, String)>,
    pub(super) verdict: Option<crate::chat::card_render::verdict::Message>,
    /// The reviewer may approve this version, which merges it.
    pub(super) approve: bool,
    /// The person who started the delivery must review it: nobody else was asked.
    pub notify: bool,
    pub(super) title: String,
    /// The change in Hamster, linked directly.
    pub(super) url: Option<String>,
    pub(super) evidence: &'static str,
    pub(super) size: String,
}

pub(in crate::chat) fn ready(detail: &Value) -> bool {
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

pub(in crate::chat) async fn readers(
    state: &AppState,
    install: &Install,
    conversation: &str,
    user: &str,
    grant: &Grant,
    thread: Uuid,
    change: &str,
) -> AppResult<bool> {
    let actors = match slack::classify_unfurl_channel(&install.token, conversation, user).await? {
        slack::UnfurlChannel::DirectIm => Some(vec![grant.actor_id]),
        slack::UnfurlChannel::ClosedPrivate => {
            audience::private_linked_actors_verified_closed(state, install, conversation).await?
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

pub(in crate::chat) async fn screenshot(
    state: &AppState,
    grant: &Grant,
    change: &str,
    head: &str,
    show_after: bool,
) -> AppResult<Option<(String, String)>> {
    // Only this head's delivery image or its after screenshot. Never show a
    // before shot or an image from a different revision as evidence.
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT m.id,m.caption FROM media_attachments a JOIN media m ON m.id=a.media_id
         WHERE a.target_kind='change' AND a.target_id=$1 AND a.head_sha=$2 AND a.removed_at IS NULL
           AND m.project_id=$3 AND m.kind='image' AND m.state='ready'
           AND ((a.side IS NULL AND m.caption LIKE 'Work in progress · %') OR ($4 AND a.side='after'))
         ORDER BY a.side DESC NULLS LAST, a.attached_at DESC LIMIT 1")
        .bind(change).bind(head).bind(grant.project_id).bind(show_after).fetch_optional(&state.pool).await?;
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
    let show_content = readers(
        state,
        install,
        &origin.conversation,
        user,
        &grant,
        thread,
        id,
    )
    .await
    .unwrap_or(false);
    let image = if show_content {
        screenshot(
            state,
            &grant,
            id,
            head,
            detail["verdict"]["verdict"] == "failed",
        )
        .await
        .unwrap_or_default()
    } else {
        None
    };
    // Only the starter is named, and only when they can act on it and nobody else was asked.
    let notify = super::notice_change(data) == "submitted"
        && detail["state"] == "pending"
        && (detail["canReview"] == true || detail["canApprove"] == true)
        && crate::thread_conversation::operations::reviewers(
            &mut *state.pool.acquire().await?,
            grant.org_id,
            id,
        )
        .await?
        .is_empty();
    let verdict = if show_content && install.app_version >= slack::MANIFEST_VERSION_ACTIONS {
        crate::chat::card_render::verdict::message(
            &crate::chat::public_origin(state),
            project,
            thread,
            &detail,
            image.as_ref(),
        )
    } else {
        None
    };
    Ok(Some(Review {
        version,
        verdict,
        summary: show_content.then(|| summary(&detail)).flatten(),
        image,
        approve: super::notice_change(data) == "submitted"
            && ready(&detail)
            && detail["canApprove"] == true,
        notify,
        title: words(&detail["title"])
            .or_else(|| words(&detail["threadTitle"]))
            .unwrap_or("Change")
            .to_owned(),
        url: Some(links::change(state.config.origin(), project, id)),
        evidence: super::review_ask::evidence(&detail),
        size: super::review_ask::size(&detail),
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
        if self.verdict.is_none()
            && let Some((url, caption)) = &self.image
        {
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
                actions.push(button(
                    APPROVE,
                    "Approve and merge",
                    Some(ButtonStyle::Primary),
                ));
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

use adam_channel_slack::chat_adapter_slack::webhook::{
    SlackBlockActionsPayload, SlackViewSubmissionPayload,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LifecycleAction {
    Stop,
    Retry,
    Submit,
    Close,
    Reopen,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LifecycleState {
    pub token: Uuid,
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<Uuid>,
    #[serde(default)]
    pub closed: bool,
}

impl LifecycleState {
    fn from_data(stage: &str, data: &Value, delivery_id: Option<Uuid>, closed: bool) -> Self {
        let sc = &data["sourceChange"];
        Self {
            token: Uuid::new_v4(),
            stage: stage.to_owned(),
            title: words(&data["title"]).map(str::to_owned),
            repository: words(&data["repository"]).map(str::to_owned),
            studio_url: words(&data["studioUrl"]).map(str::to_owned),
            change_id: words(&sc["id"]).map(str::to_owned),
            change_title: words(&sc["title"]).map(str::to_owned),
            change_url: words(&sc["studioUrl"]).map(str::to_owned),
            head_sha: words(&sc["headSha"]).map(str::to_owned),
            delivery_id,
            closed,
        }
    }

    fn to_event_data(&self, change: &str, progress: Option<&str>) -> Value {
        let mut sc = serde_json::Map::new();
        if let Some(id) = &self.change_id {
            sc.insert("id".into(), json!(id));
        }
        if let Some(title) = &self.change_title {
            sc.insert("title".into(), json!(title));
        }
        if let Some(url) = &self.change_url {
            sc.insert("studioUrl".into(), json!(url));
        }
        if let Some(head) = &self.head_sha {
            sc.insert("headSha".into(), json!(head));
        }
        let mut data = serde_json::Map::new();
        data.insert("change".into(), json!(change));
        if let Some(title) = &self.title {
            data.insert("title".into(), json!(title));
        }
        if let Some(repo) = &self.repository {
            data.insert("repository".into(), json!(repo));
        }
        if let Some(url) = &self.studio_url {
            data.insert("studioUrl".into(), json!(url));
        }
        if let Some(text) = progress {
            data.insert("progress".into(), json!(text));
        }
        if !sc.is_empty() {
            data.insert("sourceChange".into(), Value::Object(sc));
        }
        Value::Object(data)
    }
}

pub(super) struct Controls {
    pub state: LifecycleState,
    pub action: LifecycleAction,
}

pub(super) fn has_controls(change: &str) -> bool {
    matches!(
        change,
        "started"
            | "progress"
            | "answered"
            | "blocked"
            | "failed"
            | "available"
            | "completed"
            | "merged"
            | "stopped"
            | "rejected"
            | "closed"
            | "reopened"
    )
}

async fn retryable_delivery_id(
    pool: &sqlx::PgPool,
    thread: Uuid,
    change: &str,
) -> AppResult<Option<Uuid>> {
    let query = if change == "failed" {
        "SELECT id FROM team_deliveries \
         WHERE thread_id=$1 AND state<>'withdrawn' \
           AND (state IN ('delivered','queued','exhausted') \
                OR (state='blocked' AND failure_code='authority_or_session')) \
         ORDER BY sequence DESC LIMIT 1"
    } else {
        "SELECT id FROM team_deliveries \
         WHERE thread_id=$1 \
           AND (state='exhausted' OR (state='blocked' AND failure_code='authority_or_session')) \
         ORDER BY sequence DESC LIMIT 1"
    };
    Ok(sqlx::query_scalar(query)
        .bind(thread)
        .fetch_optional(pool)
        .await?)
}

pub(in crate::chat) async fn can_close_thread(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<bool> {
    let owner: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM workspace_thread_members WHERE thread_id=$1 AND user_id=$2 AND role='owner')",
    )
    .bind(thread)
    .bind(actor)
    .fetch_one(&state.pool)
    .await?;
    if owner {
        return Ok(true);
    }
    Ok(state
        .authz
        .check(actor, org, project, "manage_access")
        .await
        .is_ok())
}

pub(super) async fn load_controls(
    state: &AppState,
    install: &Install,
    origin: &Origin,
    thread: Uuid,
    change: &str,
    data: &Value,
) -> AppResult<Option<Controls>> {
    if install.app_version < slack::MANIFEST_VERSION_ACTIONS || !has_controls(change) {
        return Ok(None);
    }
    let Some(user) = origin.starter.as_deref() else {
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
    load_controls_for_grant(state, &grant, thread, change, data).await
}

async fn load_controls_for_grant(
    state: &AppState,
    grant: &Grant,
    thread: Uuid,
    change: &str,
    data: &Value,
) -> AppResult<Option<Controls>> {
    match change {
        "started" | "progress" | "answered" => {
            if state
                .authz
                .check(grant.actor_id, grant.org_id, thread, "execute")
                .await
                .is_err()
            {
                return Ok(None);
            }
            Ok(Some(Controls {
                state: LifecycleState::from_data(change, data, None, false),
                action: LifecycleAction::Stop,
            }))
        }
        "blocked" | "failed" => {
            if state
                .authz
                .check(grant.actor_id, grant.org_id, thread, "execute")
                .await
                .is_err()
            {
                return Ok(None);
            }
            let Some(delivery_id) = retryable_delivery_id(&state.pool, thread, change).await?
            else {
                return Ok(None);
            };
            Ok(Some(Controls {
                state: LifecycleState::from_data(change, data, Some(delivery_id), false),
                action: LifecycleAction::Retry,
            }))
        }
        "available" => {
            if words(&data["sourceChange"]["id"]).is_none()
                || words(&data["sourceChange"]["headSha"]).is_none()
            {
                return Ok(None);
            }
            if state
                .authz
                .check(grant.actor_id, grant.org_id, grant.project_id, "git_write")
                .await
                .is_err()
            {
                return Ok(None);
            }
            Ok(Some(Controls {
                state: LifecycleState::from_data(change, data, None, false),
                action: LifecycleAction::Submit,
            }))
        }
        "completed" | "merged" | "stopped" | "rejected" | "closed" | "reopened" => {
            if !can_close_thread(
                state,
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                thread,
            )
            .await?
            {
                return Ok(None);
            }
            let mut conn = state.pool.acquire().await?;
            let closed = crate::workspace::lifecycle::closed_as(&mut conn, thread)
                .await?
                .is_some();
            let action = if closed {
                LifecycleAction::Reopen
            } else {
                LifecycleAction::Close
            };
            Ok(Some(Controls {
                state: LifecycleState::from_data(change, data, None, closed),
                action,
            }))
        }
        _ => Ok(None),
    }
}

impl Controls {
    pub(super) fn render(&self, live: &mut CardElement, install: &Install) {
        if install.app_version < slack::MANIFEST_VERSION_ACTIONS {
            return;
        }
        let (id, label, style) = match self.action {
            LifecycleAction::Stop => (STOP, "Stop delivery", None),
            LifecycleAction::Retry => (RETRY, "Retry", Some(ButtonStyle::Primary)),
            LifecycleAction::Submit => (SUBMIT, "Submit for review", Some(ButtonStyle::Primary)),
            LifecycleAction::Close => (CLOSE, "Close thread", None),
            LifecycleAction::Reopen => (REOPEN, "Reopen thread", None),
        };
        let token = self.state.token.to_string();
        let mut actions = vec![if self.action == LifecycleAction::Stop {
            slack::stop_menu(id, label, &token)
        } else {
            ActionsChild::Button(ButtonElement {
                id: id.into(),
                label: label.into(),
                value: Some(token),
                style,
                visible_to: None,
            })
        }];
        // For Retry on blocked/failed, place View thread right beside Retry in one compact row.
        if self.action == LifecycleAction::Retry
            && matches!(
                live.children.get(1),
                Some(CardChild::Link { label, .. }) if label == "View thread"
            )
            && let CardChild::Link { url, label } = live.children.remove(1)
        {
            actions.push(ActionsChild::LinkButton(LinkButtonElement {
                id: None,
                url,
                label,
                style: None,
                visible_to: None,
            }));
            live.children
                .insert(1, CardChild::Actions { children: actions });
            return;
        }
        // Tuck a standalone link into the muted footer so the action row stays compact.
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
        live.children
            .insert(1, CardChild::Actions { children: actions });
    }
}

#[derive(Serialize, Deserialize)]
struct LifecycleInteraction {
    user: String,
    channel: String,
    ts: String,
    thread_ts: Option<String>,
    token: Uuid,
    action: LifecycleAction,
    operation: Uuid,
}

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

/// The thread of a card's Close thread button, and the click as `show_closed` reads it once the
/// close form saved.
pub(in crate::chat) async fn close_click(
    pool: &sqlx::PgPool,
    install: &Install,
    team: &str,
    user: &str,
    raw: &Value,
) -> AppResult<(Uuid, Value)> {
    let text = |value: &Value| words(value).map(str::to_owned).ok_or(AppError::Forbidden);
    let click = LifecycleInteraction {
        user: user.to_owned(),
        channel: text(&raw["channel"]["id"])?,
        ts: text(&raw["message"]["ts"])?,
        thread_ts: words(&raw["message"]["thread_ts"]).map(str::to_owned),
        token: text(&raw["actions"][0]["value"])?
            .parse()
            .map_err(|_| AppError::Forbidden)?,
        action: LifecycleAction::Close,
        operation: Uuid::new_v4(),
    };
    let thread = sqlx::query_scalar(
        "SELECT t.resource_id FROM intelligence_channel_threads t \
         JOIN chat_installs i ON t.connection_id=i.id AND i.org_id=t.org_id \
         WHERE i.id=$1 AND i.workspace_id=$2 AND t.origin_channel=$3 \
           AND t.notice_card->>'ts'=$4 AND t.notice_card->'lifecycle'->>'token'=$5",
    )
    .bind(install.id)
    .bind(team)
    .bind(&click.channel)
    .bind(&click.ts)
    .bind(click.token.to_string())
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound)?;
    Ok((thread, json!(click)))
}

/// Shows on its delivery card that the close form closed the thread.
pub(in crate::chat) async fn show_closed(
    state: &AppState,
    install: &Install,
    team: &str,
    click: Value,
) {
    let shown = async {
        let click = serde_json::from_value(click).map_err(anyhow::Error::from)?;
        execute_lifecycle(state, install, &click, team).await
    }
    .await;
    if let Err(error) = shown {
        tracing::warn!(%error, "delivery card not redrawn after a close");
    }
}

pub(in crate::chat) fn click(click: &SlackBlockActionsPayload, action: &str) -> Option<Value> {
    if let Some(lifecycle) = match action {
        STOP => Some(LifecycleAction::Stop),
        RETRY => Some(LifecycleAction::Retry),
        SUBMIT => Some(LifecycleAction::Submit),
        REOPEN => Some(LifecycleAction::Reopen),
        _ => None,
    } {
        let pressed = click.actions.first()?;
        let token = if lifecycle == LifecycleAction::Stop {
            pressed
                .selected_option_value
                .as_ref()
                .or(pressed.value.as_ref())
        } else {
            pressed.value.as_ref()
        }?;
        let interaction = LifecycleInteraction {
            user: click.user_id.clone(),
            channel: click.channel_id.clone()?,
            ts: click.message_ts.clone()?,
            thread_ts: click.thread_ts.clone(),
            token: token.parse().ok()?,
            action: lifecycle,
            operation: Uuid::new_v4(),
        };
        return Some(json!({
            "kind": KIND,
            "team": click.team_id.as_deref()?,
            "lifecycle": interaction,
        }));
    }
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

fn full_change(url: &str) -> Value {
    json!({"type":"context","elements":[{"type":"mrkdwn","text":format!("<{url}|Full change>")}]})
}

/// Shown instead of the approval form while checks stop the change.
fn waiting(checks: &str, url: &str) -> Value {
    let mut view = notice(checks);
    if let Some(blocks) = view["blocks"].as_array_mut() {
        blocks.push(full_change(url));
    }
    view
}

fn modal(request: &Interaction, detail: &Value, origin: &str, url: &str) -> AppResult<Value> {
    let mut blocks = vec![
        json!({"type":"section","text":plain(&cut(words(&detail["title"]).unwrap_or("Review change"),200))}),
    ];
    if let Some(text) = summary(detail) {
        blocks.push(json!({"type":"section","text":plain(&text)}));
    }
    blocks.extend(crate::chat::card_render::verdict::review_blocks(
        origin, detail,
    ));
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
    blocks.push(full_change(url));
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

/// The checks that alone stop an approval; a member who may not merge hears that instead.
fn stopped_by_checks(detail: &Value) -> AppResult<Option<String>> {
    let wait = &detail["checksWait"];
    if wait.is_object() && wait["canApprove"] != true {
        return Err(AppError::Forbidden);
    }
    Ok(words(&wait["message"]).map(str::to_owned))
}

struct Checked {
    grant: Grant,
    thread: Uuid,
    version: Version,
    detail: Value,
    /// The checks that stop an approval, in the change's own words.
    checks: Option<String>,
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
         WHERE i.id=$1 AND i.workspace_id=$2 AND t.origin_channel=$3 AND $4 IN (t.notice_card->>'ts',t.notice_card->'asked'->>'ts')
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
    let checks = if request.approve {
        stopped_by_checks(&detail)?
    } else {
        None
    };
    if request.approve && checks.is_none() {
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
        checks,
    })
}

/// What the person reads after an approval that returned a change in `state`, and whether the
/// review is decided. Only a state that says nothing about the merge reads as unconfirmed.
fn approval(state: Option<&str>, url: &str) -> (String, bool) {
    match state {
        Some("merged") => ("The change merged.".into(), true),
        Some("approved") => ("The change is approved.".into(), true),
        Some("held" | "rejected" | "closed") => (
            format!("The change did not merge. Check the full change for the latest status: {url}"),
            false,
        ),
        Some("pending") => (
            format!("The change did not merge. It's waiting for approval again: {url}"),
            false,
        ),
        _ => (format!("{MERGE_UNCONFIRMED}: {url}"), false),
    }
}

/// Returns what the person reads, and whether the review is decided: a merge that did not
/// happen or a missing note is not a decision.
async fn submit(
    state: &AppState,
    install: &Install,
    request: &Interaction,
    checked: Checked,
    note: Option<&str>,
    url: &str,
) -> AppResult<(String, bool)> {
    let Checked {
        grant,
        thread,
        version,
        checks,
        ..
    } = checked;
    if request.approve {
        if let Some(checks) = checks {
            let checks = crate::chat::media::escape(&checks);
            return Ok((
                format!("The change did not merge. {checks} See the full change: {url}"),
                false,
            ));
        }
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
        return Ok(approval(receipt["state"].as_str(), url));
    }
    let Some(note) = note.filter(|s| !s.trim().is_empty() && s.chars().count() <= 1500) else {
        return Ok(("Enter a short note about what should change.".into(), false));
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
    let said = if queued {
        "Your note is on the thread and queued for the running delivery."
    } else {
        "Your note went to the thread only. No delivery was started."
    };
    Ok((said.into(), true))
}

/// `url` is the change's link, once the person was shown to be allowed to read it.
fn refusal(error: &AppError, approve: bool, url: Option<&str>) -> String {
    let said = match error {
        AppError::Forbidden
        | AppError::ForbiddenBecause(_)
        | AppError::ThreadMessagePermission {
            message_committed: false,
            ..
        }
        | AppError::Unauthorized => {
            return "You need a linked account with permission to take this action.".into();
        }
        AppError::Conflict(_) | AppError::NotFound => {
            return "This review is no longer available. Check the latest card before continuing."
                .into();
        }
        AppError::ConflictWithRecovery { .. } if approve => {
            "I couldn't approve this change. Open the full change to see why"
        }
        _ if approve && url.is_some() => MERGE_UNCONFIRMED,
        _ => "I couldn't confirm the result. Check the full change before trying again",
    };
    match url {
        Some(url) => format!("{said}: {url}"),
        None => format!("{said}."),
    }
}

fn lifecycle_refusal(error: &AppError) -> &'static str {
    match error {
        AppError::Forbidden | AppError::ForbiddenBecause(_) | AppError::Unauthorized => {
            "You need a linked account with permission to take this action."
        }
        AppError::Conflict(_) | AppError::ConflictWithRecovery { .. } | AppError::NotFound => {
            "This action is no longer available on this card. Check the latest status."
        }
        _ => "I could not confirm that action. Check the thread before trying again.",
    }
}

async fn execute_lifecycle(
    state: &AppState,
    install: &Install,
    request: &LifecycleInteraction,
    team: &str,
) -> AppResult<()> {
    let row = sqlx::query(
        "SELECT t.resource_id, r.project_id, t.thread_key, t.origin_channel, t.origin_thread, \
                t.external, t.notice_card, \
                (SELECT l.external_user_id FROM chat_links l \
                 WHERE l.install_id=t.connection_id AND l.actor_id=t.initiating_actor_id \
                   AND l.revoked_at IS NULL ORDER BY l.created_at DESC LIMIT 1) AS starter \
         FROM intelligence_channel_threads t \
         JOIN resources r ON r.id=t.resource_id AND r.org_id=t.org_id \
         JOIN chat_installs i ON t.connection_id=i.id AND i.org_id=t.org_id \
         WHERE i.id=$1 AND i.workspace_id=$2 AND t.origin_channel=$3 \
           AND t.notice_card->>'ts'=$4 AND t.notice_card->'lifecycle'->>'token'=$5 \
           AND r.kind='thread'",
    )
    .bind(install.id)
    .bind(team)
    .bind(&request.channel)
    .bind(&request.ts)
    .bind(request.token.to_string())
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;

    let thread: Uuid = row.get("resource_id");
    let project: Uuid = row.get("project_id");
    let mut card_state: CardState = row
        .get::<Option<Value>, _>("notice_card")
        .and_then(|value| serde_json::from_value(value).ok())
        .ok_or(AppError::NotFound)?;
    let lifecycle = card_state.lifecycle.clone().ok_or(AppError::NotFound)?;
    if lifecycle.token != request.token {
        return Err(AppError::NotFound);
    }

    let worker::FlexpaneGrant::Granted(grant) =
        worker::flexpane_grant_for_project(state, install.id, &request.user, project).await?
    else {
        return Err(AppError::Forbidden);
    };
    if !worker::slack_member_proven(state, install, &grant).await? {
        return Err(AppError::Forbidden);
    }
    crate::team_work::in_project(state, &grant, thread).await?;
    state
        .authz
        .check(grant.actor_id, grant.org_id, thread, "read")
        .await?;

    let external: bool = row.get("external");
    let conversation: String = row.get("origin_channel");
    let sync_link = if !external {
        super::super::thread_list::ensure_sync_link(
            state,
            install,
            thread,
            Some(&conversation),
            external,
        )
        .await
        .ok()
        .flatten()
    } else {
        None
    };
    let mut origin = Origin {
        delivery: thread,
        first: false,
        install: install.id,
        key: row.get("thread_key"),
        conversation,
        thread: row.get("origin_thread"),
        external,
        starter: row.get("starter"),
        respondents: Vec::new(),
        muted: false,
        review: None,
        controls: None,
        sync_link,
    };
    let now = chrono::Utc::now().timestamp();

    match request.action {
        LifecycleAction::Stop => {
            let mut conn = state.pool.acquire().await?;
            if crate::workspace::lifecycle::closed_as(&mut conn, thread)
                .await?
                .is_some()
            {
                return Err(AppError::Conflict("This thread is closed.".into()));
            }
            drop(conn);
            crate::team_work::external(
                state,
                &grant,
                "team.stop",
                &json!({
                    "threadId": thread,
                    "operationId": format!("slack-stop-{}", request.operation),
                }),
            )
            .await?;
            let mut data = lifecycle.to_event_data("stopped", None);
            data["stoppedBy"] = json!(request.user);
            origin.controls =
                load_controls_for_grant(state, &grant, thread, "stopped", &data).await?;
            let key = worker::bridge_key("stopped", &data);
            super::refresh_from_action(
                &state.pool,
                install,
                &origin,
                "stopped",
                &key,
                &data,
                &mut card_state,
                now,
            )
            .await?;
        }
        LifecycleAction::Retry => {
            let mut conn = state.pool.acquire().await?;
            if crate::workspace::lifecycle::closed_as(&mut conn, thread)
                .await?
                .is_some()
            {
                return Err(AppError::Conflict("This thread is closed.".into()));
            }
            drop(conn);
            let delivery_id = match lifecycle.delivery_id {
                Some(id) => id,
                None => retryable_delivery_id(&state.pool, thread, &lifecycle.stage)
                    .await?
                    .ok_or(AppError::NotFound)?,
            };
            crate::team_work::external(
                state,
                &grant,
                "team.retry",
                &json!({
                    "threadId": thread,
                    "deliveryId": delivery_id,
                    "operationId": format!("slack-retry-{}", request.operation),
                }),
            )
            .await?;
            let data = lifecycle.to_event_data("started", Some("Retrying delivery…"));
            origin.controls =
                load_controls_for_grant(state, &grant, thread, "started", &data).await?;
            let key = format!("retry:{}", request.operation);
            super::refresh_from_action(
                &state.pool,
                install,
                &origin,
                "started",
                &key,
                &data,
                &mut card_state,
                now,
            )
            .await?;
        }
        LifecycleAction::Submit => {
            let mut conn = state.pool.acquire().await?;
            if crate::workspace::lifecycle::closed_as(&mut conn, thread)
                .await?
                .is_some()
            {
                return Err(AppError::Conflict("This thread is closed.".into()));
            }
            drop(conn);
            let (Some(change_id), Some(head_sha)) =
                (lifecycle.change_id.clone(), lifecycle.head_sha.clone())
            else {
                return Err(AppError::NotFound);
            };
            state
                .authz
                .check(grant.actor_id, grant.org_id, project, "git_write")
                .await?;
            let current = source::change_as_member(state, &grant, &change_id).await?;
            if current["state"] != "available" || current["headSha"] != head_sha {
                return Err(AppError::Conflict(
                    "This change has already moved or been submitted.".into(),
                ));
            }
            let receipt = source::changes::submit_as_member(
                state,
                &grant,
                &change_id,
                head_sha.clone(),
                request.operation,
            )
            .await?;
            let submitted_id = words(&receipt["id"]).unwrap_or(&change_id).to_owned();
            let next_stage = if receipt["state"] == "held" {
                "held"
            } else {
                "submitted"
            };
            let mut updated = lifecycle.clone();
            updated.change_id = Some(submitted_id.clone());
            updated.change_url = Some(links::change(
                state.config.origin(),
                grant.project_id,
                &submitted_id,
            ));
            let mut data = updated.to_event_data(next_stage, None);
            if let Some(reason) = words(&receipt["heldReason"]) {
                data["sourceChange"]["heldReason"] = json!(reason);
            }
            origin.review = match load(state, install, &origin, thread, &data).await {
                Ok(review) => review,
                Err(error) => {
                    tracing::warn!(%error, %thread, "delivery review limited to its link");
                    None
                }
            };
            let key = worker::bridge_key(next_stage, &data);
            super::refresh_from_action(
                &state.pool,
                install,
                &origin,
                next_stage,
                &key,
                &data,
                &mut card_state,
                now,
            )
            .await?;
        }
        LifecycleAction::Close => {
            // The close form (`slack/views/close.rs`) closed the thread; the card shows it.
            let mut conn = state.pool.acquire().await?;
            let reason = crate::workspace::lifecycle::closed_as(&mut conn, thread)
                .await?
                .ok_or_else(|| AppError::Conflict("This thread is open.".into()))?;
            drop(conn);
            let mut data = lifecycle.to_event_data("closed", None);
            data["closedAs"] = json!(reason);
            origin.controls =
                load_controls_for_grant(state, &grant, thread, "closed", &data).await?;
            let key = format!("closed:{}", request.operation);
            super::refresh_from_action(
                &state.pool,
                install,
                &origin,
                "closed",
                &key,
                &data,
                &mut card_state,
                now,
            )
            .await?;
        }
        LifecycleAction::Reopen => {
            let mut tx = state.pool.begin().await?;
            crate::workspace::lifecycle::reopen_in_tx(
                state,
                &mut tx,
                grant.org_id,
                grant.actor_id,
                thread,
                &format!("slack-reopen-{}", request.operation),
                &json!({"reason": "Reopened from Slack"}),
            )
            .await?;
            tx.commit().await?;
            crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
            let data = lifecycle.to_event_data("reopened", None);
            origin.controls =
                load_controls_for_grant(state, &grant, thread, "reopened", &data).await?;
            let key = format!("reopened:{}", request.operation);
            super::refresh_from_action(
                &state.pool,
                install,
                &origin,
                "reopened",
                &key,
                &data,
                &mut card_state,
                now,
            )
            .await?;
        }
    }
    Ok(())
}

async fn handle_lifecycle(
    state: &AppState,
    install: &Install,
    envelope: &Value,
) -> AppResult<bool> {
    let request: LifecycleInteraction =
        serde_json::from_value(envelope["lifecycle"].clone()).map_err(anyhow::Error::from)?;
    let team = words(&envelope["team"]).ok_or(AppError::Forbidden)?;
    if let Err(error) = execute_lifecycle(state, install, &request, team).await {
        tracing::warn!(%error, action = ?request.action, "delivery lifecycle action refused");
        if let Err(notify_err) = slack::api::post_private(
            &install.token,
            &request.channel,
            &request.user,
            request.thread_ts.as_deref(),
            lifecycle_refusal(&error),
        )
        .await
        {
            tracing::warn!(%notify_err, "delivery lifecycle refusal not shown");
        }
    }
    Ok(true)
}

/// Once the named reviewer decided from their review message, it keeps one line saying who
/// decided and how, so nobody acts on it twice.
async fn shrink(pool: &sqlx::PgPool, install: &Install, request: &Interaction) -> AppResult<()> {
    let asked: Option<Value> = sqlx::query_scalar(
        "WITH o AS (SELECT connection_id,thread_key,notice_card->'asked' AS asked
           FROM intelligence_channel_threads
           WHERE connection_id=$1 AND origin_channel=$2 AND notice_card->'asked'->>'ts'=$3
             AND notice_card->'asked'->>'review'='true' FOR UPDATE)
         UPDATE intelligence_channel_threads t SET notice_card=t.notice_card-'asked' FROM o
         WHERE t.connection_id=o.connection_id AND t.thread_key=o.thread_key RETURNING o.asked",
    )
    .bind(install.id)
    .bind(&request.channel)
    .bind(&request.ts)
    .fetch_optional(pool)
    .await?;
    let Some(asked) = asked else {
        return Ok(());
    };
    let asked: super::asked::Asked = serde_json::from_value(asked).map_err(anyhow::Error::from)?;
    let line = super::review_ask::decided(install.provider, &asked, request.approve, &request.user);
    let text = if request.approve {
        "Approved."
    } else {
        "Changes requested."
    };
    install
        .provider
        .update_card(
            install,
            &request.channel,
            &asked.ts,
            slack::card_blocks(&line, install.app_version),
            text,
        )
        .await?;
    Ok(())
}

pub(in crate::chat) async fn handle(
    state: &AppState,
    install: &Install,
    envelope: &Value,
) -> AppResult<bool> {
    if envelope.get("lifecycle").is_some() {
        return handle_lifecycle(state, install, envelope).await;
    }
    let request: Interaction =
        serde_json::from_value(envelope["interaction"].clone()).map_err(anyhow::Error::from)?;
    let team = words(&envelope["team"]).ok_or(AppError::Forbidden)?;
    if let Some(trigger) = words(&envelope["trigger"]) {
        // Open before the trigger expires. Fast-fail avoids 30s 429 retries outlasting Slack's 3s window.
        let Some(view_id) =
            slack::api::views_open_id(&install.token, trigger, notice("Checking this change…"))
                .await?
        else {
            return Ok(true);
        };
        let view = match check(state, install, &request, team).await {
            Ok(checked) => {
                let url = links::change(
                    state.config.origin(),
                    checked.grant.project_id,
                    &checked.version.change,
                );
                if let Some(checks) = &checked.checks {
                    waiting(checks, &url)
                } else {
                    let bound = Interaction {
                        actor: Some(checked.grant.actor_id),
                        ..request
                    };
                    modal(&bound, &checked.detail, state.config.origin(), &url)?
                }
            }
            Err(error) => notice(&refusal(&error, request.approve, None)),
        };
        slack::api::views_update(&install.token, &view_id, view).await?;
    } else if request.actor.is_some() {
        let mut url = None;
        let outcome = match check(state, install, &request, team).await {
            Ok(checked) => {
                let url = url.insert(links::change(
                    state.config.origin(),
                    checked.grant.project_id,
                    &checked.version.change,
                ));
                let note = words(&envelope["note"]);
                submit(state, install, &request, checked, note, url).await
            }
            Err(error) => Err(error),
        };
        let (text, decided) = outcome.unwrap_or_else(|error| {
            tracing::warn!(%error,"delivery review was not confirmed");
            (refusal(&error, request.approve, url.as_deref()), false)
        });
        if decided && let Err(error) = shrink(&state.pool, install, &request).await {
            tracing::warn!(%error, "decided review message kept its actions");
        }
        // A failed private receipt must not replay a completed review.
        if let Err(error) = slack::api::post_private(
            &install.token,
            &request.channel,
            &request.user,
            request.thread_ts.as_deref(),
            &text,
        )
        .await
        {
            tracing::warn!(%error,"delivery review receipt not shown");
        }
    }
    Ok(true)
}

/// Shrinks the review message `ts` as if `user` decided there.
#[cfg(test)]
pub(super) async fn decide_for_test(
    pool: &sqlx::PgPool,
    install: &Install,
    channel: &str,
    ts: &str,
    user: &str,
    approve: bool,
) -> AppResult<()> {
    let request = Interaction {
        user: user.into(),
        channel: channel.into(),
        ts: ts.into(),
        thread_ts: None,
        token: Uuid::new_v4(),
        approve,
        actor: None,
        operation: Uuid::new_v4(),
    };
    shrink(pool, install, &request).await
}

#[cfg(test)]
pub(super) fn fixture() -> Review {
    Review {
        verdict: None,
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
        title: "Load the soundfont first".into(),
        url: Some("https://example.test/change".into()),
        evidence: "Evidence attached.",
        size: "2 files, +12 −3.".into(),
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
            let mut view = modal(
                &request,
                &detail,
                "https://example.com",
                "https://example.com/change",
            )
            .unwrap();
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

    #[test]
    fn lifecycle_buttons_parse_as_fast_events_and_render_without_quote_indents() {
        let install = Install {
            id: Uuid::new_v4(),
            provider: crate::chat::Provider::Slack,
            app_user_id: "UBOT".into(),
            token: "xoxb-test".into(),
            app_version: slack::MANIFEST_VERSION_ACTIONS,
            managed: true,
        };
        let cases = [
            (STOP, LifecycleAction::Stop, "started", "Stop delivery"),
            (RETRY, LifecycleAction::Retry, "blocked", "Retry"),
            (
                SUBMIT,
                LifecycleAction::Submit,
                "available",
                "Submit for review",
            ),
            (CLOSE, LifecycleAction::Close, "completed", "Close thread"),
            (REOPEN, LifecycleAction::Reopen, "stopped", "Reopen thread"),
        ];
        for (action_id, expected_action, stage_name, expected_label) in cases {
            let token = Uuid::new_v4();
            let click = json!({
                "type": "block_actions",
                "user": {"id": "U1"},
                "team": {"id": "T1"},
                "channel": {"id": "C1"},
                "message": {"ts": "3.000100"},
                "actions": [{"action_id": action_id, "action_ts": "4.1", "type": "button", "value": token}]
            });
            let mut click = click;
            if expected_action == LifecycleAction::Stop {
                click["actions"][0] = json!({"action_id":action_id, "action_ts":"4.1",
                    "type":"static_select", "selected_option":{"value":token}});
            }
            let (_, event) = parse(click).expect("lifecycle click must parse");
            if expected_action == LifecycleAction::Close {
                // Close opens a form that asks for the reason.
                assert_eq!(event["kind"], slack::views::INTERACTION);
                assert_eq!(event["action"], CLOSE);
            } else {
                assert!(worker::is_fast_event(&event));
                let parsed: LifecycleInteraction =
                    serde_json::from_value(event["lifecycle"].clone()).unwrap();
                assert_eq!(parsed.action, expected_action);
                assert_eq!(parsed.token, token);
            }

            let data = if stage_name == "blocked" {
                json!({
                    "change": stage_name,
                    "title": "Fix export pipeline",
                    "studioUrl": "https://foundry.tryhamster.com/threads/1",
                })
            } else {
                json!({
                    "change": stage_name,
                    "title": "Fix export pipeline",
                    "repository": "oss-system",
                    "studioUrl": "https://foundry.tryhamster.com/threads/1",
                    "sourceChange": {
                        "id": "thread:1:2",
                        "title": "Stream CSV rows",
                        "headSha": "4e19a603c097ce77290ceaa8d8c2f53a7abb84ff",
                        "studioUrl": "https://foundry.tryhamster.com/changes/1"
                    }
                })
            };
            let mut state = CardState::default();
            state.record(stage_name, &format!("{stage_name}::"), &data, 1_700_000_000);
            let mut live = super::super::card(
                crate::chat::Provider::Slack,
                stage_name,
                &data,
                &state,
                Some("U1"),
                false,
            );
            let controls = Controls {
                state: LifecycleState::from_data(
                    stage_name,
                    &data,
                    (expected_action == LifecycleAction::Retry).then(Uuid::new_v4),
                    expected_action == LifecycleAction::Reopen,
                ),
                action: expected_action,
            };
            controls.render(&mut live, &install);
            let blocks = slack::card_blocks(&live, install.app_version);
            assert!(blocks.len() <= 3, "compact card: {blocks:?}");
            assert_eq!(
                slack::markdown::find_quote_indent(&json!({"blocks": blocks})),
                None,
                "lifecycle card must never emit quote indents: {blocks:?}"
            );
            let serialized = serde_json::to_string(&blocks).unwrap();
            assert!(serialized.contains(expected_label), "{serialized}");
            if expected_action == LifecycleAction::Stop {
                let menu = &blocks[1]["elements"][0];
                assert_eq!(menu["type"], "static_select");
                assert_eq!(menu["placeholder"]["text"], "More actions");
                assert_eq!(
                    menu["options"][0]["value"],
                    controls.state.token.to_string()
                );
                assert!(menu.get("style").is_none());
            }
            if expected_action == LifecycleAction::Retry {
                assert_eq!(blocks[1]["type"], "actions");
                let elements = blocks[1]["elements"].as_array().unwrap();
                assert_eq!(elements.len(), 2, "Retry right next to View thread");
                assert_eq!(elements[0]["text"]["text"], "Retry");
                assert_eq!(elements[1]["text"]["text"], "View thread");
                assert_eq!(
                    elements[1]["url"],
                    "https://foundry.tryhamster.com/threads/1"
                );
            }
        }
    }

    #[test]
    fn an_approval_says_what_its_returned_state_says() {
        let held =
            "The change did not merge. Check the full change for the latest status: https://h/c/1";
        let unclear = "Hamster couldn't confirm the merge. Check the change: https://h/c/1";
        for (state, said, decided) in [
            (Some("merged"), "The change merged.", true),
            (Some("approved"), "The change is approved.", true),
            (Some("held"), held, false),
            (Some("rejected"), held, false),
            (Some("closed"), held, false),
            (
                Some("pending"),
                "The change did not merge. It's waiting for approval again: https://h/c/1",
                false,
            ),
            (Some("draft"), unclear, false),
            (None, unclear, false),
        ] {
            assert_eq!(
                approval(state, "https://h/c/1"),
                (said.to_owned(), decided),
                "{state:?}"
            );
        }
    }

    #[test]
    fn a_refusal_links_the_change_only_once_the_person_was_shown_to_read_it() {
        const DENIED: &str = "You need a linked account with permission to take this action.";
        const GONE: &str =
            "This review is no longer available. Check the latest card before continuing.";
        const RESULT: &str =
            "I couldn't confirm the result. Check the full change before trying again";
        let conflict = || AppError::Conflict("Source changed.".into());
        let contract = || AppError::ConflictWithRecovery {
            message: "The contract must pass.".into(),
            recovery: "Run it again.".into(),
        };
        let broken = || AppError::from(anyhow::anyhow!("db"));
        let because = || AppError::ForbiddenBecause("Ask an admin.".into());
        let note = || AppError::ThreadMessagePermission {
            permission: None,
            message_committed: false,
        };
        let linked = |said: &str| format!("{said}: https://h/c/1");
        let plain = |said: &str| format!("{said}.");
        for (error, approve, checked, said) in [
            (AppError::Forbidden, true, true, DENIED.to_owned()),
            (AppError::Forbidden, true, false, DENIED.to_owned()),
            (because(), true, true, DENIED.to_owned()),
            (note(), false, true, DENIED.to_owned()),
            (AppError::NotFound, true, true, GONE.to_owned()),
            (AppError::NotFound, true, false, GONE.to_owned()),
            (conflict(), true, false, GONE.to_owned()),
            (conflict(), false, true, GONE.to_owned()),
            (
                contract(),
                true,
                true,
                linked("I couldn't approve this change. Open the full change to see why"),
            ),
            (broken(), true, true, linked(MERGE_UNCONFIRMED)),
            (broken(), true, false, plain(RESULT)),
            (broken(), false, true, linked(RESULT)),
            (broken(), false, false, plain(RESULT)),
        ] {
            let url = checked.then_some("https://h/c/1");
            assert_eq!(refusal(&error, approve, url), said, "{error:?} {approve}");
        }
    }

    #[test]
    fn a_change_its_checks_stop_opens_with_its_link() {
        let view = waiting("Waiting for build.", "https://h/c/1");
        assert_eq!(view["blocks"][0]["text"]["text"], "Waiting for build.");
        assert_eq!(
            view["blocks"][1]["elements"][0]["text"],
            "<https://h/c/1|Full change>"
        );
        assert!(view["submit"].is_null(), "nothing to approve yet");
    }

    #[test]
    fn checks_stop_an_approval_only_for_a_member_who_may_merge() {
        let detail =
            |can| json!({"checksWait":{"message":"Checks failed: build.","canApprove":can}});
        assert_eq!(
            stopped_by_checks(&detail(true)).unwrap().as_deref(),
            Some("Checks failed: build.")
        );
        assert!(matches!(
            stopped_by_checks(&detail(false)),
            Err(AppError::Forbidden)
        ));
        assert!(stopped_by_checks(&json!({})).unwrap().is_none());
    }
}

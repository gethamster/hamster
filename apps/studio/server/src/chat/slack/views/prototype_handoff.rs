//! Native Slack `Build prototype` modal and handoff handlers for Chief HTML prototypes: a cloud
//! sandbox delivery (`cloud`) or the member's own local agent (`submit_view`).
//!
//! The button keeps its `hamster_send_prototype_local` action id, so cards posted before this
//! modal offered a cloud build still open it.
//!
//! Enforces fail-closed ACLs on `form()`, `submit_view()` and `cloud::submit_cloud()`:
//! 1. Active project grant (`grant(state, install.id, user, project_id, connection)`),
//! 2. `slack_member_proven` (rejects guests, Slack Connect externals, and deactivated users),
//! 3. `verify_prototype_scope` (`install.org == project.org == item.org && item.project == project_id`),
//! 4. Ready Chief HTML prototype (`Kind::Html`, `State::Ready`, `is_chief_prototype`),
//! 5. Reader or uploader access (`item.uploader == actor || media::can_read(...)`).
use super::*;
use crate::chat::status::Status;
use crate::{
    chat::{audience, thread_list},
    knowledge_files::build,
    media::{self, Kind, State, share_link},
    system_mcp::events::{self, Direct},
    thread_conversation as conversation,
    webhooks::{Delivery, Sender},
    workspace::{self, CreateThread},
};
use sqlx::{Postgres, Transaction};
use std::time::Duration;
use studio_core::PRODUCT_NAME;

mod cloud;
pub(super) use cloud::submit_cloud;
// A chat ask's delivery (team_work) uses the same readiness check, without the approve right.
pub(crate) use cloud::delivery_blocker;

pub(crate) const SEND_PROTOTYPE_LOCAL: &str = "hamster_send_prototype_local";
const NOTE_FIELD: &str = "note";
const NOTE_MAX: usize = 2000;
const DESTINATION_FIELD: &str = "destination";
const BUTTON_LABEL: &str = "Build prototype";
/// One retry after the first attempt, so the member hears the outcome within about 22 seconds.
const DIRECT_RETRY_WAITS: &[Duration] = &[Duration::from_secs(2)];
/// A second send of the same prototype to the same agent this soon after one that did not fail
/// is a double submission: it is not sent again.
const DOUBLE_SUBMIT_SECONDS: f64 = 30.0;

/// Where a submitted `Build prototype` modal sends the prototype.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Destination {
    Cloud,
    Local,
}

/// The destination a submission chose. A modal that offered one destination has no menu; a
/// modal opened before the cloud build existed offered only the local agent.
pub(super) fn destination(values: &Value, cloud: bool, local: bool) -> Option<Destination> {
    match (selection(values, DESTINATION_FIELD), cloud, local) {
        (Some("cloud"), true, _) | (None, true, false) => Some(Destination::Cloud),
        (Some("local"), _, true) | (None, false, true) => Some(Destination::Local),
        _ => None,
    }
}

/// The optional note, or the inline error Slack shows when it is too long.
pub(super) fn note(values: &Value) -> Result<Option<&str>, (&'static str, &'static str)> {
    match word(&values[NOTE_FIELD][NOTE_FIELD]["value"]) {
        Some(text) if text.chars().count() > NOTE_MAX => {
            Err((NOTE_FIELD, "Keep your note under 2,000 characters."))
        }
        note => Ok(note),
    }
}

const NON_MEMBER_NOTICE: &str = "Only full workspace members can build prototypes from Slack.";
const NON_PROTOTYPE_NOTICE: &str =
    "Only HTML prototypes created by Hamster can be built from Slack.";
const NO_ACCESS_NOTICE: &str = "You can't send this prototype. Check your access in Hamster.";
const NO_CREATE_NOTICE: &str = "You need permission to create threads and run work in this project. Ask a project admin for access.";

pub(crate) fn is_send_local_action(key: &str) -> bool {
    key == SEND_PROTOTYPE_LOCAL || key.starts_with("hamster_send_prototype_local:")
}

pub(super) fn handles(key: &str) -> bool {
    is_send_local_action(key)
}

/// Builds a compact Slack Block Kit `Build prototype` button for a Chief HTML prototype.
/// Multi-prototype replies suffix `:1`, `:2` so every button keeps a unique `action_id`.
pub(crate) fn send_local_button(
    idx: usize,
    total: usize,
    project_id: Uuid,
    media_id: Uuid,
    caption: &str,
) -> Value {
    let action_id = if idx == 0 {
        SEND_PROTOTYPE_LOCAL.to_owned()
    } else {
        format!("{SEND_PROTOTYPE_LOCAL}:{idx}")
    };
    let trimmed = caption.trim();
    let label = if total <= 1 || trimmed.is_empty() {
        BUTTON_LABEL.to_owned()
    } else {
        format!("Build: {}", cut(trimmed, 40))
    };
    button(&label, &action_id, &format!("{project_id}:{media_id}"))
}

fn mrkdwn_section(text: &str) -> Value {
    json!({
        "type": "section",
        "text": {
            "type": "mrkdwn",
            "text": system_secret_redact::redact_secrets(&cut(text, 2900))
        }
    })
}

fn update_response(view: Value) -> Response {
    Json(json!({"response_action": "update", "view": view})).into_response()
}

fn thread_url(origin: &str, thread_id: Uuid) -> String {
    format!("{}/threads/{thread_id}", origin.trim_end_matches('/'))
}

fn disconnected_modal(origin: &str, media_id: Uuid) -> Value {
    let agents_url = agents_url(origin);
    json!({
        "type": "modal",
        "title": plain("No local agent connected"),
        "close": plain("Close"),
        "blocks": [
            mrkdwn_section(&format!(
                "No local agent is connected for this project. Connect your local agent in <{agents_url}|Settings → Agents>, then try again."
            )),
            mrkdwn_section(&format!(
                "Meanwhile, <{}|open the prototype in {PRODUCT_NAME}> to review it.",
                prototype_url(origin, media_id)
            )),
        ]
    })
}

/// Where a member opens the prototype in Hamster: sign-in first when needed, then the prototype.
fn prototype_url(origin: &str, media_id: Uuid) -> String {
    format!("{}/api/v1/media/{media_id}", origin.trim_end_matches('/'))
}

fn agents_url(origin: &str) -> String {
    format!("{}/#settings/agents", origin.trim_end_matches('/'))
}

fn context(text: &str) -> Value {
    json!({
        "type": "context",
        "elements": [{"type": "mrkdwn", "text": system_secret_redact::redact_secrets(&cut(text, 2900))}]
    })
}

/// Why a cloud sandbox build cannot start for this member and prototype.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CloudBlock {
    /// The member may not create threads, edit or run work in the project.
    Permission,
    /// The prototype's thread already holds a delivery, which a thread holds at most one of.
    Running(Uuid),
    /// The project's code cannot be checked out, for `gap`. `can_connect` is whether this member
    /// holds [`SourceGap::right`], so the copy names who acts.
    Source { gap: SourceGap, can_connect: bool },
    /// Neither the member's coding subscription nor the hosted model is available.
    Model,
}

/// What the project's stored Source rows show is missing for a cloud build
/// (`source::readiness::build_source`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SourceGap {
    /// No repository is chosen, and the organization has a GitHub installation or none is needed.
    NoRepository,
    /// No repository is chosen, and GitHub is not connected to the organization.
    GitHubNotConnected,
    /// An Our Git repository is chosen, but its connection is not active.
    OurGitInactive,
}

impl SourceGap {
    /// The right that fixes the gap: Merge Git chooses a repository in the project's Source
    /// settings; installing GitHub (`github::flows`) and connecting Our Git with a token
    /// (`source::our_git::enroll`) need Manage organization.
    pub(super) fn right(self) -> &'static str {
        match self {
            Self::NoRepository => "git_merge",
            Self::GitHubNotConnected | Self::OurGitInactive => "manage_org",
        }
    }

    fn who_fixes(self) -> &'static str {
        match self.right() {
            "git_merge" => "a project admin",
            _ => "an organization admin",
        }
    }
}

impl CloudBlock {
    /// Why delivery cannot run, as the thread's held reason stores it.
    pub(crate) fn kind(self) -> crate::team_work::delivery_gate::Block {
        use crate::team_work::delivery_gate::Block;
        match self {
            Self::Permission => Block::Permission,
            Self::Running { .. } => Block::Running,
            Self::Source { .. } => Block::Source,
            Self::Model => Block::Model,
        }
    }

    /// For Block Kit mrkdwn: the modal's blocks.
    fn text(self, origin: &str, project: Uuid) -> String {
        self.render(origin, project, |label, url| format!("<{url}|{label}>"))
    }

    /// For a direct message, which `api::post` sends as Markdown, and a chat reply.
    pub(crate) fn markdown(self, origin: &str, project: Uuid) -> String {
        self.render(origin, project, |label, url| format!("[{label}]({url})"))
    }

    fn render(self, origin: &str, project: Uuid, link: impl Fn(&str, &str) -> String) -> String {
        let origin = origin.trim_end_matches('/');
        match self {
            Self::Permission => "Cloud sandbox builds need permission to create threads and run work in this project. Ask a project admin for access.".to_owned(),
            Self::Running(thread) => format!(
                "This prototype already has a cloud build. {}.",
                link(
                    &format!("Open its thread in {PRODUCT_NAME}"),
                    &thread_url(origin, thread)
                )
            ),
            Self::Source { gap, can_connect } => {
                let settings = crate::source::readiness::settings_url(origin, project);
                let (why, admin_step, member_step) = match gap {
                    SourceGap::NoRepository => (
                        "Cloud sandbox builds need a code repository. This project has none yet.",
                        "Connect a repository",
                        "connect one",
                    ),
                    SourceGap::GitHubNotConnected => (
                        "Cloud sandbox builds need a code repository. GitHub is not connected to this organization, and this project has no repository.",
                        "Connect GitHub and choose a repository",
                        "connect a repository",
                    ),
                    SourceGap::OurGitInactive => (
                        "The project's Our Git connection is not active, so a cloud sandbox cannot check out its code.",
                        "Reconnect it",
                        "reconnect it",
                    ),
                };
                if can_connect {
                    format!("{why} {} in project Source settings.", link(admin_step, &settings))
                } else {
                    format!(
                        "{why} Ask {} to {member_step} in {}.",
                        gap.who_fixes(),
                        link("project Source settings", &settings)
                    )
                }
            }
            Self::Model => format!(
                "Cloud sandbox builds need a coding model. Connect your coding subscription in {}.",
                link(
                    "Settings → Inference",
                    &format!("{origin}/#settings/personal-inference")
                )
            ),
        }
    }
}

/// What a submittable `Build prototype` modal offers, and its blocks.
#[derive(Debug)]
struct Offer {
    cloud: bool,
    local: bool,
    blocks: Vec<Value>,
}

/// The `Build prototype` modal for each readiness state. A cloud build never waits on a local
/// agent, and a local send never waits on cloud setup. `Err` holds the blocks shown when neither
/// can run: why, and what the member can do now ([`unavailable_blocks`]).
#[allow(clippy::too_many_arguments)]
fn offer(
    origin: &str,
    project: Uuid,
    media_id: Uuid,
    title: &str,
    existing: Option<(Uuid, Option<&str>)>,
    cloud: Option<CloudBlock>,
    local: bool,
    share: bool,
) -> Result<Offer, Vec<Value>> {
    let cloud_ready = cloud.is_none();
    if !cloud_ready && !local {
        return Err(unavailable_blocks(origin, project, media_id, cloud, share));
    }
    let escaped_title = super::super::escaped(title);
    let (fresh, reused) = match (cloud_ready, local) {
        (true, true) => (
            "builds it where you choose",
            "builds this prototype where you choose",
        ),
        (true, false) => (
            "starts a cloud sandbox delivery",
            "starts a cloud sandbox delivery there",
        ),
        _ => (
            "queues it for your local agent",
            "queues this prototype for your local agent",
        ),
    };
    let disclosure = match existing {
        Some((thread_id, thread_title)) => {
            let url = thread_url(origin, thread_id);
            let label = thread_title
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| super::super::escaped(&cut(s, 80)))
                .unwrap_or_else(|| "the existing project thread".to_owned());
            format!("*{escaped_title}*\nReuses <{url}|{label}> and {reused}.")
        }
        None => format!(
            "*{escaped_title}*\nAttaches this prototype to a new project thread (visible to project members) and {fresh}."
        ),
    };
    let mut blocks = vec![mrkdwn_section(&disclosure)];
    if cloud_ready && local {
        blocks.push(input(
            "Where to build",
            select(
                DESTINATION_FIELD,
                vec![
                    option("Build in cloud sandbox", "cloud"),
                    option("Send to local agent", "local"),
                ],
                Some("cloud"),
            ),
            false,
        ));
    }
    let note_label = if cloud_ready {
        "Brief or notes for the build"
    } else {
        "Note for your local agent"
    };
    blocks.push(input(
        note_label,
        json!({
            "type": "plain_text_input",
            "action_id": NOTE_FIELD,
            "multiline": true,
            "max_length": NOTE_MAX,
            "placeholder": plain("Optional instructions or focus areas"),
        }),
        true,
    ));
    match cloud {
        Some(block) => blocks.push(context(&format!(
            "Cloud sandbox unavailable: {}",
            block.text(origin, project)
        ))),
        None if !local => blocks.push(context(&format!(
            "To send prototypes to your own coding agent, connect it in <{}|Settings → Agents>.",
            agents_url(origin)
        ))),
        None => {}
    }
    Ok(Offer {
        cloud: cloud_ready,
        local,
        blocks,
    })
}

/// Why neither destination can build the prototype now, then what works without either:
/// sharing it for feedback (`share`: the member created it and the organization allows share
/// links, so the modal submits as the `Share prototype` modal does), or opening it in Hamster.
fn unavailable_blocks(
    origin: &str,
    project: Uuid,
    media_id: Uuid,
    cloud: Option<CloudBlock>,
    share: bool,
) -> Vec<Value> {
    let cloud = cloud
        .unwrap_or(CloudBlock::Permission)
        .text(origin, project);
    let mut blocks = vec![
        mrkdwn_section(&format!("*Cloud sandbox:* {cloud}")),
        mrkdwn_section(&format!(
            "*Local agent:* No local agent is connected for this project. Connect your local agent in <{}|Settings → Agents>.",
            agents_url(origin)
        )),
    ];
    if share {
        blocks.push(mrkdwn_section(&format!(
            "*Do this now:* share the prototype for feedback. People open a share link without a {PRODUCT_NAME} account, and it needs no repository or agent."
        )));
        blocks.push(share::ttl_input());
    } else {
        blocks.push(mrkdwn_section(&format!(
            "*Do this now:* <{}|open the prototype in {PRODUCT_NAME}> to review it with your team.",
            prototype_url(origin, media_id)
        )));
    }
    blocks
}

fn receipt_blocks(
    origin: &str,
    title: &str,
    thread_id: Uuid,
    reused_existing: bool,
    sync_url: Option<&str>,
    destination: Destination,
) -> Vec<Value> {
    let escaped_title = super::super::escaped(title);
    let url = thread_url(origin, thread_id);
    let status = match destination {
        Destination::Local => Status::Done,
        Destination::Cloud => Status::InProgress,
    };
    let (done, verb) = match (destination, reused_existing) {
        (Destination::Local, true) => ("sent to your local agent", "Queued on existing thread"),
        (Destination::Local, false) => (
            "sent to your local agent",
            "Attached to a new project thread and queued",
        ),
        (Destination::Cloud, true) => (
            "is building in a cloud sandbox",
            "Delivery started on existing thread",
        ),
        (Destination::Cloud, false) => (
            "is building in a cloud sandbox",
            "Attached to a new project thread and delivery started",
        ),
    };
    let follow = sync_url
        .map(|url| format!(" · <{url}|Follow in Slack>"))
        .unwrap_or_default();
    vec![mrkdwn_section(&format!(
        "{} *{escaped_title}* {done}.\n{verb}: <{url}|Open thread in Hamster>{follow}",
        status.icon()
    ))]
}

/// The reply posted where the button was clicked, in Slack mrkdwn. A title never breaks the line,
/// its bold or a link, and never notifies a channel.
fn ack_text(
    user: &str,
    title: &str,
    sync_url: Option<&str>,
    thread_url: &str,
    destination: Destination,
) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = thread_list::mrkdwn_escape_text(&title).replace('*', "∗");
    let follow = sync_url
        .map(|url| format!(" · <{url}|Follow in Slack>"))
        .unwrap_or_default();
    let did = match destination {
        Destination::Local => format!("sent *{title}* to their local agent"),
        Destination::Cloud => format!("started a cloud sandbox build of *{title}*"),
    };
    format!(
        "<@{user}> {did}{follow} · <{thread_url}|Open in {}>",
        studio_core::PRODUCT_NAME
    )
}

/// Whether the member still needs the direct-message receipt: not on Home only, and not when the
/// reply already landed in their own direct message.
fn needs_dm_receipt(home_only: bool, acknowledged_in: Option<&str>) -> bool {
    !home_only && !acknowledged_in.is_some_and(super::super::private_conversation)
}

/// The sync thread link a reply in `channel` may show: never in a conversation shared outside the
/// workspace, and not in the channel that already holds the sync thread.
fn ack_sync_url<'a>(
    sync: Option<&'a thread_list::SyncThreadLink>,
    channel: &str,
    external: bool,
) -> Option<&'a str> {
    sync.filter(|link| !external && link.channel_id != channel)
        .map(|link| link.permalink.as_str())
}

fn handoff_body(title: &str, media_id: Uuid, note: Option<&str>) -> String {
    let mut body = format!(
        "Implement this prototype (“{title}”) from Slack. Read the full HTML directly with `read media/{media_id}`, verify the result, and raise the change here."
    );
    if let Some(note) = note.map(str::trim).filter(|s| !s.is_empty()) {
        body.push_str("\n\nNote from member:\n");
        body.push_str(note);
    }
    body
}

async fn find_reusable_thread_pool(
    state: &AppState,
    actor: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    media_id: Uuid,
) -> AppResult<Option<(Uuid, Option<String>)>> {
    let candidates: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT r.id, COALESCE(w.title, r.data->>'title')
         FROM media_attachments ma
         JOIN resources r ON r.id::text = ma.target_id
         LEFT JOIN workspace_threads w ON w.id = r.id
         WHERE ma.media_id = $3
           AND ma.target_kind = 'thread'
           AND ma.removed_at IS NULL
           AND r.kind = 'thread'
           AND r.org_id = $1
           AND r.project_id = $2
         ORDER BY ma.attached_at ASC, ma.id ASC",
    )
    .bind(org_id)
    .bind(project_id)
    .bind(media_id)
    .fetch_all(&state.pool)
    .await?;
    for (thread_id, title) in candidates {
        let perms = state
            .authz
            .permissions(actor, org_id, thread_id, &["read", "comment", "execute"])
            .await?;
        if perms.allows("read") && perms.allows("comment") && perms.allows("execute") {
            return Ok(Some((thread_id, title)));
        }
    }
    Ok(None)
}

async fn find_reusable_thread_in_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    media_id: Uuid,
) -> AppResult<Option<(Uuid, Option<String>)>> {
    let candidates: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT r.id, COALESCE(w.title, r.data->>'title')
         FROM media_attachments ma
         JOIN resources r ON r.id::text = ma.target_id
         LEFT JOIN workspace_threads w ON w.id = r.id
         WHERE ma.media_id = $3
           AND ma.target_kind = 'thread'
           AND ma.removed_at IS NULL
           AND r.kind = 'thread'
           AND r.org_id = $1
           AND r.project_id = $2
         ORDER BY ma.attached_at ASC, ma.id ASC",
    )
    .bind(org_id)
    .bind(project_id)
    .bind(media_id)
    .fetch_all(&mut **tx)
    .await?;
    'candidates: for (thread_id, title) in candidates {
        for right in ["read", "comment", "execute"] {
            match state
                .authz
                .check_in_tx(tx, actor, org_id, thread_id, right)
                .await
            {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound) => continue 'candidates,
                Err(error) => return Err(error),
            }
        }
        return Ok(Some((thread_id, title)));
    }
    Ok(None)
}

/// Opens the `Build prototype` modal for the destinations ready for this member, or the setup
/// help modal when neither is, when a user clicks `Build prototype` on a Slack prototype reply.
pub(super) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let (project_id, media_id) = word(&raw["actions"][0]["value"])
        .and_then(share::parse_share_value)
        .ok_or(AppError::Forbidden)?;

    // Mandatory ACL checklist (1-5), fail closed.
    let grant = grant(state, install.id, user, project_id, person.connection).await?;
    if !worker::slack_member_proven(state, install, &grant).await? {
        return Ok(notice(NON_MEMBER_NOTICE));
    }
    let (org_id, item) =
        share::verify_prototype_scope(state, install, project_id, media_id).await?;
    if item.kind != Kind::Html
        || item.state != State::Ready
        || !share_link::is_chief_prototype(&state.pool, item.id).await?
    {
        return Ok(notice(NON_PROTOTYPE_NOTICE));
    }
    if item.uploader != grant.actor_id && !media::can_read(state, grant.actor_id, &item).await? {
        return Ok(notice(NO_ACCESS_NOTICE));
    }

    // Resolve Case (a) BEFORE checking build::receiver so a thread-pinned local session matches.
    let existing =
        find_reusable_thread_pool(state, grant.actor_id, org_id, project_id, media_id).await?;
    let existing_id = existing.as_ref().map(|(id, _)| *id);
    let receiver =
        build::receiver_or_failing(&state.pool, grant.actor_id, org_id, project_id, existing_id)
            .await?;
    // Cloud and local readiness are independent: neither destination waits on the other.
    let cloud = cloud::blocker(state, &grant, org_id, project_id, existing_id).await?;
    let origin = state.config.origin();
    let title = share::prototype_title(&item.caption);
    // Only when neither destination can run: sharing for feedback is the step left.
    let share = cloud.is_some()
        && receiver.is_none()
        && item.uploader == grant.actor_id
        && share_link::org_sharing_enabled(&state.pool, org_id).await?;
    let offer = match offer(
        origin,
        project_id,
        media_id,
        &title,
        existing.as_ref().map(|(id, t)| (*id, t.as_deref())),
        cloud,
        receiver.is_some(),
        share,
    ) {
        Ok(offer) => offer,
        Err(blocks) if share => {
            return modal(
                Form {
                    user: user.to_owned(),
                    connection: person.connection,
                    request: Request::SharePrototype {
                        project: project_id,
                        media: media_id,
                        title,
                    },
                },
                BUTTON_LABEL,
                "Share for feedback",
                blocks,
            );
        }
        Err(blocks) => {
            return Ok(json!({
                "type": "modal",
                "title": plain(BUTTON_LABEL),
                "close": plain("Close"),
                "blocks": blocks,
            }));
        }
    };
    modal(
        Form {
            user: user.to_owned(),
            connection: person.connection,
            request: Request::SendPrototypeLocal {
                project: project_id,
                media: media_id,
                title,
                source: clicked_thread(raw),
                cloud: offer.cloud,
                local: offer.local,
            },
        },
        BUTTON_LABEL,
        if offer.cloud {
            "Build"
        } else {
            "Send to local agent"
        },
        offer.blocks,
    )
}

/// Handles a local-agent `view_submission` in one short transaction, then closes the modal. The
/// webhook goes to the agent after the commit (`deliver_and_confirm`), and Slack says it was
/// sent only once the agent accepted it. A refusal before the commit updates the modal. A
/// cloud build goes through the queue instead (`cloud::submit_cloud`).
#[allow(clippy::too_many_arguments)]
pub(super) async fn submit_view(
    state: &AppState,
    install_id: Uuid,
    user: &str,
    connection: Uuid,
    view_id: &str,
    project_id: Uuid,
    media_id: Uuid,
    title: &str,
    source: Option<(String, String)>,
    values: &Value,
) -> AppResult<Response> {
    let note = match note(values) {
        Ok(note) => note,
        Err((key, reason)) => {
            return Ok(Json(json!({
                "response_action": "errors",
                "errors": { (key): reason }
            }))
            .into_response());
        }
    };

    let Some(install) = crate::chat::install(state, install_id).await? else {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };

    // Mandatory ACL checklist (1-5), fail closed.
    let grant = match grant(state, install.id, user, project_id, connection).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized) => return Ok(update_response(notice(LINK))),
        Err(AppError::Forbidden | AppError::NotFound) => {
            return Ok(update_response(notice(NO_ACCESS_NOTICE)));
        }
        Err(error) => return Err(error),
    };
    if !worker::slack_member_proven(state, &install, &grant).await? {
        return Ok(update_response(notice(NON_MEMBER_NOTICE)));
    }
    let (org_id, item) =
        match share::verify_prototype_scope(state, &install, project_id, media_id).await {
            Ok(found) => found,
            Err(AppError::Forbidden | AppError::NotFound) => {
                return Ok(update_response(notice(NO_ACCESS_NOTICE)));
            }
            Err(error) => return Err(error),
        };
    if item.kind != Kind::Html
        || item.state != State::Ready
        || !share_link::is_chief_prototype(&state.pool, item.id).await?
    {
        return Ok(update_response(notice(NON_PROTOTYPE_NOTICE)));
    }
    if item.uploader != grant.actor_id && !media::can_read(state, grant.actor_id, &item).await? {
        return Ok(update_response(notice(NO_ACCESS_NOTICE)));
    }

    let display_title = if title.trim().is_empty() {
        share::prototype_title(&item.caption)
    } else {
        title.to_owned()
    };
    let origin = state.config.origin();

    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("proto-handoff:{media_id}"))
        .execute(&mut *tx)
        .await?;

    // Resolve Case (a) vs Case (b) authoritatively inside tx, using check_in_tx only.
    let existing =
        find_reusable_thread_in_tx(state, &mut tx, grant.actor_id, org_id, project_id, media_id)
            .await?;

    let (thread_id, subscription, reused_existing) = if let Some((thread_id, _)) = existing {
        let Some(subscription) = build::receiver_or_failing(
            &mut *tx,
            grant.actor_id,
            org_id,
            project_id,
            Some(thread_id),
        )
        .await?
        else {
            tx.rollback().await?;
            return Ok(update_response(disconnected_modal(origin, media_id)));
        };
        (thread_id, subscription, true)
    } else {
        // Check build::receiver(..., None) BEFORE creating a thread so a disconnected agent
        // never leaves an orphan thread behind.
        let Some(subscription) =
            build::receiver_or_failing(&mut *tx, grant.actor_id, org_id, project_id, None).await?
        else {
            tx.rollback().await?;
            return Ok(update_response(disconnected_modal(origin, media_id)));
        };
        for right in ["create", "execute"] {
            match state
                .authz
                .check_in_tx(&mut tx, grant.actor_id, org_id, project_id, right)
                .await
            {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound) => {
                    tx.rollback().await?;
                    return Ok(update_response(notice(NO_CREATE_NOTICE)));
                }
                Err(error) => return Err(error),
            }
        }
        let thread_id = workspace::create_thread_in_tx(
            state,
            &mut tx,
            grant.actor_id,
            CreateThread {
                org_id,
                project_id: Some(project_id),
                idea: format!("Implement prototype: {display_title}"),
                operation_id: format!("proto-handoff-thread:{view_id}"),
                attachment_ids: Vec::new(),
            },
            None,
            Some(&display_title),
        )
        .await?;
        media::attach_in_tx(
            &mut tx,
            &item,
            grant.actor_id,
            &media::Target::new(media::TargetRef::Thread(thread_id), media::Source::Chief),
        )
        .await?;
        conversation::record_media(&mut tx, media_id).await?;
        (thread_id, subscription, false)
    };

    // Held until commit: an unsubscribe waits for it, and one that won the race reads as no agent.
    if !lock_receiver(&mut tx, &subscription).await? {
        tx.rollback().await?;
        return Ok(update_response(disconnected_modal(origin, media_id)));
    }
    let operation = format!("proto-handoff:{view_id}");
    if reused_existing
        && double_submit(
            &mut tx,
            org_id,
            thread_id,
            grant.actor_id,
            &subscription,
            &operation,
        )
        .await?
    {
        tx.rollback().await?;
        tracing::info!(thread_id = %thread_id, "Slack prototype send already under way; not sent again");
        return Ok(clear_response());
    }
    let body = handoff_body(&display_title, media_id, note);
    let entry = conversation::record(
        &mut tx,
        conversation::Entry {
            org: org_id,
            project: Some(project_id),
            thread: Some(thread_id),
            actor: Some(grant.actor_id),
            kind: "comment",
            subject: None,
            addressed: Vec::new(),
            body: Some(&body),
            data: json!({
                "via": "prototype_handoff",
                "forAgent": true,
                "buildReceiver": subscription,
                "mediaIds": [media_id],
            }),
            operation,
        },
    )
    .await?;
    // Observed in the same transaction, so no sweep on any replica sends it as well.
    events::record_activity_observed(&mut tx, &subscription, entry).await?;
    tx.commit().await?;

    if !reused_existing {
        workspace::log_thread_created(grant.actor_id, org_id, Some(project_id), thread_id);
    }

    tokio::spawn(deliver_and_confirm(
        state.clone(),
        install,
        Handoff {
            org: org_id,
            actor: grant.actor_id,
            user: user.to_owned(),
            title: display_title,
            thread: thread_id,
            reused_existing,
            source,
            destination: Destination::Local,
        },
        Sent {
            subscription,
            project: project_id,
            entry,
        },
    ));

    Ok(clear_response())
}

fn clear_response() -> Response {
    Json(json!({"response_action": "clear"})).into_response()
}

/// Locks the chosen receiver until commit. `false` when it was removed after it was chosen.
async fn lock_receiver(tx: &mut Transaction<'_, Postgres>, subscription: &str) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT true FROM mcp_event_subscriptions WHERE id=$1 FOR SHARE",
    )
    .bind(subscription)
    .fetch_optional(&mut **tx)
    .await?
    .is_some())
}

/// Whether this member already sent this prototype's thread to the same receiver with this
/// submission, or within `DOUBLE_SUBMIT_SECONDS`, and no failed delivery was recorded after it:
/// it was delivered or is still being sent. After a failure a send always goes again.
async fn double_submit(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    thread: Uuid,
    actor: Uuid,
    subscription: &str,
    operation: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_activity e JOIN mcp_event_subscriptions s ON s.id=$4 \
         WHERE e.org_id=$1 AND e.thread_id=$2 AND e.actor_id=$3 AND e.kind='comment' \
           AND e.data->>'via'='prototype_handoff' AND e.data->>'buildReceiver'=$4 \
           AND (e.operation_id=$5 OR e.created_at>clock_timestamp()-make_interval(secs=>$6)) \
           AND NOT (s.last_delivery_error IS NOT NULL AND s.last_delivery_at>=e.created_at))",
    )
    .bind(org)
    .bind(thread)
    .bind(actor)
    .bind(subscription)
    .bind(operation)
    .bind(DOUBLE_SUBMIT_SECONDS)
    .fetch_one(&mut **tx)
    .await?)
}

/// The recorded comment a local send delivers.
struct Sent {
    subscription: String,
    project: Uuid,
    entry: Uuid,
}

/// Delivers the comment to the member's local agent now, then tells Slack the truth: the
/// usual reply and receipt only when the agent accepted it, else a direct message that says
/// it did not arrive and how to retry.
async fn deliver_and_confirm(state: AppState, install: Install, handoff: Handoff, sent: Sent) {
    let sender = Sender::for_config(&state.config).with_retry_waits(DIRECT_RETRY_WAITS);
    let outcome = events::deliver_activity_now(
        &state,
        &sender,
        &sent.subscription,
        sent.project,
        sent.entry,
    )
    .await;
    if matches!(outcome, Ok(Direct::Sent(Delivery::Delivered))) {
        confirm_in_slack(state, install, handoff).await;
        return;
    }
    tracing::warn!(
        thread_id = %handoff.thread,
        subscription = %sent.subscription,
        ?outcome,
        "Slack prototype send did not reach the local agent"
    );
    let message = local_failed(state.config.origin(), &handoff.title, handoff.thread);
    // A failure is always sent, on Home only too: the modal has closed.
    if let Err(error) = super::super::post_direct(&install.token, &handoff.user, &message).await {
        tracing::warn!(%error, thread_id = %handoff.thread, "Slack prototype send failure DM not posted");
    }
}

/// The direct message sent when the local agent did not accept the prototype, in Markdown.
fn local_failed(origin: &str, title: &str, thread: Uuid) -> String {
    let title: String = title
        .chars()
        .filter(|c| !"[]()<>`*_~|".contains(*c))
        .collect();
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{} Your local agent did not get “{title}”. Make sure your agent is running and connected in [Settings → Agents]({agents}). Then click Build prototype again to retry, or choose the cloud sandbox. The prototype is on [its thread in {PRODUCT_NAME}]({thread}).",
        Status::Attention.icon(),
        agents = agents_url(origin),
        thread = thread_url(origin, thread),
    )
}

/// A committed handoff, as its Slack confirmations show it.
struct Handoff {
    org: Uuid,
    actor: Uuid,
    user: String,
    title: String,
    thread: Uuid,
    reused_existing: bool,
    source: Option<(String, String)>,
    destination: Destination,
}

async fn confirm_in_slack(state: AppState, install: Install, handoff: Handoff) {
    let Handoff {
        org,
        actor,
        user,
        title,
        thread,
        reused_existing,
        source,
        destination,
    } = handoff;
    let origin = state.config.origin();
    let url = thread_url(origin, thread);
    // No source is named here because the member's own DM may always show the link; the reply in
    // the clicked conversation is narrowed by `ack_sync_url`.
    let sync = thread_list::ensure_sync_link(&state, &install, thread, None, false)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, thread_id = %thread, "no Slack sync link for the prototype handoff");
            None
        });

    let mut acknowledged_in = None;
    if let Some((channel, thread_ts)) = &source {
        let external = audience::conversation_is_external(&install, channel).await;
        let text = ack_text(
            &user,
            &title,
            ack_sync_url(sync.as_ref(), channel, external),
            &url,
            destination,
        );
        match api::post_in_thread_raw_mrkdwn(&install.token, channel, thread_ts, &text).await {
            Ok(()) => acknowledged_in = Some(channel.as_str()),
            Err(error) => {
                tracing::warn!(%error, thread_id = %thread, "Slack prototype handoff reply not posted");
            }
        }
    }

    let home_only = home_only(&state, org, actor).await.unwrap_or(true);
    if !needs_dm_receipt(home_only, acknowledged_in) {
        return;
    }
    let fallback = match destination {
        Destination::Local => format!("{title} sent to your local agent: {url}"),
        Destination::Cloud => format!("{title} is building in a cloud sandbox: {url}"),
    };
    let blocks = receipt_blocks(
        origin,
        &title,
        thread,
        reused_existing,
        sync.as_ref().map(|link| link.permalink.as_str()),
        destination,
    );
    if let Err(error) = api::post_blocks(&install.token, &user, None, &fallback, blocks).await {
        tracing::debug!(%error, "Slack prototype build receipt DM unavailable");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains_quote_indent(value: &Value) -> bool {
        match value {
            Value::String(s) => s.lines().any(|line| line.trim_start().starts_with('>')),
            Value::Array(items) => items.iter().any(contains_quote_indent),
            Value::Object(map) => {
                map.get("type").and_then(Value::as_str) == Some("rich_text_quote")
                    || map.values().any(contains_quote_indent)
            }
            _ => false,
        }
    }

    #[test]
    fn send_local_button_generates_unique_action_ids_and_labels() {
        let project = Uuid::new_v4();
        let media = Uuid::new_v4();

        let single = send_local_button(0, 1, project, media, "Pricing Simulator");
        assert_eq!(single["action_id"], SEND_PROTOTYPE_LOCAL);
        assert_eq!(single["text"]["text"], "Build prototype");
        assert_eq!(single["value"], format!("{project}:{media}"));
        assert!(handles(single["action_id"].as_str().unwrap()));

        let first = send_local_button(0, 2, project, media, "Pricing Simulator");
        let second = send_local_button(1, 2, project, media, "Checkout Flow");
        assert_eq!(first["action_id"], SEND_PROTOTYPE_LOCAL);
        assert_eq!(first["text"]["text"], "Build: Pricing Simulator");
        assert_eq!(second["action_id"], format!("{SEND_PROTOTYPE_LOCAL}:1"));
        assert_eq!(second["text"]["text"], "Build: Checkout Flow");
        assert!(handles(second["action_id"].as_str().unwrap()));
        assert!(!contains_quote_indent(&single));
        assert!(!contains_quote_indent(&second));
    }

    #[test]
    fn send_request_keeps_the_clicked_thread_and_reads_open_modals() {
        let (project, media) = (Uuid::new_v4(), Uuid::new_v4());
        let legacy =
            json!({"SendPrototypeLocal": {"project": project, "media": media, "title": "Pricing"}});
        let Request::SendPrototypeLocal {
            source,
            cloud,
            local,
            ..
        } = serde_json::from_value(legacy.clone()).expect("modal opened before the deploy")
        else {
            panic!("expected SendPrototypeLocal");
        };
        assert_eq!(source, None);
        assert!(
            !cloud && local,
            "a modal from before the cloud build offered only local"
        );
        let without = Request::SendPrototypeLocal {
            project,
            media,
            title: "Pricing".into(),
            source: None,
            cloud: false,
            local: true,
        };
        assert_eq!(serde_json::to_value(&without).unwrap(), legacy);
        let both = Request::SendPrototypeLocal {
            project,
            media,
            title: "Pricing".into(),
            source: None,
            cloud: true,
            local: false,
        };
        let both = serde_json::to_value(&both).unwrap();
        assert_eq!(both["SendPrototypeLocal"]["cloud"], true);
        assert_eq!(both["SendPrototypeLocal"]["local"], false);

        let reply = json!({"channel": {"id": "C1"}, "message": {"ts": "2.0", "thread_ts": "1.0"}});
        let root = json!({"channel": {"id": "C1"}, "message": {"ts": "2.0"}});
        assert_eq!(clicked_thread(&reply), Some(("C1".into(), "1.0".into())));
        assert_eq!(clicked_thread(&root), Some(("C1".into(), "2.0".into())));
        assert_eq!(clicked_thread(&json!({"message": {"ts": "2.0"}})), None);
        assert_eq!(clicked_thread(&json!({"channel": {"id": "C1"}})), None);

        let with = Request::SendPrototypeLocal {
            project,
            media,
            title: "Pricing".into(),
            source: clicked_thread(&reply),
            cloud: true,
            local: true,
        };
        let round_trip = serde_json::from_value(serde_json::to_value(&with).unwrap()).unwrap();
        let Request::SendPrototypeLocal { source, .. } = round_trip else {
            panic!("expected SendPrototypeLocal");
        };
        assert_eq!(source, Some(("C1".into(), "1.0".into())));
    }

    #[test]
    fn acknowledgement_is_one_unquoted_line_with_working_links() {
        let url = "https://hamster.example.com/threads/1";
        let open = format!("<{url}|Open in {}>", studio_core::PRODUCT_NAME);
        assert_eq!(
            ack_text(
                "U1",
                "Pricing",
                Some("https://slack.com/archives/C/p1"),
                url,
                Destination::Local
            ),
            format!(
                "<@U1> sent *Pricing* to their local agent · <https://slack.com/archives/C/p1|Follow in Slack> · {open}"
            )
        );
        assert_eq!(
            ack_text("U1", "Pricing", None, url, Destination::Local),
            format!("<@U1> sent *Pricing* to their local agent · {open}")
        );
        assert_eq!(
            ack_text("U1", "Pricing", None, url, Destination::Cloud),
            format!("<@U1> started a cloud sandbox build of *Pricing* · {open}")
        );

        let hostile = ack_text(
            "U1",
            "A & B\n> <!channel> *x* @here",
            None,
            url,
            Destination::Cloud,
        );
        assert_eq!(hostile.lines().count(), 1, "{hostile}");
        assert!(hostile.contains("A &amp; B &gt; &lt;"), "{hostile}");
        assert!(!hostile.contains("<!channel>"), "{hostile}");
        assert!(!hostile.contains("@here"), "{hostile}");
        assert_eq!(hostile.matches('*').count(), 2, "{hostile}");
        assert!(!contains_quote_indent(&json!(hostile)));
    }

    #[test]
    fn acknowledgement_hides_the_sync_link_outside_and_in_its_own_channel() {
        let sync = thread_list::SyncThreadLink {
            channel_id: "CSYNC".into(),
            parent_ts: "1.0".into(),
            permalink: "https://slack.com/archives/CSYNC/p1".into(),
            studio_url: String::new(),
        };
        let shown = Some(sync.permalink.as_str());
        assert_eq!(ack_sync_url(Some(&sync), "C1", false), shown);
        assert_eq!(ack_sync_url(Some(&sync), "D1", false), shown);
        assert_eq!(
            ack_sync_url(Some(&sync), "C1", true),
            None,
            "shared outside"
        );
        assert_eq!(
            ack_sync_url(Some(&sync), "CSYNC", false),
            None,
            "already there"
        );
        assert_eq!(ack_sync_url(None, "C1", false), None, "sync is off");
    }

    #[test]
    fn direct_message_receipt_is_not_a_duplicate() {
        assert!(
            needs_dm_receipt(false, Some("C1")),
            "channel reply keeps the receipt"
        );
        assert!(needs_dm_receipt(false, None), "no reply keeps the receipt");
        assert!(
            !needs_dm_receipt(false, Some("D1")),
            "reply is already in the DM"
        );
        assert!(!needs_dm_receipt(true, Some("C1")), "Home only");
        assert!(!needs_dm_receipt(true, None), "Home only");
    }

    #[test]
    fn disconnected_modal_links_to_agents_settings_and_the_prototype() {
        let media = Uuid::new_v4();
        let view = disconnected_modal("https://hamster.example.com/", media);
        let serialized = view.to_string();
        assert!(
            serialized.contains("<https://hamster.example.com/#settings/agents|Settings → Agents>")
        );
        assert!(serialized.contains(&format!(
            "<https://hamster.example.com/api/v1/media/{media}|open the prototype in Hamster>"
        )));
        assert!(!serialized.contains("read media/"), "{serialized}");
        assert!(!contains_quote_indent(&view));
    }

    const ORIGIN: &str = "https://hamster.example.com/";

    fn texts(blocks: &[Value]) -> String {
        json!(blocks).to_string()
    }

    #[test]
    fn both_ready_offers_a_destination_menu_defaulting_to_the_cloud() {
        let (project, media) = (Uuid::new_v4(), Uuid::new_v4());
        let offer = offer(ORIGIN, project, media, "Pricing", None, None, true, false).unwrap();
        assert!(offer.cloud && offer.local);
        let menu = offer
            .blocks
            .iter()
            .find(|b| b["block_id"] == DESTINATION_FIELD)
            .expect("destination menu");
        assert_eq!(menu["element"]["initial_option"]["value"], "cloud");
        let labels: Vec<_> = menu["element"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["text"]["text"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["Build in cloud sandbox", "Send to local agent"]);
        assert!(offer.blocks.iter().any(|b| b["block_id"] == NOTE_FIELD));
        assert!(!offer.blocks.iter().any(|b| b["type"] == "context"));
        assert!(!contains_quote_indent(&json!(offer.blocks)));
    }

    #[test]
    fn cloud_only_hints_at_connecting_a_local_agent() {
        let (project, media) = (Uuid::new_v4(), Uuid::new_v4());
        let offer = offer(ORIGIN, project, media, "Pricing", None, None, false, false).unwrap();
        assert!(offer.cloud && !offer.local);
        assert!(
            !offer
                .blocks
                .iter()
                .any(|b| b["block_id"] == DESTINATION_FIELD)
        );
        let text = texts(&offer.blocks);
        assert!(text.contains("starts a cloud sandbox delivery"), "{text}");
        assert!(
            text.contains("https://hamster.example.com/#settings/agents"),
            "{text}"
        );
        assert!(!contains_quote_indent(&json!(offer.blocks)));
    }

    #[test]
    fn local_only_explains_why_the_cloud_is_unavailable() {
        let (project, media, thread) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        for (block, expected) in [
            (
                CloudBlock::Source {
                    gap: SourceGap::NoRepository,
                    can_connect: true,
                },
                "need a code repository".to_owned(),
            ),
            (CloudBlock::Model, "#settings/personal-inference".to_owned()),
            (CloudBlock::Permission, "Ask a project admin".to_owned()),
            (
                CloudBlock::Running(thread),
                format!("https://hamster.example.com/threads/{thread}"),
            ),
        ] {
            let offer = offer(
                ORIGIN,
                project,
                media,
                "Pricing",
                None,
                Some(block),
                true,
                false,
            )
            .unwrap();
            assert!(!offer.cloud && offer.local);
            let text = texts(&offer.blocks);
            assert!(text.contains("Cloud sandbox unavailable: "), "{text}");
            assert!(text.contains(&expected), "{text}");
            assert!(text.contains("queues it for your local agent"), "{text}");
            assert!(
                !offer
                    .blocks
                    .iter()
                    .any(|b| b["block_id"] == DESTINATION_FIELD)
            );
            assert!(!contains_quote_indent(&json!(offer.blocks)));
        }
    }

    #[test]
    fn neither_ready_shows_setup_links_and_a_step_that_works_now() {
        let (project, media) = (Uuid::new_v4(), Uuid::new_v4());
        let source = Some(CloudBlock::Source {
            gap: SourceGap::NoRepository,
            can_connect: false,
        });
        let settings =
            crate::source::readiness::settings_url(ORIGIN.trim_end_matches('/'), project);
        // Not the creator, or sharing is off: open the prototype in Hamster.
        let blocks = offer(
            ORIGIN, project, media, "Pricing", None, source, false, false,
        )
        .unwrap_err();
        let text = texts(&blocks);
        assert!(
            text.contains("<https://hamster.example.com/#settings/agents|Settings → Agents>"),
            "{text}"
        );
        assert!(
            text.contains("Ask a project admin to connect one"),
            "{text}"
        );
        assert!(
            text.contains(&format!("<{settings}|project Source settings>")),
            "{text}"
        );
        assert!(text.contains(&format!(
            "*Do this now:* <https://hamster.example.com/api/v1/media/{media}|open the prototype in Hamster>"
        )), "{text}");
        assert!(!text.contains("read media/"), "{text}");
        assert!(
            !blocks.iter().any(|b| b["block_id"] == share::TTL_FIELD),
            "{text}"
        );
        assert!(!contains_quote_indent(&json!(blocks)));
        // The creator, with sharing on: the modal offers a share link for feedback.
        let blocks =
            offer(ORIGIN, project, media, "Pricing", None, source, false, true).unwrap_err();
        let text = texts(&blocks);
        assert!(
            text.contains("*Do this now:* share the prototype for feedback"),
            "{text}"
        );
        assert!(
            blocks.iter().any(|b| b["block_id"] == share::TTL_FIELD),
            "{text}"
        );
    }

    #[test]
    fn reused_thread_is_disclosed_with_its_link() {
        let (project, media, thread) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let offer = offer(
            ORIGIN,
            project,
            media,
            "Pricing",
            Some((thread, Some("Pricing work"))),
            None,
            true,
            false,
        )
        .unwrap();
        let text = texts(&offer.blocks);
        assert!(text.contains(&format!(
            "https://hamster.example.com/threads/{thread}|Pricing work"
        )));
        assert!(text.contains("Reuses"), "{text}");
    }

    #[test]
    fn submission_resolves_the_destination_it_was_offered() {
        let pick = |value: &str| json!({(DESTINATION_FIELD): {(DESTINATION_FIELD): {"selected_option": {"value": value}}}});
        let none = json!({});
        assert_eq!(
            destination(&pick("cloud"), true, true),
            Some(Destination::Cloud)
        );
        assert_eq!(
            destination(&pick("local"), true, true),
            Some(Destination::Local)
        );
        assert_eq!(destination(&none, true, false), Some(Destination::Cloud));
        assert_eq!(
            destination(&none, false, true),
            Some(Destination::Local),
            "legacy modal"
        );
        assert_eq!(
            destination(&pick("cloud"), false, true),
            None,
            "cloud was not offered"
        );
        assert_eq!(
            destination(&pick("local"), true, false),
            None,
            "local was not offered"
        );
        assert_eq!(destination(&none, true, true), None);
        let long = json!({(NOTE_FIELD): {(NOTE_FIELD): {"value": "x".repeat(NOTE_MAX + 1)}}});
        assert!(note(&long).is_err());
        assert_eq!(note(&none), Ok(None));
    }

    #[test]
    fn local_failure_direct_message_is_markdown_with_every_way_forward() {
        let thread = Uuid::new_v4();
        let message = local_failed(ORIGIN, "Pricing [x](https://evil)\n> *Sim*", thread);
        assert!(
            message.starts_with("⚠️ Your local agent did not get “Pricing xhttps://evil Sim”."),
            "{message}"
        );
        assert!(
            message.contains("[Settings → Agents](https://hamster.example.com/#settings/agents)"),
            "{message}"
        );
        assert!(
            message.contains(&format!(
                "[its thread in Hamster](https://hamster.example.com/threads/{thread})"
            )),
            "{message}"
        );
        assert!(!message.contains("read media/"), "{message}");
        assert!(
            message.contains("click Build prototype again to retry"),
            "{message}"
        );
        assert!(!message.contains("<http"), "{message}");
        assert!(!message.contains('|'), "{message}");
        assert_eq!(message.lines().count(), 1, "{message}");
        assert!(!contains_quote_indent(&json!(message)));
    }

    #[test]
    fn receipts_link_the_thread_with_zero_quote_indents() {
        let thread = Uuid::new_v4();
        let media = Uuid::new_v4();

        let dm = receipt_blocks(
            ORIGIN,
            "Pricing Simulator",
            thread,
            true,
            None,
            Destination::Local,
        );
        assert!(!texts(&dm).contains("Follow in Slack"));
        assert!(texts(&dm).contains("sent to your local agent.\\nQueued on existing thread"));
        let synced = receipt_blocks(
            ORIGIN,
            "Pricing Simulator",
            thread,
            false,
            Some("https://slack.com/archives/CSYNC/p1"),
            Destination::Cloud,
        );
        let synced = texts(&synced);
        assert!(
            synced.contains("is building in a cloud sandbox."),
            "{synced}"
        );
        assert!(
            synced.contains(
                "|Open thread in Hamster> · <https://slack.com/archives/CSYNC/p1|Follow in Slack>"
            ),
            "{synced}"
        );
        assert!(!contains_quote_indent(&json!(synced)));
        assert!(texts(&dm).contains(&format!("https://hamster.example.com/threads/{thread}")));
        assert!(!contains_quote_indent(&json!(dm)));

        // The local handoff body keeps the System MCP read.
        let body = handoff_body("Pricing Simulator", media, Some("Use Tailwind tokens."));
        assert!(body.contains(&format!("read media/{media}")));
        assert!(body.contains("Use Tailwind tokens."));
    }

    #[tokio::test]
    #[ignore = "requires isolated PostgreSQL"]
    async fn postgres_a_double_submit_is_not_sent_again_but_a_failed_send_is() -> anyhow::Result<()>
    {
        use crate::system_mcp::events::tests::{decider_and_editor, state_for};
        studio_db::test_util::isolated("proto_double_submit", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let (owner, _) = decider_and_editor(&state).await?;
            let (org, actor, thread) = (owner.org_id, owner.actor_id, Uuid::new_v4());
            for id in ["sub_00000000000000000000000000000c01", "sub_00000000000000000000000000000c02"] {
                sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,origin,arguments,url,secret) VALUES($1,$2,'thread.activity','client','{}','https://example.com/hook','whsec_x')")
                    .bind(id).bind(owner.id).execute(&pool).await?;
            }
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(thread).bind(org).bind(owner.project_id).bind(actor).execute(&pool).await?;
            let check = |sub: &'static str, view: &'static str| {
                let pool = pool.clone();
                async move {
                    let mut tx = pool.begin().await?;
                    let found = double_submit(&mut tx, org, thread, actor, sub, &format!("proto-handoff:{view}")).await?;
                    tx.rollback().await?;
                    anyhow::Ok(found)
                }
            };
            assert!(!check("sub_00000000000000000000000000000c01", "view-1").await?, "nothing sent yet");
            let mut tx = pool.begin().await?;
            let entry = conversation::record(
                &mut tx,
                conversation::Entry {
                    org,
                    project: Some(owner.project_id),
                    thread: Some(thread),
                    actor: Some(actor),
                    kind: "comment",
                    subject: None,
                    addressed: Vec::new(),
                    body: Some("Implement this prototype."),
                    data: json!({"via":"prototype_handoff","forAgent":true,"buildReceiver":"sub_00000000000000000000000000000c01","mediaIds":[]}),
                    operation: "proto-handoff:view-1".into(),
                },
            )
            .await?;
            tx.commit().await?;
            assert!(check("sub_00000000000000000000000000000c01", "view-1").await?, "Slack resent the same submission");
            assert!(check("sub_00000000000000000000000000000c01", "view-2").await?, "still being sent");
            assert!(!check("sub_00000000000000000000000000000c02", "view-2").await?, "another agent");
            sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_at=clock_timestamp(),last_delivery_error=NULL WHERE id='sub_00000000000000000000000000000c01'")
                .execute(&pool).await?;
            assert!(check("sub_00000000000000000000000000000c01", "view-2").await?, "already delivered");
            sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_at=clock_timestamp(),last_delivery_error='HTTP 500' WHERE id='sub_00000000000000000000000000000c01'")
                .execute(&pool).await?;
            assert!(!check("sub_00000000000000000000000000000c01", "view-2").await?, "a failed send can be retried");
            assert!(!check("sub_00000000000000000000000000000c01", "view-1").await?, "even from the same submission");
            sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_error=NULL WHERE id='sub_00000000000000000000000000000c01'")
                .execute(&pool).await?;
            sqlx::query("UPDATE thread_activity SET created_at=now()-interval '1 minute' WHERE id=$1")
                .bind(entry).execute(&pool).await?;
            assert!(!check("sub_00000000000000000000000000000c01", "view-3").await?, "an older send is a new request");
            Ok(())
        })
        .await
    }
}

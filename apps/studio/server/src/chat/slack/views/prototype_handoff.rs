//! Native Slack `Send to local agent` modal and handoff handler for Chief HTML prototypes.
//!
//! Enforces fail-closed ACLs on both `form()` and `submit_view()`:
//! 1. Active project grant (`grant(state, install.id, user, project_id, connection)`),
//! 2. `slack_member_proven` (rejects guests, Slack Connect externals, and deactivated users),
//! 3. `verify_prototype_scope` (`install.org == project.org == item.org && item.project == project_id`),
//! 4. Ready Chief HTML prototype (`Kind::Html`, `State::Ready`, `is_chief_prototype`),
//! 5. Reader or uploader access (`item.uploader == actor || media::can_read(...)`).
use super::*;
use crate::{
    chat::{audience, thread_list},
    knowledge_files::build,
    media::{self, Kind, State, share_link},
    thread_conversation as conversation,
    workspace::{self, CreateThread},
};
use sqlx::{Postgres, Transaction};

pub(crate) const SEND_PROTOTYPE_LOCAL: &str = "hamster_send_prototype_local";
const NOTE_FIELD: &str = "note";
const NOTE_MAX: usize = 2000;

const NON_MEMBER_NOTICE: &str =
    "Only full workspace members can send prototypes to a local agent.";
const NON_PROTOTYPE_NOTICE: &str =
    "Only HTML prototypes created by Hamster can be sent to a local agent.";
const NO_ACCESS_NOTICE: &str =
    "You can't send this prototype. Check your access in Hamster.";
const NO_CREATE_NOTICE: &str =
    "You need permission to create threads and run work in this project. Ask a project admin for access.";

pub(crate) fn is_send_local_action(key: &str) -> bool {
    key == SEND_PROTOTYPE_LOCAL || key.starts_with("hamster_send_prototype_local:")
}

pub(super) fn handles(key: &str) -> bool {
    is_send_local_action(key)
}

/// Builds a compact Slack Block Kit `Send to local agent` button for a Chief HTML prototype.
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
        "Send to local agent".to_owned()
    } else {
        format!("Send to agent: {}", cut(trimmed, 35))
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
    let agents_url = format!("{}/#settings/agents", origin.trim_end_matches('/'));
    json!({
        "type": "modal",
        "title": plain("No local agent connected"),
        "close": plain("Close"),
        "blocks": [
            mrkdwn_section(&format!(
                "No local agent is connected for this project. Connect your local agent in <{agents_url}|Settings → Agents>, then try again."
            )),
            mrkdwn_section(&format!(
                "Or tell your agent to read this prototype directly:\n`read media/{media_id}`"
            )),
        ]
    })
}

fn confirm_blocks(
    origin: &str,
    title: &str,
    existing_thread: Option<(Uuid, Option<&str>)>,
) -> Vec<Value> {
    let escaped_title = super::super::escaped(title);
    let disclosure = match existing_thread {
        Some((thread_id, thread_title)) => {
            let url = thread_url(origin, thread_id);
            let label = thread_title
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| super::super::escaped(&cut(s, 80)))
                .unwrap_or_else(|| "the existing project thread".to_owned());
            format!(
                "*{escaped_title}*\nReuses <{url}|{label}> and queues this prototype for your local agent."
            )
        }
        None => format!(
            "*{escaped_title}*\nAttaches this prototype to a new project thread (visible to project members) and queues it for your local agent."
        ),
    };
    vec![
        mrkdwn_section(&disclosure),
        input(
            "Note for your local agent",
            json!({
                "type": "plain_text_input",
                "action_id": NOTE_FIELD,
                "multiline": true,
                "max_length": NOTE_MAX,
                "placeholder": plain("Optional instructions or focus areas"),
            }),
            true,
        ),
    ]
}

fn done_modal(origin: &str, title: &str, thread_id: Uuid, reused_existing: bool) -> Value {
    let escaped_title = super::super::escaped(title);
    let url = thread_url(origin, thread_id);
    let summary = if reused_existing {
        format!(
            "*{escaped_title}*\nQueued for your local agent on the existing project thread.\n<{url}|Open thread in Hamster>"
        )
    } else {
        format!(
            "*{escaped_title}*\nAttached to a new project thread and queued for your local agent.\n<{url}|Open thread in Hamster>"
        )
    };
    json!({
        "type": "modal",
        "title": plain("Sent to local agent"),
        "close": plain("Done"),
        "blocks": [mrkdwn_section(&summary)]
    })
}

fn receipt_blocks(
    origin: &str,
    title: &str,
    thread_id: Uuid,
    reused_existing: bool,
    sync_url: Option<&str>,
) -> Vec<Value> {
    let escaped_title = super::super::escaped(title);
    let url = thread_url(origin, thread_id);
    let verb = if reused_existing {
        "Queued on existing thread"
    } else {
        "Attached to a new project thread and queued"
    };
    let follow = sync_url
        .map(|url| format!(" · <{url}|Follow in Slack>"))
        .unwrap_or_default();
    vec![mrkdwn_section(&format!(
        "*{escaped_title}* sent to your local agent.\n{verb}: <{url}|Open thread in Hamster>{follow}"
    ))]
}

/// The reply posted where the button was clicked, in Slack mrkdwn. A title never breaks the line,
/// its bold or a link, and never notifies a channel.
fn ack_text(user: &str, title: &str, sync_url: Option<&str>, thread_url: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = thread_list::mrkdwn_escape_text(&title).replace('*', "∗");
    let follow = sync_url
        .map(|url| format!(" · <{url}|Follow in Slack>"))
        .unwrap_or_default();
    format!(
        "<@{user}> sent *{title}* to their local agent{follow} · <{thread_url}|Open in {}>",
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

/// Opens the `Send to local agent` confirmation modal (or disconnected help modal) when a user
/// clicks `Send to local agent` on a Slack prototype reply.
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
    let (org_id, item) = share::verify_prototype_scope(state, install, project_id, media_id).await?;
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
    let receiver = build::receiver(
        &state.pool,
        grant.actor_id,
        org_id,
        project_id,
        existing.as_ref().map(|(id, _)| *id),
    )
    .await?;
    let origin = state.config.origin();
    if receiver.is_none() {
        return Ok(disconnected_modal(origin, media_id));
    }

    let title = share::prototype_title(&item.caption);
    let blocks = confirm_blocks(
        origin,
        &title,
        existing
            .as_ref()
            .map(|(id, t)| (*id, t.as_deref())),
    );
    modal(
        Form {
            user: user.to_owned(),
            connection: person.connection,
            request: Request::SendPrototypeLocal {
                project: project_id,
                media: media_id,
                title,
                source: clicked_thread(raw),
            },
        },
        "Send to local agent",
        "Send to local agent",
        blocks,
    )
}

/// Handles `view_submission` synchronously so Slack receives `response_action: "update"` with the
/// Studio thread link (or a disconnected fallback modal) immediately.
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
    let note = word(&values[NOTE_FIELD][NOTE_FIELD]["value"]);
    if let Some(text) = note
        && text.chars().count() > NOTE_MAX
    {
        return Ok(Json(json!({
            "response_action": "errors",
            "errors": { (NOTE_FIELD): "Keep your note under 2,000 characters." }
        }))
        .into_response());
    }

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
    let existing = find_reusable_thread_in_tx(
        state,
        &mut tx,
        grant.actor_id,
        org_id,
        project_id,
        media_id,
    )
    .await?;

    let (thread_id, subscription, reused_existing) = if let Some((thread_id, _)) = existing {
        let Some(subscription) =
            build::receiver(&mut *tx, grant.actor_id, org_id, project_id, Some(thread_id)).await?
        else {
            tx.rollback().await?;
            return Ok(update_response(disconnected_modal(origin, media_id)));
        };
        (thread_id, subscription, true)
    } else {
        // Check build::receiver(..., None) BEFORE creating a thread so a disconnected agent
        // never leaves an orphan thread behind.
        let Some(subscription) =
            build::receiver(&mut *tx, grant.actor_id, org_id, project_id, None).await?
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

    let body = handoff_body(&display_title, media_id, note);
    conversation::record(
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
            operation: format!("proto-handoff:{view_id}"),
        },
    )
    .await?;

    tx.commit().await?;

    if !reused_existing {
        workspace::log_thread_created(grant.actor_id, org_id, Some(project_id), thread_id);
    }

    // Best effort, after the modal update so Slack's 3-second limit never waits on it: reply where
    // the button was clicked, then send a DM receipt so the member keeps a direct link.
    tokio::spawn(confirm_in_slack(
        state.clone(),
        install,
        Handoff {
            org: org_id,
            actor: grant.actor_id,
            user: user.to_owned(),
            title: display_title.clone(),
            thread: thread_id,
            reused_existing,
            source,
        },
    ));

    Ok(update_response(done_modal(
        origin,
        &display_title,
        thread_id,
        reused_existing,
    )))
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
    let fallback = format!("{title} sent to your local agent: {url}");
    let blocks = receipt_blocks(
        origin,
        &title,
        thread,
        reused_existing,
        sync.as_ref().map(|link| link.permalink.as_str()),
    );
    if let Err(error) = api::post_blocks(&install.token, &user, None, &fallback, blocks).await {
        tracing::debug!(%error, "Slack prototype local handoff receipt DM unavailable");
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
        assert_eq!(single["text"]["text"], "Send to local agent");
        assert_eq!(single["value"], format!("{project}:{media}"));
        assert!(handles(single["action_id"].as_str().unwrap()));

        let first = send_local_button(0, 2, project, media, "Pricing Simulator");
        let second = send_local_button(1, 2, project, media, "Checkout Flow");
        assert_eq!(first["action_id"], SEND_PROTOTYPE_LOCAL);
        assert_eq!(first["text"]["text"], "Send to agent: Pricing Simulator");
        assert_eq!(second["action_id"], format!("{SEND_PROTOTYPE_LOCAL}:1"));
        assert_eq!(second["text"]["text"], "Send to agent: Checkout Flow");
        assert!(handles(second["action_id"].as_str().unwrap()));
        assert!(!contains_quote_indent(&single));
        assert!(!contains_quote_indent(&second));
    }

    #[test]
    fn send_request_keeps_the_clicked_thread_and_reads_open_modals() {
        let (project, media) = (Uuid::new_v4(), Uuid::new_v4());
        let legacy = json!({"SendPrototypeLocal": {"project": project, "media": media, "title": "Pricing"}});
        let Request::SendPrototypeLocal { source, .. } =
            serde_json::from_value(legacy.clone()).expect("modal opened before the deploy")
        else {
            panic!("expected SendPrototypeLocal");
        };
        assert_eq!(source, None);
        let without = Request::SendPrototypeLocal {
            project,
            media,
            title: "Pricing".into(),
            source: None,
        };
        assert_eq!(serde_json::to_value(&without).unwrap(), legacy);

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
            ack_text("U1", "Pricing", Some("https://slack.com/archives/C/p1"), url),
            format!(
                "<@U1> sent *Pricing* to their local agent · <https://slack.com/archives/C/p1|Follow in Slack> · {open}"
            )
        );
        assert_eq!(
            ack_text("U1", "Pricing", None, url),
            format!("<@U1> sent *Pricing* to their local agent · {open}")
        );

        let hostile = ack_text("U1", "A & B\n> <!channel> *x* @here", None, url);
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
        assert_eq!(ack_sync_url(Some(&sync), "C1", true), None, "shared outside");
        assert_eq!(ack_sync_url(Some(&sync), "CSYNC", false), None, "already there");
        assert_eq!(ack_sync_url(None, "C1", false), None, "sync is off");
    }

    #[test]
    fn direct_message_receipt_is_not_a_duplicate() {
        assert!(needs_dm_receipt(false, Some("C1")), "channel reply keeps the receipt");
        assert!(needs_dm_receipt(false, None), "no reply keeps the receipt");
        assert!(!needs_dm_receipt(false, Some("D1")), "reply is already in the DM");
        assert!(!needs_dm_receipt(true, Some("C1")), "Home only");
        assert!(!needs_dm_receipt(true, None), "Home only");
    }

    #[test]
    fn disconnected_modal_links_to_agents_settings_and_includes_read_media_fallback() {
        let media = Uuid::new_v4();
        let view = disconnected_modal("https://hamster.example.com/", media);
        let serialized = view.to_string();
        assert!(serialized.contains("https://hamster.example.com/#settings/agents"));
        assert!(serialized.contains(&format!("read media/{media}")));
        assert!(!contains_quote_indent(&view));
    }

    #[test]
    fn confirm_and_done_modals_cover_case_a_and_case_b_with_zero_quote_indents() {
        let thread = Uuid::new_v4();
        let media = Uuid::new_v4();

        // Case (b): new project thread disclosure
        let new_blocks = confirm_blocks("https://hamster.example.com/", "Pricing Simulator", None);
        let new_text = new_blocks[0]["text"]["text"].as_str().unwrap();
        assert!(
            new_text.contains(
                "Attaches this prototype to a new project thread (visible to project members) and queues it for your local agent."
            ),
            "{new_text}"
        );
        assert!(!contains_quote_indent(&json!(new_blocks)));

        // Case (a): existing project thread reuse disclosure
        let reuse_blocks = confirm_blocks(
            "https://hamster.example.com/",
            "Pricing Simulator",
            Some((thread, Some("Pricing work"))),
        );
        let reuse_text = reuse_blocks[0]["text"]["text"].as_str().unwrap();
        assert!(reuse_text.contains(&format!("https://hamster.example.com/threads/{thread}")));
        assert!(reuse_text.contains("Reuses"));
        assert!(!contains_quote_indent(&json!(reuse_blocks)));

        // Done modal & DM receipt
        let done = done_modal("https://hamster.example.com/", "Pricing Simulator", thread, false);
        assert!(
            done.to_string()
                .contains(&format!("https://hamster.example.com/threads/{thread}"))
        );
        assert!(!contains_quote_indent(&done));

        let dm = receipt_blocks("https://hamster.example.com/", "Pricing Simulator", thread, true, None);
        assert!(!json!(&dm).to_string().contains("Follow in Slack"));
        let synced = receipt_blocks(
            "https://hamster.example.com/",
            "Pricing Simulator",
            thread,
            true,
            Some("https://slack.com/archives/CSYNC/p1"),
        );
        assert!(
            json!(&synced).to_string().contains(
                "|Open thread in Hamster> · <https://slack.com/archives/CSYNC/p1|Follow in Slack>"
            )
        );
        assert!(!contains_quote_indent(&json!(synced)));
        assert!(
            json!(&dm)
                .to_string()
                .contains(&format!("https://hamster.example.com/threads/{thread}"))
        );
        assert!(!contains_quote_indent(&json!(dm)));

        // Handoff body includes read media/<id> and optional user note
        let body = handoff_body("Pricing Simulator", media, Some("Use Tailwind tokens."));
        assert!(body.contains(&format!("read media/{media}")));
        assert!(body.contains("Use Tailwind tokens."));
    }
}

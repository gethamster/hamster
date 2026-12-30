//! Native Slack `Share externally` modal and 1-click revocation for Chief HTML prototypes.
//!
//! Enforces fail-closed ACLs on every surface:
//! 1. `install.org_id == project.org_id`, `media.org_id == install.org_id`, `media.project_id == project_id`,
//! 2. Creator-only minting (`media.uploader == actor_id`), creator or org-admin revocation,
//! 3. `slack_member_proven` (rejects guests, Slack Connect externals, and deactivated users),
//! 4. Organization admin kill-switch (`media::share_link::org_sharing_enabled`).
use super::*;
use crate::chat::status::Status;
use crate::media::{self, Kind, State, share_link};
use chrono::{DateTime, Utc};

pub(crate) const SHARE_PROTOTYPE: &str = "hamster_share_prototype";
pub(crate) const REVOKE_PROTOTYPE_SHARE: &str = "hamster_revoke_prototype_share";
pub(super) const TTL_FIELD: &str = "ttl_days";
const MAX_ACTIVE_LINKS_SHOWN: usize = 3;

const NON_CREATOR_NOTICE: &str =
    "Only the person who created this prototype can create an external share link.";
const NON_MEMBER_NOTICE: &str =
    "Only full workspace members can create or manage external prototype share links.";
const NON_PROTOTYPE_NOTICE: &str =
    "Only HTML prototypes created by Hamster can be shared with external links.";

pub(crate) fn is_share_action(key: &str) -> bool {
    key == SHARE_PROTOTYPE || key.starts_with("hamster_share_prototype:")
}

pub(crate) fn is_revoke_action(key: &str) -> bool {
    key == REVOKE_PROTOTYPE_SHARE || key.starts_with("hamster_revoke_prototype_share:")
}

pub(super) fn handles(key: &str) -> bool {
    is_share_action(key) || is_revoke_action(key)
}

/// Builds a compact Slack Block Kit `Share externally` button for a Chief HTML prototype.
/// Multi-prototype replies suffix `:1`, `:2` so every button keeps a unique `action_id`.
pub(crate) fn share_button(
    idx: usize,
    total: usize,
    project_id: Uuid,
    media_id: Uuid,
    caption: &str,
) -> Value {
    let action_id = if idx == 0 {
        SHARE_PROTOTYPE.to_owned()
    } else {
        format!("{SHARE_PROTOTYPE}:{idx}")
    };
    let trimmed = caption.trim();
    let label = if total <= 1 || trimmed.is_empty() {
        "Share externally".to_owned()
    } else {
        format!("Share: {}", cut(trimmed, 40))
    };
    button(&label, &action_id, &format!("{project_id}:{media_id}"))
}

pub(crate) fn parse_share_value(value: &str) -> Option<(Uuid, Uuid)> {
    let mut parts = value.trim().split(':');
    let project_id = parts.next()?.parse::<Uuid>().ok()?;
    let media_id = parts.next()?.parse::<Uuid>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((project_id, media_id))
}

pub(crate) fn parse_revoke_value(value: &str) -> Option<(Uuid, Uuid, Uuid)> {
    let mut parts = value.trim().split(':');
    let project_id = parts.next()?.parse::<Uuid>().ok()?;
    let media_id = parts.next()?.parse::<Uuid>().ok()?;
    let link_id = parts.next()?.parse::<Uuid>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((project_id, media_id, link_id))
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

fn mrkdwn_notice(title: &str, text: &str) -> Value {
    json!({
        "type": "modal",
        "title": plain(&cut(title, 24)),
        "close": plain("Close"),
        "blocks": [mrkdwn_section(text)]
    })
}

fn disabled_notice(origin: &str) -> Value {
    let settings_url = format!(
        "{}/#settings/organization-agents",
        origin.trim_end_matches('/')
    );
    mrkdwn_notice(
        "Sharing disabled",
        &format!(
            "External prototype share links are disabled for this organization. An organization admin can enable them in <{settings_url}|Settings → Organization → Agents>."
        ),
    )
}

fn format_expiry(expires_at: DateTime<Utc>) -> String {
    expires_at.format("%b %-d, %Y at %H:%M UTC").to_string()
}

fn update_response(view: Value) -> Response {
    Json(json!({"response_action": "update", "view": view})).into_response()
}

/// Fail-closed org + project + media scope check. Returns `(install_org_id, item)`.
pub(super) async fn verify_prototype_scope(
    state: &AppState,
    install: &Install,
    project_id: Uuid,
    media_id: Uuid,
) -> AppResult<(Uuid, media::Item)> {
    let install_org: Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id = $1 AND revoked_at IS NULL")
            .bind(install.id)
            .fetch_optional(&state.pool)
            .await?;
    let Some(org_id) = install_org else {
        return Err(AppError::Forbidden);
    };
    let project_org: Option<Uuid> = sqlx::query_scalar("SELECT org_id FROM projects WHERE id = $1")
        .bind(project_id)
        .fetch_optional(&state.pool)
        .await?;
    if project_org != Some(org_id) {
        return Err(AppError::Forbidden);
    }
    let item = media::item(state, media_id).await?;
    if item.org != org_id || item.project != project_id {
        return Err(AppError::Forbidden);
    }
    Ok((org_id, item))
}

pub(super) fn prototype_title(caption: &str) -> String {
    let trimmed = caption.trim();
    if trimmed.is_empty() {
        "Interactive prototype".to_owned()
    } else {
        cut(trimmed, 120)
    }
}

fn revoke_button(
    action_id: &str,
    label: &str,
    project_id: Uuid,
    media_id: Uuid,
    link_id: Uuid,
) -> Value {
    json!({
        "type": "button",
        "action_id": action_id,
        "style": "danger",
        "text": plain(label),
        "value": format!("{project_id}:{media_id}:{link_id}")
    })
}

fn result_modal(
    title: &str,
    project_id: Uuid,
    media_id: Uuid,
    link: &share_link::ShareLink,
) -> Value {
    let expiry = format_expiry(link.expires_at);
    let escaped_title = super::super::escaped(title);
    json!({
        "type": "modal",
        "title": plain("Share link created"),
        "close": plain("Done"),
        "blocks": [
            mrkdwn_section(&format!(
                "*{escaped_title}*\nAnyone with this link can view only this isolated prototype until *{expiry}*."
            )),
            mrkdwn_section(&format!("```{}```", link.url)),
            {
                "type": "actions",
                "elements": [
                    revoke_button(
                        REVOKE_PROTOTYPE_SHARE,
                        "Revoke link",
                        project_id,
                        media_id,
                        link.id,
                    )
                ]
            }
        ]
    })
}

fn receipt_blocks(
    title: &str,
    project_id: Uuid,
    media_id: Uuid,
    link: &share_link::ShareLink,
) -> Vec<Value> {
    let expiry = format_expiry(link.expires_at);
    let escaped_title = super::super::escaped(title);
    vec![
        mrkdwn_section(&format!(
            "{} External share link created for *{escaped_title}*\n{}\nExpires *{expiry}*.",
            Status::Done.icon(),
            link.url
        )),
        json!({
            "type": "actions",
            "elements": [
                revoke_button(
                    REVOKE_PROTOTYPE_SHARE,
                    "Revoke link",
                    project_id,
                    media_id,
                    link.id,
                )
            ]
        }),
    ]
}

fn revoked_modal() -> Value {
    mrkdwn_notice(
        "Link revoked",
        "This external prototype share link has been revoked. Anyone visiting it will now receive a 404.",
    )
}

fn revoked_receipt_blocks() -> Vec<Value> {
    vec![mrkdwn_section(&Status::Ended.label(
        "*Link revoked* — this external prototype share link is no longer active.",
    ))]
}

/// The link lifetime choice a `SharePrototype` submission reads: this modal's, and the
/// `Build prototype` modal's when it offers sharing for feedback instead.
pub(super) fn ttl_input() -> Value {
    let ttl_options = vec![
        option("1 day", "1"),
        option("7 days (default)", "7"),
        option("14 days", "14"),
        option("30 days", "30"),
    ];
    input(
        "Link expires in",
        select(TTL_FIELD, ttl_options, Some("7")),
        false,
    )
}

/// Opens the `Share prototype` modal when a user clicks `Share externally` on a Slack reply.
pub(super) async fn form(
    state: &AppState,
    install: &Install,
    user: &str,
    person: &Member,
    raw: &Value,
) -> AppResult<Value> {
    let (project_id, media_id) = word(&raw["actions"][0]["value"])
        .and_then(parse_share_value)
        .ok_or(AppError::Forbidden)?;
    let (org_id, item) = verify_prototype_scope(state, install, project_id, media_id).await?;
    let grant = grant(state, install.id, user, project_id, person.connection).await?;
    if !worker::slack_member_proven(state, install, &grant).await? {
        return Ok(notice(NON_MEMBER_NOTICE));
    }
    if item.kind != Kind::Html
        || item.state != State::Ready
        || !share_link::is_chief_prototype(&state.pool, item.id).await?
    {
        return Ok(notice(NON_PROTOTYPE_NOTICE));
    }
    if item.uploader != grant.actor_id {
        return Ok(notice(NON_CREATOR_NOTICE));
    }
    if !share_link::org_sharing_enabled(&state.pool, org_id).await? {
        return Ok(disabled_notice(state.config.origin()));
    }

    let (_, _, _, links) = share_link::list_for_media(state, grant.actor_id, media_id).await?;
    let active_links: Vec<_> = links.into_iter().filter(|l| l.active).collect();
    let title = prototype_title(&item.caption);
    let escaped_title = super::super::escaped(&title);

    let mut blocks = vec![
        mrkdwn_section(&format!(
            "*{escaped_title}*\nPrivate by default. Anyone with this link can view only this isolated prototype until it expires or is revoked."
        )),
        ttl_input(),
    ];

    if !active_links.is_empty() {
        blocks.push(json!({"type": "divider"}));
        blocks.push(mrkdwn_section("*Active external share links*"));
        for (idx, link) in active_links.iter().take(MAX_ACTIVE_LINKS_SHOWN).enumerate() {
            let action_id = if idx == 0 {
                REVOKE_PROTOTYPE_SHARE.to_owned()
            } else {
                format!("{REVOKE_PROTOTYPE_SHARE}:{idx}")
            };
            let expiry = format_expiry(link.expires_at);
            blocks.push(json!({
                "type": "section",
                "text": {
                    "type": "mrkdwn",
                    "text": format!("<{}|Open link> · Expires {expiry}", link.url)
                },
                "accessory": revoke_button(&action_id, "Revoke", project_id, media_id, link.id)
            }));
        }
    }

    modal(
        Form {
            user: user.to_owned(),
            connection: person.connection,
            request: Request::SharePrototype {
                project: project_id,
                media: media_id,
                title,
            },
        },
        "Share prototype",
        "Create share link",
        blocks,
    )
}

/// Handles `view_submission` for the `Share prototype` modal directly so Slack receives
/// `response_action: "update"` with the minted URL and 1-click Revoke button immediately.
pub(super) async fn submit_view(
    state: &AppState,
    install_id: Uuid,
    user: &str,
    connection: Uuid,
    project_id: Uuid,
    media_id: Uuid,
    title: &str,
    values: &Value,
) -> AppResult<Response> {
    let ttl_days = match selection(values, TTL_FIELD).and_then(|v| v.parse::<i64>().ok()) {
        Some(days) if share_link::validate_ttl_days(Some(days)).is_ok() => days,
        _ => {
            return Ok(Json(json!({
                "response_action": "errors",
                "errors": { (TTL_FIELD): "Choose an expiration between 1 and 30 days." }
            }))
            .into_response());
        }
    };

    let Some(install) = crate::chat::install(state, install_id).await? else {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };
    let (org_id, item) = match verify_prototype_scope(state, &install, project_id, media_id).await {
        Ok(found) => found,
        Err(AppError::Forbidden | AppError::NotFound) => {
            return Ok(update_response(notice(
                "You can't share this prototype. Check your access in Hamster.",
            )));
        }
        Err(error) => return Err(error),
    };
    let grant = match grant(state, install.id, user, project_id, connection).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized) => return Ok(update_response(notice(LINK))),
        Err(AppError::Forbidden | AppError::NotFound) => {
            return Ok(update_response(notice(
                "You can't share this prototype. Check your access in Hamster.",
            )));
        }
        Err(error) => return Err(error),
    };
    if !worker::slack_member_proven(state, &install, &grant).await? {
        return Ok(update_response(notice(NON_MEMBER_NOTICE)));
    }
    if item.uploader != grant.actor_id {
        return Ok(update_response(notice(NON_CREATOR_NOTICE)));
    }
    if !share_link::org_sharing_enabled(&state.pool, org_id).await? {
        return Ok(update_response(disabled_notice(state.config.origin())));
    }

    let link = match share_link::mint(
        state,
        grant.actor_id,
        media_id,
        Some(ttl_days),
        Some(grant.id),
    )
    .await
    {
        Ok(link) => link,
        Err(AppError::Forbidden) => return Ok(update_response(notice(NON_CREATOR_NOTICE))),
        Err(AppError::Invalid(reason)) => return Ok(update_response(notice(&reason))),
        Err(error) => return Err(error),
    };

    let display_title = if title.trim().is_empty() {
        prototype_title(&item.caption)
    } else {
        title.to_owned()
    };

    // Best-effort DM receipt so the creator keeps the copyable link + 1-click Revoke button
    // after closing the modal. Never blocks or fails the modal update. Not sent on Home only:
    // the Share form lists the active links with Revoke.
    let receipt_state = state.clone();
    let actor = grant.actor_id;
    let token = install.token.clone();
    let dm_user = user.to_owned();
    let dm_fallback = format!(
        "External share link for {display_title}: {} (expires {})",
        link.url,
        format_expiry(link.expires_at)
    );
    let dm_blocks = receipt_blocks(&display_title, project_id, media_id, &link);
    tokio::spawn(async move {
        if !matches!(home_only(&receipt_state, org_id, actor).await, Ok(false)) {
            return;
        }
        if let Err(error) = api::post_blocks(&token, &dm_user, None, &dm_fallback, dm_blocks).await
        {
            tracing::debug!(%error, "Slack external share receipt DM unavailable");
        }
    });

    Ok(update_response(result_modal(
        &display_title,
        project_id,
        media_id,
        &link,
    )))
}

/// Handles 1-click `Revoke` / `Revoke link` from either the Slack modal or the DM receipt.
pub(super) async fn revoke(
    state: &AppState,
    install: &Install,
    user: &str,
    raw: &Value,
) -> AppResult<()> {
    let team = word(&raw["team"]["id"]).ok_or(AppError::Forbidden)?;
    let (project_id, media_id, link_id) = word(&raw["actions"][0]["value"])
        .and_then(parse_revoke_value)
        .ok_or(AppError::Forbidden)?;
    let person = member(state, install.id, user, team).await?;
    let (_org_id, _item) = verify_prototype_scope(state, install, project_id, media_id).await?;
    let grant = grant(state, install.id, user, project_id, person.connection).await?;
    if !worker::slack_member_proven(state, install, &grant).await? {
        if let Some(view_id) = word(&raw["view"]["id"]) {
            let hash = word(&raw["view"]["hash"]);
            api::views_update_with_hash(&install.token, view_id, hash, notice(NON_MEMBER_NOTICE))
                .await?;
        }
        return Ok(());
    }

    match share_link::revoke(state, grant.actor_id, media_id, link_id).await {
        Ok(_) => {
            if let Some(view_id) = word(&raw["view"]["id"]) {
                let hash = word(&raw["view"]["hash"]);
                api::views_update_with_hash(&install.token, view_id, hash, revoked_modal()).await?;
            } else if let (Some(channel), Some(ts)) =
                (word(&raw["channel"]["id"]), word(&raw["message"]["ts"]))
            {
                api::update_blocks(
                    &install.token,
                    channel,
                    ts,
                    "Link revoked — this external prototype share link is no longer active.",
                    revoked_receipt_blocks(),
                )
                .await?;
            }
            Ok(())
        }
        Err(AppError::Forbidden) => {
            if let Some(view_id) = word(&raw["view"]["id"]) {
                let hash = word(&raw["view"]["hash"]);
                api::views_update_with_hash(
                    &install.token,
                    view_id,
                    hash,
                    notice(
                        "Only the prototype creator or an organization admin can revoke this link.",
                    ),
                )
                .await?;
            }
            Ok(())
        }
        Err(AppError::NotFound) => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_share_and_revoke_values_and_builds_unique_button_action_ids() {
        let project = Uuid::new_v4();
        let media = Uuid::new_v4();
        let link = Uuid::new_v4();

        assert_eq!(
            parse_share_value(&format!("{project}:{media}")),
            Some((project, media))
        );
        assert!(parse_share_value(&format!("{project}")).is_none());
        assert!(parse_share_value(&format!("{project}:{media}:{link}")).is_none());

        assert_eq!(
            parse_revoke_value(&format!("{project}:{media}:{link}")),
            Some((project, media, link))
        );
        assert!(parse_revoke_value(&format!("{project}:{media}")).is_none());

        let single = share_button(0, 1, project, media, "Pricing Simulator");
        assert_eq!(single["action_id"], SHARE_PROTOTYPE);
        assert_eq!(single["text"]["text"], "Share externally");
        assert_eq!(single["value"], format!("{project}:{media}"));
        assert!(handles(single["action_id"].as_str().unwrap()));

        let first = share_button(0, 2, project, media, "Pricing Simulator");
        let second = share_button(1, 2, project, media, "Checkout Flow");
        assert_eq!(first["action_id"], SHARE_PROTOTYPE);
        assert_eq!(first["text"]["text"], "Share: Pricing Simulator");
        assert_eq!(second["action_id"], format!("{SHARE_PROTOTYPE}:1"));
        assert_eq!(second["text"]["text"], "Share: Checkout Flow");
        assert!(handles(second["action_id"].as_str().unwrap()));
        assert!(handles(REVOKE_PROTOTYPE_SHARE));
        assert!(handles(&format!("{REVOKE_PROTOTYPE_SHARE}:2")));
    }

    #[test]
    fn disabled_notice_links_to_organization_agents_settings() {
        let view = disabled_notice("https://hamster.example.com/");
        let text = view["blocks"][0]["text"]["text"].as_str().unwrap();
        assert!(text.contains("https://hamster.example.com/#settings/organization-agents"));
    }
}

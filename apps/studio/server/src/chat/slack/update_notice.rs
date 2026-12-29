//! One-time org-admin Slack DM and shared Block Kit payload for Slack app manifest updates.
//!
//! Only Hamster-managed installs (`app_id IS NOT NULL`) whose `app_version < MANIFEST_VERSION`
//! receive update notices. Manual installs (`app_id IS NULL`) are never notified.
use super::{MANIFEST_VERSION, api, cut, update_notes};
use crate::{AppState, error::AppResult, system_mcp::links::SettingsPage};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

pub(crate) const UPDATE_ACTION_ID: &str = "update_slack_app";
const MAX_CANDIDATES_PER_TICK: i64 = 50;
/// Release notes shown in the pending card; the rest are counted.
const MAX_NOTES: usize = 6;
/// How long a direct apply has to edit its own cards (with the admin's name) before the
/// sweep edits them without one.
const SWEEP_GRACE: &str = "2 minutes";
/// Cards older than this are left as they are: Slack may no longer allow the edit.
const SWEEP_MAX_AGE: &str = "30 days";

fn plain(text: &str) -> Value {
    json!({"type": "plain_text", "text": system_secret_redact::redact_secrets(text)})
}

/// Builds `{origin}/#settings/organization-agents`, returning `None` when `origin` is empty
/// or not a valid HTTP(S) URL.
pub(crate) fn settings_url(origin: &str) -> Option<String> {
    let trimmed = origin.trim().trim_end_matches('/');
    let parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    Some(SettingsPage::OrganizationAgents.url(trimmed))
}

fn update_button(url: &str) -> Value {
    json!({
        "type": "button",
        "action_id": UPDATE_ACTION_ID,
        "text": plain("Open Settings"),
        "url": url,
    })
}

fn mrkdwn(text: &str) -> Value {
    json!({"type": "mrkdwn", "text": text})
}

/// The release notes as bullets, at most `MAX_NOTES` of them.
fn note_lines(installed: i64, latest: i64) -> Vec<String> {
    let notes = update_notes(installed, latest);
    let mut lines: Vec<String> = notes
        .iter()
        .take(MAX_NOTES)
        .map(|note| format!("• {note}"))
        .collect();
    if notes.len() > MAX_NOTES {
        lines.push(format!("• And {} more.", notes.len() - MAX_NOTES));
    }
    lines
}

/// Builds the compact, quote-free Block Kit DM payload `(fallback_text, blocks)` for an org
/// admin: the versions, what the update adds, and a button to Settings.
pub(crate) fn dm_payload(origin: &str, installed: i64, latest: i64) -> (String, Vec<Value>) {
    let url = settings_url(origin);
    let settings = SettingsPage::OrganizationAgents.label();
    let mut lines = vec!["*Update available*".to_owned()];
    lines.extend(note_lines(installed, latest));
    if url.is_none() {
        lines.push(format!("Open {settings} in Hamster to update."));
    }
    let mut blocks = vec![
        json!({
            "type": "context",
            "elements": [mrkdwn(&format!("Hamster Slack app · v{installed} → v{latest}"))],
        }),
        json!({"type": "section", "text": mrkdwn(&cut(&lines.join("\n"), 2900))}),
    ];
    if let Some(url) = url {
        blocks.push(json!({"type": "actions", "elements": [update_button(&url)]}));
    }
    let fallback = format!(
        "Hamster Slack app update available (v{installed} → v{latest}). Update it in {settings}."
    );
    (fallback, blocks)
}

/// The admin's name as safe bold mrkdwn text, or `None` when nothing is left to show.
fn admin_label(name: &str) -> Option<String> {
    let flat = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(['*', '_', '~', '`'], "");
    let flat = flat.trim();
    (!flat.is_empty()).then(|| crate::chat::thread_list::mrkdwn_escape_text(&cut(flat, 80)))
}

/// The payload that replaces an admin's update DM once the update is applied: who applied it,
/// what it added, and no button.
pub(crate) fn settled_dm_payload(
    from_version: i64,
    applied_version: i64,
    admin_name: Option<&str>,
) -> (String, Vec<Value>) {
    let by = admin_name.and_then(admin_label);
    let check = crate::chat::status::Status::Done.icon();
    let (head, fallback) = match &by {
        Some(name) => (
            format!("*{check} Updated to v{applied_version} by {name}*"),
            format!("Hamster Slack app updated to v{applied_version} by {name}. No action needed."),
        ),
        None => (
            format!("*{check} Updated to v{applied_version}*"),
            format!("Hamster Slack app updated to v{applied_version}. No action needed."),
        ),
    };
    let mut parts: Vec<&str> = update_notes(from_version, applied_version);
    parts.push("No action needed.");
    let blocks = vec![
        json!({"type": "section", "text": mrkdwn(&head)}),
        json!({"type": "context", "elements": [mrkdwn(&cut(&parts.join(" · "), 2000))]}),
    ];
    (fallback, blocks)
}

/// Builds the compact update card shown to org admins at the top of Slack App Home.
pub(crate) fn home_blocks(origin: &str, installed: i64, latest: i64) -> Vec<Value> {
    let (_, mut blocks) = dm_payload(origin, installed, latest);
    blocks.push(json!({"type": "divider"}));
    blocks
}

/// Returns the distinct Slack user IDs of active linked org admins for `install_id` who get
/// direct messages, in one query. An admin on Home only sees the update card on Home instead.
///
/// Fails closed on revoked installs, manual installs (`app_id IS NULL`), revoked links,
/// revoked or expired `agent_connections`, and org-admin permission checks.
pub(crate) async fn linked_org_admins(
    pool: &sqlx::PgPool,
    install_id: Uuid,
) -> AppResult<Vec<String>> {
    let users: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT DISTINCT l.external_user_id \
         FROM chat_installs i \
         JOIN chat_links l \
           ON l.install_id = i.id \
          AND l.revoked_at IS NULL \
         JOIN agent_connections c \
           ON c.id = l.connection_id \
          AND c.actor_id = l.actor_id \
          AND c.org_id = i.org_id \
          AND c.revoked_at IS NULL \
          AND c.expires_at > now() \
         WHERE i.id = $1 \
           AND i.provider = 'slack' \
           AND i.revoked_at IS NULL \
           AND i.app_id IS NOT NULL \
           AND authz_permission_valid(i.org_id, l.actor_id, i.org_id, 'manage_org', false, ARRAY[]::uuid[]) \
           AND {} AND {} \
         ORDER BY l.external_user_id",
        crate::chat::prompts::REACHES,
        crate::chat::prompts::SLACK_OPTED_IN
    ))
    .bind(install_id)
    .fetch_all(pool)
    .await?;
    Ok(users)
}

/// Atomically claims an outdated managed Slack install for update notification across pods.
///
/// Returns `true` only for the single winning pod that transitions `update_notified_version`
/// to `latest_version`.
pub(crate) async fn claim_install_for_notice(
    pool: &sqlx::PgPool,
    install_id: Uuid,
    latest_version: i64,
) -> AppResult<bool> {
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "UPDATE chat_installs \
         SET update_notified_version = $2, updated_at = now() \
         WHERE id = $1 \
           AND revoked_at IS NULL \
           AND app_id IS NOT NULL \
           AND app_version IS NOT NULL \
           AND app_version < $2 \
           AND update_notified_version < $2 \
         RETURNING id",
    )
    .bind(install_id)
    .bind(latest_version)
    .fetch_optional(pool)
    .await?;
    Ok(claimed.is_some())
}

/// Finds active managed Slack installs behind `MANIFEST_VERSION` that have not yet been
/// notified for it, claims each install that has at least one linked org admin, and sends
/// a one-time DM to each linked org admin.
pub(crate) async fn notify_pending(state: &AppState) -> AppResult<usize> {
    let latest = MANIFEST_VERSION;
    let candidates = sqlx::query(
        "SELECT id, org_id, token_reference, app_version \
         FROM chat_installs \
         WHERE provider = 'slack' \
           AND revoked_at IS NULL \
           AND app_id IS NOT NULL \
           AND app_version IS NOT NULL \
           AND app_version < $1 \
           AND update_notified_version < $1 \
         ORDER BY created_at, id \
         LIMIT $2",
    )
    .bind(latest)
    .bind(MAX_CANDIDATES_PER_TICK)
    .fetch_all(&state.pool)
    .await?;

    let mut sent = 0usize;
    for row in candidates {
        let install_id: Uuid = row.get("id");
        let org_id: Uuid = row.get("org_id");
        let token_reference: String = row.get("token_reference");
        let app_version: i64 = row.get("app_version");

        let admins = linked_org_admins(&state.pool, install_id).await?;
        if admins.is_empty() {
            // Do not burn update_notified_version until at least one org admin gets direct messages.
            continue;
        }
        if !claim_install_for_notice(&state.pool, install_id, latest).await? {
            continue;
        }

        let token = match crate::variables::secret_store::read(install_id, &token_reference).await {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(
                    %org_id,
                    %install_id,
                    %error,
                    "could not read Slack bot token for update notice"
                );
                continue;
            }
        };

        let (fallback, blocks) = dm_payload(state.config.origin(), app_version, latest);
        for admin_user_id in admins {
            match api::send_dm_blocks(&token, &admin_user_id, &fallback, blocks.clone()).await {
                Ok((channel, ts)) => {
                    sent += 1;
                    let message = NoticeMessage {
                        channel_id: channel,
                        message_ts: ts,
                        from_version: app_version,
                        target_version: latest,
                        created_at: chrono::Utc::now(),
                    };
                    if let Err(error) = record_notice(&state.pool, install_id, &message).await {
                        tracing::warn!(
                            %org_id,
                            %install_id,
                            user = %admin_user_id,
                            %error,
                            "could not record Slack app update notice DM; it will not be edited when the update is applied"
                        );
                    }
                    tracing::info!(
                        %org_id,
                        %install_id,
                        user = %admin_user_id,
                        from_version = app_version,
                        to_version = latest,
                        "sent Slack app update notice DM to org admin"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        %org_id,
                        %install_id,
                        user = %admin_user_id,
                        %error,
                        "failed to send Slack app update notice DM to org admin"
                    );
                }
            }
        }
    }
    Ok(sent)
}

/// An update DM sent to an org admin, kept in `chat_installs.update_notice_messages` until it
/// is edited to say the update is done.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NoticeMessage {
    pub channel_id: String,
    pub message_ts: String,
    pub from_version: i64,
    pub target_version: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Saves where an admin's update DM landed, so applying the update can edit it. The same
/// message is kept once.
async fn record_notice(
    pool: &sqlx::PgPool,
    install_id: Uuid,
    message: &NoticeMessage,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_installs SET update_notice_messages=COALESCE(update_notice_messages,'[]'::jsonb) || $2::jsonb \
         WHERE id=$1 AND NOT COALESCE(update_notice_messages,'[]'::jsonb) @> jsonb_build_array(jsonb_build_object('channel_id',$3::text,'message_ts',$4::text))",
    )
    .bind(install_id)
    .bind(sqlx::types::Json(vec![message]))
    .bind(&message.channel_id)
    .bind(&message.message_ts)
    .execute(pool)
    .await?;
    Ok(())
}

/// Edits every open update DM of `install` that `applied_version` covers to say the update is
/// done, by `admin_name` when known. Returns how many cards were edited.
///
/// The covered DMs are taken off the install (under a row lock, committed) before any edit,
/// so a sweep and an apply never edit the same card twice. A card Slack will never take is
/// dropped; a rate limit or outage puts it back for the next sweep.
pub(crate) async fn settle_for_install(
    pool: &sqlx::PgPool,
    install_id: Uuid,
    applied_version: i64,
    admin_name: Option<&str>,
) -> AppResult<usize> {
    let Some(token_reference): Option<String> = sqlx::query_scalar(
        "SELECT token_reference FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
    )
    .bind(install_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(0);
    };
    let claimed = claim_notices(pool, install_id, applied_version).await?;
    if claimed.is_empty() {
        return Ok(0);
    }
    let token = match crate::variables::secret_store::read(install_id, &token_reference).await {
        Ok(token) => token,
        Err(error) => {
            reopen(pool, install_id, &claimed).await;
            return Err(error);
        }
    };
    let edited = edit_claimed(
        pool,
        install_id,
        &token,
        claimed,
        applied_version,
        admin_name,
    )
    .await;
    tracing::info!(%install_id, applied_version, edited, "settled Slack app update notices");
    Ok(edited)
}

/// Takes the install's open DMs that `applied_version` covers, leaving the rest.
async fn claim_notices(
    pool: &sqlx::PgPool,
    install_id: Uuid,
    applied_version: i64,
) -> AppResult<Vec<NoticeMessage>> {
    // ponytail: a crash between this commit and the edit leaves those cards unedited.
    let mut tx = pool.begin().await?;
    let stored: Option<sqlx::types::Json<Vec<NoticeMessage>>> = sqlx::query_scalar(
        "SELECT update_notice_messages FROM chat_installs WHERE id=$1 FOR UPDATE",
    )
    .bind(install_id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
    let Some(sqlx::types::Json(stored)) = stored else {
        return Ok(Vec::new());
    };
    let (claimed, remaining): (Vec<_>, Vec<_>) = stored
        .into_iter()
        .partition(|message| message.target_version <= applied_version);
    if claimed.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query("UPDATE chat_installs SET update_notice_messages=$2 WHERE id=$1")
        .bind(install_id)
        .bind((!remaining.is_empty()).then_some(sqlx::types::Json(remaining)))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(claimed)
}

async fn edit_claimed(
    pool: &sqlx::PgPool,
    install_id: Uuid,
    token: &str,
    claimed: Vec<NoticeMessage>,
    applied_version: i64,
    admin_name: Option<&str>,
) -> usize {
    let mut edited = 0;
    let mut later = Vec::new();
    for message in claimed {
        let (fallback, blocks) =
            settled_dm_payload(message.from_version, applied_version, admin_name);
        match api::edit_blocks(
            token,
            &message.channel_id,
            &message.message_ts,
            &fallback,
            blocks,
        )
        .await
        {
            api::Edit::Done => edited += 1,
            api::Edit::Never(code) => tracing::info!(
                %install_id,
                channel = %message.channel_id,
                slack_error = %code,
                "Slack app update notice can no longer be edited"
            ),
            api::Edit::Later => later.push(message),
        }
    }
    reopen(pool, install_id, &later).await;
    edited
}

/// Puts DMs back on the install for the next sweep, in one write.
async fn reopen(pool: &sqlx::PgPool, install_id: Uuid, messages: &[NoticeMessage]) {
    if messages.is_empty() {
        return;
    }
    if let Err(error) = sqlx::query(
        "UPDATE chat_installs SET update_notice_messages=COALESCE(update_notice_messages,'[]'::jsonb) || $2::jsonb WHERE id=$1",
    )
    .bind(install_id)
    .bind(sqlx::types::Json(messages))
    .execute(pool)
    .await
    {
        tracing::warn!(%install_id, %error, count = messages.len(), "Slack app update notices not put back for retry");
    }
}

/// Edits open update DMs of installs that are already current: a missed or failed edit after
/// an apply, or an apply that raced the DM. Runs on the update-notice timer.
pub(crate) async fn settle_stale_notices(state: &AppState) -> AppResult<usize> {
    // Slack may no longer allow editing old cards: drop them.
    sqlx::query(&format!(
        "UPDATE chat_installs SET update_notice_messages=(SELECT jsonb_agg(e) FROM jsonb_array_elements(update_notice_messages) e \
           WHERE (e->>'created_at')::timestamptz > now() - interval '{SWEEP_MAX_AGE}') \
         WHERE provider='slack' AND update_notice_messages IS NOT NULL \
           AND EXISTS (SELECT 1 FROM jsonb_array_elements(update_notice_messages) e \
             WHERE (e->>'created_at')::timestamptz <= now() - interval '{SWEEP_MAX_AGE}')"
    ))
    .execute(&state.pool)
    .await?;
    let due: Vec<(Uuid, i64)> = sqlx::query_as(&format!(
        "SELECT id, app_version FROM chat_installs \
         WHERE provider='slack' AND revoked_at IS NULL AND update_notice_messages IS NOT NULL \
           AND updated_at < now() - interval '{SWEEP_GRACE}' \
           AND EXISTS (SELECT 1 FROM jsonb_array_elements(update_notice_messages) e \
             WHERE (e->>'target_version')::bigint <= app_version) \
         LIMIT $1"
    ))
    .bind(MAX_CANDIDATES_PER_TICK)
    .fetch_all(&state.pool)
    .await?;
    let mut edited = 0;
    for (install_id, version) in due {
        match settle_for_install(&state.pool, install_id, version, None).await {
            Ok(count) => edited += count,
            Err(error) => {
                tracing::warn!(%install_id, %error, "Slack app update notices not settled")
            }
        }
    }
    Ok(edited)
}

/// Edits the install's update DMs in the background after an admin applied the update. Never
/// fails the apply.
pub(crate) fn settle_soon(
    state: &AppState,
    provider: crate::chat::Provider,
    install_id: Uuid,
    applied_version: i64,
    by: Option<Uuid>,
) {
    if provider != crate::chat::Provider::Slack {
        return;
    }
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let name = match by {
            Some(user) => admin_name(&pool, user).await,
            None => None,
        };
        if let Err(error) =
            settle_for_install(&pool, install_id, applied_version, name.as_deref()).await
        {
            tracing::warn!(%install_id, %error, "Slack app update notices not settled; the sweep retries");
        }
    });
}

async fn admin_name(pool: &sqlx::PgPool, user: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT NULLIF(btrim(name), '') FROM users WHERE id = $1")
        .bind(user)
        .fetch_optional(pool)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%user, %error, "could not read the admin's name for the update notice");
            None
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::slack::markdown::find_quote_indent;
    use crate::chat::{Connected, Provider, setup};
    use uuid::Uuid;

    #[test]
    fn settings_url_guards_non_http_and_empty_origins() {
        assert_eq!(
            settings_url("https://foundry.tryhamster.com/"),
            Some("https://foundry.tryhamster.com/#settings/organization-agents".to_owned())
        );
        assert_eq!(
            settings_url("http://127.0.0.1:4173"),
            Some("http://127.0.0.1:4173/#settings/organization-agents".to_owned())
        );
        assert_eq!(settings_url(""), None);
        assert_eq!(settings_url("   "), None);
        assert_eq!(settings_url("javascript:alert(1)"), None);
        assert_eq!(settings_url("not-a-url"), None);
    }

    #[test]
    fn pending_card_is_compact_quote_free_hamster_with_settings_button() {
        let (fallback, blocks) = dm_payload("https://team.tryhamster.dev", 13, MANIFEST_VERSION);
        assert!(fallback.contains("Hamster"));
        assert!(fallback.contains(&format!("v13 → v{MANIFEST_VERSION}")));
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        let serialized = serde_json::to_string(&blocks).unwrap();
        assert!(!serialized.contains("Chief"), "{serialized}");
        assert!(!fallback.contains("Chief"));

        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            format!("Hamster Slack app · v13 → v{MANIFEST_VERSION}")
        );
        let body = blocks[1]["text"]["text"].as_str().unwrap();
        assert!(body.starts_with("*Update available*\n• "), "{body}");
        assert!(body.lines().filter(|l| l.starts_with("• ")).count() <= MAX_NOTES + 1);
        let button = &blocks[2]["elements"][0];
        assert_eq!(blocks[2]["elements"].as_array().unwrap().len(), 1);
        assert_eq!(button["action_id"], UPDATE_ACTION_ID);
        assert_eq!(button["text"]["text"], "Open Settings");
        assert_eq!(
            button["url"],
            "https://team.tryhamster.dev/#settings/organization-agents"
        );

        let home = home_blocks("https://team.tryhamster.dev", 13, MANIFEST_VERSION);
        assert_eq!(home.len(), 4);
        assert_eq!(home[3]["type"], "divider");
        assert_eq!(find_quote_indent(&json!({"blocks": home})), None);

        // Without a usable origin there is no button; the text says where to update.
        let (_, no_url) = dm_payload("", 13, MANIFEST_VERSION);
        assert_eq!(no_url.len(), 2);
        assert!(
            no_url[1]["text"]["text"]
                .as_str()
                .unwrap()
                .ends_with("Open Settings → Organization → Agents in Hamster to update.")
        );

        // Many notes are capped with a count.
        let (_, many) = dm_payload("https://team.tryhamster.dev", 1, MANIFEST_VERSION);
        let body = many[1]["text"]["text"].as_str().unwrap();
        assert_eq!(
            body.lines().filter(|l| l.starts_with("• ")).count(),
            MAX_NOTES + 1
        );
        assert!(body.contains("more."), "{body}");
    }

    #[test]
    fn settled_card_names_the_admin_and_drops_the_button() {
        let (fallback, blocks) = settled_dm_payload(15, MANIFEST_VERSION, Some("Ada  Lovelace"));
        assert_eq!(blocks.len(), 2);
        assert_eq!(
            blocks[0]["text"]["text"],
            format!("*✓ Updated to v{MANIFEST_VERSION} by Ada Lovelace*")
        );
        let context = blocks[1]["elements"][0]["text"].as_str().unwrap();
        assert!(context.ends_with(" · No action needed."), "{context}");
        assert!(!serde_json::to_string(&blocks).unwrap().contains("actions"));
        assert!(!serde_json::to_string(&blocks).unwrap().contains("Chief"));
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        assert_eq!(
            fallback,
            format!(
                "Hamster Slack app updated to v{MANIFEST_VERSION} by Ada Lovelace. No action needed."
            )
        );

        for missing in [None, Some(""), Some("  "), Some("**")] {
            let (fallback, blocks) = settled_dm_payload(15, MANIFEST_VERSION, missing);
            assert_eq!(
                blocks[0]["text"]["text"],
                format!("*✓ Updated to v{MANIFEST_VERSION}*")
            );
            assert!(!fallback.contains(" by "), "{fallback}");
        }

        // Names cannot break the bold, add a link or ping a channel.
        let (_, blocks) = settled_dm_payload(15, MANIFEST_VERSION, Some("*Eve* <!channel>\n&"));
        let head = blocks[0]["text"]["text"].as_str().unwrap();
        assert!(
            !head.contains("<!channel>") && !head.contains('\n'),
            "{head}"
        );
        assert_eq!(head.matches('*').count(), 2, "{head}");
    }

    async fn seed_org_admin(pool: &sqlx::PgPool, org_id: Uuid, name: &str) -> anyhow::Result<Uuid> {
        let user_id = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id, name) VALUES($1, $2)")
            .bind(user_id)
            .bind(name)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id, user_id, kind) VALUES($1, $2, 'member')")
            .bind(org_id)
            .bind(user_id)
            .execute(pool)
            .await?;
        sqlx::query(
            "INSERT INTO authz_grants(id, org_id, resource_id, subject_type, subject_id, role_id, effect) \
             SELECT $1, $2, $2, 'user', $3, id, 'allow' \
             FROM authz_roles \
             WHERE org_id = $2 AND 'manage_org' = ANY(actions) \
             LIMIT 1",
        )
        .bind(Uuid::new_v4())
        .bind(org_id)
        .bind(user_id)
        .execute(pool)
        .await?;
        Ok(user_id)
    }

    async fn link_user(
        pool: &sqlx::PgPool,
        install_id: Uuid,
        org_id: Uuid,
        project_id: Uuid,
        actor_id: Uuid,
        external_user_id: &str,
        link_revoked: bool,
        conn_revoked: bool,
        conn_expired: bool,
    ) -> anyhow::Result<()> {
        let conn_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_connections(id, actor_id, org_id, project_id, client_id, label, expires_at, revoked_at) \
             VALUES($1, $2, $3, $4, 'slack', 'Slack', CASE WHEN $5 THEN now() - interval '1 hour' ELSE now() + interval '30 days' END, CASE WHEN $6 THEN now() ELSE NULL END)",
        )
        .bind(conn_id)
        .bind(actor_id)
        .bind(org_id)
        .bind(project_id)
        .bind(conn_expired)
        .bind(conn_revoked)
        .execute(pool)
        .await?;
        sqlx::query(
            "INSERT INTO chat_links(id, install_id, external_user_id, actor_id, connection_id, revoked_at) \
             VALUES($1, $2, $3, $4, $5, CASE WHEN $6 THEN now() ELSE NULL END)",
        )
        .bind(Uuid::new_v4())
        .bind(install_id)
        .bind(external_user_id)
        .bind(actor_id)
        .bind(conn_id)
        .bind(link_revoked)
        .execute(pool)
        .await?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_linked_org_admins_atomic_claim_zero_admins_manual_and_fresh_seed()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_update_notice", |pool| async move {
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let (owner, editor) =
                crate::system_mcp::events::tests::decider_and_editor(&state).await?;
            let org_id = owner.org_id;
            let project_id = owner.project_id;

            // 1. Fresh install via setup::swap() seeds update_notified_version at app.version.
            let fresh_id = Uuid::new_v4();
            let connected = Connected {
                workspace_id: "T_FRESH".into(),
                workspace_name: "Fresh WS".into(),
                app_user_id: "U_BOT".into(),
            };
            let mut tx = pool.begin().await?;
            setup::swap(
                &mut tx,
                setup::Swap {
                    org: org_id,
                    provider: Provider::Slack,
                    install: fresh_id,
                    token_ref: "tok-fresh".into(),
                    verification_ref: None,
                    connected: &connected,
                    app: Some(setup::MadeApp {
                        id: "A_FRESH",
                        version: MANIFEST_VERSION,
                        client_id: Some("C1"),
                        client_ref: None,
                    }),
                },
            )
            .await?;
            tx.commit().await?;
            let fresh_notified: i64 = sqlx::query_scalar(
                "SELECT update_notified_version FROM chat_installs WHERE id = $1",
            )
            .bind(fresh_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(fresh_notified, MANIFEST_VERSION);
            assert!(!claim_install_for_notice(&pool, fresh_id, MANIFEST_VERSION).await?);

            // 2. Outdated managed install with 0 linked admins does NOT burn update_notified_version.
            let managed_id = Uuid::new_v4();
            sqlx::query("UPDATE chat_installs SET revoked_at = now() WHERE id = $1")
                .bind(fresh_id)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO chat_installs(id, org_id, provider, workspace_id, app_user_id, token_reference, app_id, app_version, update_notified_version) \
                 VALUES($1, $2, 'slack', 'T1', 'U_BOT', 'tok-1', 'A_MANAGED', 13, 0)",
            )
            .bind(managed_id)
            .bind(org_id)
            .execute(&pool)
            .await?;
            assert!(linked_org_admins(&pool, managed_id).await?.is_empty());
            let still_zero: i64 = sqlx::query_scalar(
                "SELECT update_notified_version FROM chat_installs WHERE id = $1",
            )
            .bind(managed_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(still_zero, 0);

            // 3. Single-SQL admin query: includes active org admin, excludes non-admin member,
            //    revoked link, revoked connection, and expired connection.
            let admin_revoked_link = seed_org_admin(&pool, org_id, "Admin RLink").await?;
            let admin_revoked_conn = seed_org_admin(&pool, org_id, "Admin RConn").await?;
            let admin_expired_conn = seed_org_admin(&pool, org_id, "Admin EConn").await?;

            link_user(&pool, managed_id, org_id, project_id, owner.actor_id, "U_ADMIN_OK", false, false, false).await?;
            link_user(&pool, managed_id, org_id, project_id, admin_revoked_link, "U_ADMIN_RLINK", true, false, false).await?;
            link_user(&pool, managed_id, org_id, project_id, admin_revoked_conn, "U_ADMIN_RCONN", false, true, false).await?;
            link_user(&pool, managed_id, org_id, project_id, admin_expired_conn, "U_ADMIN_ECONN", false, false, true).await?;
            link_user(&pool, managed_id, org_id, project_id, editor.actor_id, "U_MEMBER", false, false, false).await?;

            // No saved profile is Balanced: the linked admin gets the notice as a direct message.
            let admins = linked_org_admins(&pool, managed_id).await?;
            assert_eq!(admins, vec!["U_ADMIN_OK".to_owned()]);
            // Home only: no admin gets direct messages, so the notice waits for Home to show it.
            sqlx::query(
                "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) \
                 SELECT DISTINCT i.org_id,l.actor_id,'slack','none' FROM chat_links l \
                 JOIN chat_installs i ON i.id=l.install_id WHERE l.install_id=$1",
            )
            .bind(managed_id)
            .execute(&pool)
            .await?;
            assert!(linked_org_admins(&pool, managed_id).await?.is_empty());
            sqlx::query("UPDATE member_notification_profiles SET profile='balanced' WHERE profile='none'")
                .execute(&pool)
                .await?;

            // 4. Atomic multi-pod claim: first succeeds, second returns false.
            assert!(claim_install_for_notice(&pool, managed_id, MANIFEST_VERSION).await?);
            assert!(!claim_install_for_notice(&pool, managed_id, MANIFEST_VERSION).await?);
            let notified_after: i64 = sqlx::query_scalar(
                "SELECT update_notified_version FROM chat_installs WHERE id = $1",
            )
            .bind(managed_id)
            .fetch_one(&pool)
            .await?;
            assert_eq!(notified_after, MANIFEST_VERSION);

            // 5. Manual install (app_id IS NULL) is skipped by both linked_org_admins and claim.
            let manual_id = Uuid::new_v4();
            sqlx::query("UPDATE chat_installs SET revoked_at = now() WHERE id = $1")
                .bind(managed_id)
                .execute(&pool)
                .await?;
            sqlx::query(
                "INSERT INTO chat_installs(id, org_id, provider, workspace_id, app_user_id, token_reference, app_id, app_version, update_notified_version) \
                 VALUES($1, $2, 'slack', 'T2', 'U_BOT', 'tok-2', NULL, 13, 0)",
            )
            .bind(manual_id)
            .bind(org_id)
            .execute(&pool)
            .await?;
            link_user(&pool, manual_id, org_id, project_id, owner.actor_id, "U_ADMIN_OK", false, false, false).await?;
            assert!(linked_org_admins(&pool, manual_id).await?.is_empty());
            assert!(!claim_install_for_notice(&pool, manual_id, MANIFEST_VERSION).await?);

            Ok(())
        })
        .await
    }

    type Edits = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// Slack's `chat.update`: answers by channel (`C_OK` edits, `C_GONE` is gone, `C_RATE` is
    /// rate limited) and records each body.
    async fn stub_chat_update() -> (String, Edits) {
        let edits = Edits::default();
        let seen = edits.clone();
        let app = axum::Router::new().fallback(move |body: String| {
            let seen = seen.clone();
            async move {
                let answer = if body.contains("C_OK") {
                    json!({"ok": true})
                } else if body.contains("C_GONE") {
                    json!({"ok": false, "error": "message_not_found"})
                } else {
                    json!({"ok": false, "error": "ratelimited"})
                };
                let decoded = url::form_urlencoded::parse(body.as_bytes())
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect::<Vec<_>>()
                    .join("&");
                seen.lock().unwrap().push(decoded);
                axum::Json(answer)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (url, edits)
    }

    async fn open_ids(pool: &sqlx::PgPool, install: Uuid) -> anyhow::Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT e->>'channel_id' FROM chat_installs i, jsonb_array_elements(i.update_notice_messages) e WHERE i.id=$1 ORDER BY 1",
        )
        .bind(install)
        .fetch_all(pool)
        .await?)
    }

    fn message(channel: &str, target: i64, age_days: i64) -> NoticeMessage {
        NoticeMessage {
            channel_id: channel.into(),
            message_ts: "1.000100".into(),
            from_version: 15,
            target_version: target,
            created_at: chrono::Utc::now() - chrono::Duration::days(age_days),
        }
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_notices_follow_swap_and_settle_permanent_but_retry_transient()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_update_settle", |pool| async move {
            let (org, old) = crate::chat::worker::tests::install(&pool).await?;
            sqlx::query("UPDATE chat_installs SET app_id='A1', app_version=15 WHERE id=$1")
                .bind(old)
                .execute(&pool)
                .await?;
            for (channel, target) in [("C_OK", 16), ("C_GONE", 16), ("C_RATE", 16), ("C_NEXT", 17)]
            {
                record_notice(&pool, old, &message(channel, target, 0)).await?;
            }
            // The same message is kept once.
            record_notice(&pool, old, &message("C_OK", 16, 0)).await?;
            assert_eq!(open_ids(&pool, old).await?.len(), 4);

            // A re-consent update swaps the install; the open notices move with it.
            let new = Uuid::new_v4();
            let connected = Connected {
                workspace_id: "T1".into(),
                workspace_name: "WS".into(),
                app_user_id: "UBOT".into(),
            };
            let mut tx = pool.begin().await?;
            setup::swap(
                &mut tx,
                setup::Swap {
                    org,
                    provider: Provider::Slack,
                    install: new,
                    token_ref: "tok-new".into(),
                    verification_ref: None,
                    connected: &connected,
                    app: Some(setup::MadeApp {
                        id: "A1",
                        version: 16,
                        client_id: Some("C1"),
                        client_ref: None,
                    }),
                },
            )
            .await?;
            tx.commit().await?;
            let old_left: Option<Value> =
                sqlx::query_scalar("SELECT update_notice_messages FROM chat_installs WHERE id=$1")
                    .bind(old)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(old_left, None);
            assert_eq!(
                open_ids(&pool, new).await?,
                ["C_GONE", "C_NEXT", "C_OK", "C_RATE"]
            );

            // Applying v16 claims only notices that v16 covers (target <= applied), once,
            // even when two claims race.
            let (first, second) =
                tokio::join!(claim_notices(&pool, new, 16), claim_notices(&pool, new, 16));
            let (first, second) = (first?, second?);
            assert_eq!(first.len() + second.len(), 3, "{first:?} {second:?}");
            assert!(first.is_empty() || second.is_empty());
            let claimed = if first.is_empty() { second } else { first };
            assert_eq!(open_ids(&pool, new).await?, ["C_NEXT"]);

            let _env = api::SLACK_API_URL_LOCK.lock().await;
            let (url, edits) = stub_chat_update().await;
            // SAFETY: test-only override, read back by `api::base()` in this test.
            unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &url) };
            let edited = edit_claimed(&pool, new, "xoxb-test", claimed, 16, Some("Ada")).await;
            unsafe { std::env::remove_var("STUDIO_SLACK_API_URL") };
            let edits = edits.lock().unwrap().clone();
            assert_eq!(edited, 1, "{edits:?}");
            // Edited and gone are dropped; the rate-limited one is back for the sweep.
            assert_eq!(open_ids(&pool, new).await?, ["C_NEXT", "C_RATE"]);

            assert_eq!(edits.len(), 3);
            let ok = edits
                .iter()
                .find(|body| body.contains("C_OK"))
                .expect("C_OK edit");
            assert!(ok.contains("1.000100"), "{ok}");
            assert!(ok.contains("Updated to v16 by Ada"), "{ok}");
            assert!(!ok.contains("actions"), "{ok}");

            // The sweep drops cards too old to edit; the install was just updated, so its
            // open cards wait out the grace period.
            record_notice(&pool, new, &message("C_OLD", 99, 40)).await?;
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            assert_eq!(settle_stale_notices(&state).await?, 0);
            assert_eq!(open_ids(&pool, new).await?, ["C_NEXT", "C_RATE"]);
            Ok(())
        })
        .await
    }
}

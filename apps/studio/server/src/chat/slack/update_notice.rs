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
        "text": plain("Update Slack app"),
        "url": url,
    })
}

fn notice_mrkdwn(installed: i64, latest: i64, has_button: bool) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "*Hamster Slack app update available* (v{installed} → v{latest})"
    ));
    for note in update_notes(installed, latest) {
        lines.push(format!("• {note}"));
    }
    if !has_button {
        lines.push(format!(
            "Open {} in Hamster to update.",
            SettingsPage::OrganizationAgents.label()
        ));
    }
    cut(&lines.join("\n"), 2900)
}

/// Builds the quote-free Block Kit DM payload `(fallback_text, blocks)` for an org admin.
pub(crate) fn dm_payload(origin: &str, installed: i64, latest: i64) -> (String, Vec<Value>) {
    let url = settings_url(origin);
    let body = notice_mrkdwn(installed, latest, url.is_some());
    let mut blocks = vec![json!({
        "type": "section",
        "text": { "type": "mrkdwn", "text": body },
    })];
    if let Some(url) = url {
        blocks.push(json!({
            "type": "actions",
            "elements": [update_button(&url)],
        }));
    }
    let fallback = format!(
        "Hamster Slack app update available (v{installed} → v{latest}). Update it in {}.",
        SettingsPage::OrganizationAgents.label()
    );
    (fallback, blocks)
}

/// Builds the compact 2–3 block update card shown to org admins at the top of Slack App Home.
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
                Ok(()) => {
                    sent += 1;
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
    fn payload_is_quote_free_uses_hamster_and_has_update_button() {
        let (fallback, blocks) = dm_payload("https://team.tryhamster.dev", 13, MANIFEST_VERSION);
        assert!(fallback.contains("Hamster"));
        assert!(!fallback.contains("Chief"));
        assert!(fallback.contains(&format!("v13 → v{MANIFEST_VERSION}")));
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);

        let serialized = serde_json::to_string(&blocks).unwrap();
        assert!(serialized.contains("Hamster"));
        assert!(
            !serialized.contains("Chief"),
            "update notice must never mention Chief: {serialized}"
        );
        assert!(serialized.contains("• "));
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1]["type"], "actions");
        assert_eq!(blocks[1]["elements"][0]["type"], "button");
        assert_eq!(blocks[1]["elements"][0]["action_id"], UPDATE_ACTION_ID);
        assert_eq!(blocks[1]["elements"][0]["text"]["text"], "Update Slack app");
        assert_eq!(
            blocks[1]["elements"][0]["url"],
            "https://team.tryhamster.dev/#settings/organization-agents"
        );

        let home = home_blocks("https://team.tryhamster.dev", 13, MANIFEST_VERSION);
        assert_eq!(home.len(), 3);
        assert_eq!(home[2]["type"], "divider");
        assert_eq!(find_quote_indent(&json!({"blocks": home})), None);

        // Non-HTTP origin gracefully omits the URL button.
        let (_, no_url_blocks) = dm_payload("", 13, MANIFEST_VERSION);
        assert_eq!(no_url_blocks.len(), 1);
        assert_eq!(find_quote_indent(&json!({"blocks": no_url_blocks})), None);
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
                    project: Some(project_id),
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
}

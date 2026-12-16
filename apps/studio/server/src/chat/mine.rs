//! A member's own Slack direct-message switch (Settings > Agents): the same per-person setting
//! `/hamster dm off|on` writes (`chat_links.dm_prompts`), through the same `set_dm`. It acts only
//! on the signed-in member's own link, so no member can change another's.
use crate::{
    AppState,
    error::{AppError, AppResult},
    system_mcp::events::updates::member,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/organizations/{org}/chat/slack/direct-messages",
        get(show).put(choose),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choice {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    profile: Option<String>,
}

/// The member's Slack link in the organization's app: (install, chat user, own setting).
async fn own_link(
    state: &AppState,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<(Uuid, String, bool)>> {
    Ok(sqlx::query_as(
        "SELECT i.id,l.external_user_id,l.dm_prompts FROM chat_installs i \
         JOIN chat_links l ON l.install_id=i.id AND l.actor_id=$2 AND l.revoked_at IS NULL \
         WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL AND i.project_id IS NOT NULL \
         ORDER BY l.created_at DESC LIMIT 1",
    )
    .bind(org)
    .bind(member)
    .fetch_optional(&state.pool)
    .await?)
}

#[derive(sqlx::FromRow)]
struct SlackInstallMeta {
    workspace_id: String,
    workspace_name: Option<String>,
    app_id: Option<String>,
    project_name: Option<String>,
}

/// The organization's live Slack install metadata, used for the member-scoped direct-messages view.
async fn live_install(pool: &sqlx::PgPool, org: Uuid) -> AppResult<Option<SlackInstallMeta>> {
    Ok(sqlx::query_as(
        "SELECT i.workspace_id, i.workspace_name, i.app_id, p.name AS project_name \
         FROM chat_installs i \
         LEFT JOIN projects p ON p.id=i.project_id AND p.archived_at IS NULL \
         WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL AND i.project_id IS NOT NULL \
         ORDER BY i.created_at DESC LIMIT 1",
    )
    .bind(org)
    .fetch_optional(pool)
    .await?)
}

/// Build `https://slack.com/app_redirect?app=...&team=...` only when both `app_id` and
/// `workspace_id` are non-empty, URL-encoding both query parameters.
fn open_in_slack_url(app_id: Option<&str>, workspace_id: &str) -> Option<String> {
    let app_id = app_id.map(str::trim).filter(|s| !s.is_empty())?;
    let workspace_id = workspace_id.trim();
    if workspace_id.is_empty() {
        return None;
    }
    url::Url::parse_with_params(
        "https://slack.com/app_redirect",
        &[("app", app_id), ("team", workspace_id)],
    )
    .ok()
    .map(String::from)
}

async fn view(state: &AppState, org: Uuid, member: Uuid) -> AppResult<Value> {
    let install = live_install(&state.pool, org).await?;
    let installed = install.is_some();
    let project_name = install.as_ref().and_then(|i| i.project_name.clone());
    let workspace_name = install.as_ref().and_then(|i| i.workspace_name.clone());
    let app_name = installed.then(|| super::app_name(state.config.origin()));
    let open_url = install
        .as_ref()
        .and_then(|i| open_in_slack_url(i.app_id.as_deref(), &i.workspace_id));
    Ok(match own_link(state, org, member).await? {
        Some((_, _, enabled)) => {
            let profile = crate::system_mcp::events::updates::effective_slack(
                &state.pool,
                org,
                member,
                enabled,
            )
            .await?;
            json!({
                "installed": installed,
                "linked": true,
                "enabled": enabled,
                "adminEnabled": true,
                "profile": profile,
                "projectName": project_name,
                "workspaceName": workspace_name,
                "appName": app_name,
                "openInSlackUrl": open_url,
            })
        }
        None => {
            json!({
                "installed": installed,
                "linked": false,
                "enabled": false,
                "adminEnabled": true,
                "profile": "none",
                "projectName": project_name,
                "workspaceName": workspace_name,
                "appName": app_name,
                "openInSlackUrl": open_url,
            })
        }
    })
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    view(&state, org, member).await.map(Json)
}

async fn choose(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<Choice>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    apply(&state, org, member, input.enabled, input.profile.as_deref())
        .await
        .map(Json)
}

/// Turns `member`'s own direct messages on or off, as `/hamster dm` does.
#[cfg(test)]
async fn set(state: &AppState, org: Uuid, member: Uuid, enabled: bool) -> AppResult<Value> {
    apply(state, org, member, Some(enabled), None).await
}

/// Stores `{enabled}` or `{profile}` through the same Slack write as `/hamster dm`.
async fn apply(
    state: &AppState,
    org: Uuid,
    member: Uuid,
    enabled: Option<bool>,
    profile: Option<&str>,
) -> AppResult<Value> {
    let Some((install, chat_user, _)) = own_link(state, org, member).await? else {
        return Err(AppError::Invalid(
            concat!(
                "Your Slack account is not linked. In Slack, send /hamster updates to the ",
                studio_core::product_name!(),
                " app and open the link it sends."
            )
            .into(),
        ));
    };
    if let Some(profile) = profile {
        if !matches!(profile, "all" | "balanced" | "none") {
            return Err(AppError::Invalid("Choose all, balanced, or none.".into()));
        }
        super::prompts::set_slack_profile(&state.pool, install, &chat_user, profile).await?;
    } else if let Some(enabled) = enabled {
        super::prompts::set_dm(&state.pool, install, &chat_user, enabled).await?;
    } else {
        return Err(AppError::Invalid("Choose enabled or a profile.".into()));
    }
    view(state, org, member).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system_mcp::events::tests as events;

    async fn link(
        pool: &sqlx::PgPool,
        install: Uuid,
        user: &str,
        actor: Uuid,
        connection: Uuid,
    ) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
            .bind(Uuid::new_v4()).bind(install).bind(user).bind(actor).bind(connection).execute(pool).await?;
        Ok(())
    }

    #[test]
    fn open_in_slack_url_encodes_params_and_requires_both_ids() {
        assert_eq!(
            open_in_slack_url(Some("A01+B&C"), "T01/2"),
            Some("https://slack.com/app_redirect?app=A01%2BB%26C&team=T01%2F2".to_owned())
        );
        assert_eq!(open_in_slack_url(None, "T1"), None);
        assert_eq!(open_in_slack_url(Some(""), "T1"), None);
        assert_eq!(open_in_slack_url(Some("   "), "T1"), None);
        assert_eq!(open_in_slack_url(Some("A1"), ""), None);
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_member_switches_only_their_own_slack_direct_messages() -> anyhow::Result<()>
    {
        studio_db::test_util::isolated("chat_dm_switch", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let expected_app_name = super::super::app_name(state.config.origin());
            let bob = events::member(&state, "Bob").await?;
            let ana = events::member(&state, "Ana").await?;
            // Bob's organization has no Slack app yet: nothing to switch and no Slack install fields.
            let none = view(&state, bob.org_id, bob.actor_id).await?;
            assert_eq!(
                (
                    none["installed"].clone(),
                    none["linked"].clone(),
                    none["workspaceName"].clone(),
                    none["appName"].clone(),
                    none["openInSlackUrl"].clone(),
                ),
                (json!(false), json!(false), json!(null), json!(null), json!(null))
            );
            let install = Uuid::new_v4();
            // Default dm_prompts_enabled is false, yet direct messages stay enabled for linked members.
            // Without app_id (an app not made by Hamster), openInSlackUrl stays null.
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','Acme Slack','UBOT','token-ref',5,$3)")
                .bind(install).bind(bob.org_id).bind(bob.project_id).execute(&pool).await?;
            // Not linked yet: a clear refusal, and the view says so.
            let refused = set(&state, bob.org_id, bob.actor_id, false).await;
            assert!(matches!(refused, Err(AppError::Invalid(_))));
            let unlinked = view(&state, bob.org_id, bob.actor_id).await?;
            assert_eq!(unlinked["linked"], false);
            assert_eq!(unlinked["projectName"], "Events");
            assert_eq!(unlinked["workspaceName"], "Acme Slack");
            assert_eq!(unlinked["appName"], expected_app_name);
            assert_eq!(unlinked["openInSlackUrl"], json!(null));
            // Once the install has an app_id, openInSlackUrl is built with URL-encoded app and team.
            sqlx::query("UPDATE chat_installs SET app_id='A01+TEST' WHERE id=$1")
                .bind(install)
                .execute(&pool)
                .await?;
            link(&pool, install, "U1", bob.actor_id, bob.id).await?;
            // The whole object now carries workspaceName, derived appName, and openInSlackUrl.
            assert_eq!(
                view(&state, bob.org_id, bob.actor_id).await?,
                json!({
                    "installed": true,
                    "linked": true,
                    "enabled": true,
                    "adminEnabled": true,
                    "profile": "balanced",
                    "projectName": "Events",
                    "workspaceName": "Acme Slack",
                    "appName": expected_app_name,
                    "openInSlackUrl": "https://slack.com/app_redirect?app=A01%2BTEST&team=T1",
                })
            );
            // Off from Studio, then on from Slack's own command, then off again: one setting.
            assert_eq!(set(&state, bob.org_id, bob.actor_id, false).await?["enabled"], false);
            assert_eq!(super::super::prompts::set_dm(&pool, install, "U1", true).await?, Some(()));
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?["enabled"], true);
            assert_eq!(set(&state, bob.org_id, bob.actor_id, false).await?["enabled"], false);
            assert!(!sqlx::query_scalar::<_, bool>("SELECT dm_prompts FROM chat_links WHERE external_user_id='U1'").fetch_one(&pool).await?);
            // Ana, in another organization with no link here, cannot reach Bob's link or Bob's
            // org Slack install metadata: her own org returns nothing, and requesting Bob's org
            // through the member-scoped route returns NotFound.
            let ana_own = view(&state, ana.org_id, ana.actor_id).await?;
            assert_eq!(
                (
                    ana_own["installed"].clone(),
                    ana_own["workspaceName"].clone(),
                    ana_own["appName"].clone(),
                    ana_own["openInSlackUrl"].clone(),
                ),
                (json!(false), json!(null), json!(null), json!(null))
            );
            let ana_user = CurrentUser {
                user_id: ana.actor_id,
                session_id: Uuid::new_v4(),
            };
            assert!(matches!(
                show(State(state.clone()), ana_user, Path(bob.org_id)).await,
                Err(AppError::NotFound)
            ));
            assert!(matches!(set(&state, ana.org_id, ana.actor_id, true).await, Err(AppError::Invalid(_))));
            assert!(matches!(set(&state, bob.org_id, ana.actor_id, true).await, Err(AppError::Invalid(_))));
            assert!(!sqlx::query_scalar::<_, bool>("SELECT dm_prompts FROM chat_links WHERE external_user_id='U1'").fetch_one(&pool).await?);
            // Off ends the member's chat subscriptions, so a sender is not told a DM went out
            // (`reach` reads those subscriptions); on from Studio starts them again.
            let chat_subscriptions = || async {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat'")
                    .bind(bob.id).fetch_one(&pool).await
            };
            crate::system_mcp::events::chat::ensure(&state).await?;
            set(&state, bob.org_id, bob.actor_id, true).await?;
            crate::system_mcp::events::chat::ensure(&state).await?;
            assert!(chat_subscriptions().await? > 0);
            set(&state, bob.org_id, bob.actor_id, false).await?;
            assert_eq!(chat_subscriptions().await?, 0, "Studio off ends them at once");
            crate::system_mcp::events::chat::ensure(&state).await?;
            assert_eq!(chat_subscriptions().await?, 0, "and the sweep does not restart them");
            // The retired dm_prompts_enabled column does not gate adminEnabled.
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?["adminEnabled"], true);
            Ok(())
        })
        .await
    }
}

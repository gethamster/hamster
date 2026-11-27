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

/// The member's Slack link in the organization's app: (install, chat user, own setting, admin setting).
async fn own_link(
    state: &AppState,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<(Uuid, String, bool, bool)>> {
    Ok(sqlx::query_as(
        "SELECT i.id,l.external_user_id,l.dm_prompts,i.dm_prompts_enabled FROM chat_installs i \
         JOIN chat_links l ON l.install_id=i.id AND l.actor_id=$2 AND l.revoked_at IS NULL \
         WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL AND i.project_id IS NOT NULL \
         ORDER BY l.created_at DESC LIMIT 1",
    )
    .bind(org)
    .bind(member)
    .fetch_optional(&state.pool)
    .await?)
}

/// `installed` false: the organization has no Slack app that sends direct messages, so Studio shows no switch.
/// `linked` false: no Slack link, so there is nothing to switch. `adminEnabled` false: an admin
/// turned direct messages off for the app, so the member's own setting has no effect yet.
/// The project Slack asks run in: the app's project, the same one Organization → Agents sets.
async fn ask_project(pool: &sqlx::PgPool, org: Uuid) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT p.name FROM chat_installs i JOIN projects p ON p.id=i.project_id AND p.archived_at IS NULL \
         WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL AND i.project_id IS NOT NULL \
         ORDER BY i.created_at DESC LIMIT 1",
    )
    .bind(org)
    .fetch_optional(pool)
    .await?)
}

async fn view(state: &AppState, org: Uuid, member: Uuid) -> AppResult<Value> {
    let installed = crate::system_mcp::events::updates::slack_available(&state.pool, org).await?;
    let project_name = ask_project(&state.pool, org).await?;
    Ok(match own_link(state, org, member).await? {
        Some((_, _, enabled, admin_enabled)) => {
            let profile = crate::system_mcp::events::updates::effective_slack(
                &state.pool,
                org,
                member,
                enabled,
            )
            .await?;
            json!({"installed": installed, "linked": true, "enabled": enabled, "adminEnabled": admin_enabled, "profile": profile, "projectName": project_name})
        }
        None => {
            json!({"installed": installed, "linked": false, "enabled": false, "adminEnabled": false, "profile": "none", "projectName": project_name})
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
    let Some((install, chat_user, _, _)) = own_link(state, org, member).await? else {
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_member_switches_only_their_own_slack_direct_messages() -> anyhow::Result<()>
    {
        studio_db::test_util::isolated("chat_dm_switch", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let bob = events::member(&state, "Bob").await?;
            let ana = events::member(&state, "Ana").await?;
            // Bob's organization has no Slack app yet: nothing to switch.
            let none = view(&state, bob.org_id, bob.actor_id).await?;
            assert_eq!((none["installed"].clone(), none["linked"].clone()), (json!(false), json!(false)));
            let install = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,dm_prompts_enabled) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3,true)")
                .bind(install).bind(bob.org_id).bind(bob.project_id).execute(&pool).await?;
            // Not linked yet: a clear refusal, and the view says so.
            let refused = set(&state, bob.org_id, bob.actor_id, false).await;
            assert!(matches!(refused, Err(AppError::Invalid(_))));
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?["linked"], false);
            // The ask project is the app's project, before this member links.
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?["projectName"], "Events");
            link(&pool, install, "U1", bob.actor_id, bob.id).await?;
            // The whole object now also carries profile (already returned) and projectName.
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?, json!({"installed": true, "linked": true, "enabled": true, "adminEnabled": true, "profile": "balanced", "projectName": "Events"}));
            // Off from Studio, then on from Slack's own command, then off again: one setting.
            assert_eq!(set(&state, bob.org_id, bob.actor_id, false).await?["enabled"], false);
            assert_eq!(super::super::prompts::set_dm(&pool, install, "U1", true).await?, Some(()));
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?["enabled"], true);
            assert_eq!(set(&state, bob.org_id, bob.actor_id, false).await?["enabled"], false);
            assert!(!sqlx::query_scalar::<_, bool>("SELECT dm_prompts FROM chat_links WHERE external_user_id='U1'").fetch_one(&pool).await?);
            // Ana, in another organization with no link here, cannot reach Bob's link: her call
            // names her own member, and her own organization has no Slack app.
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
            // The admin's setting shows through when it is off.
            super::super::prompts::set_enabled(&pool, install, false).await?;
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?["adminEnabled"], false);
            Ok(())
        })
        .await
    }
}

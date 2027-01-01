//! A member's own Slack accounts (Settings > Agents): the list of linked accounts with Disconnect,
//! and the direct-message switch, the same per-person setting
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
    routing::{delete, get},
};
use serde::Deserialize;
use serde_json::{Value, json};
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/chat/slack/direct-messages",
            get(show).put(choose),
        )
        .route(
            "/api/v1/organizations/{org}/chat/slack/accounts",
            get(accounts).delete(disconnect_all),
        )
        .route(
            "/api/v1/organizations/{org}/chat/slack/accounts/{link}",
            delete(disconnect),
        )
}

/// How long the list waits for Slack to name an account. Without a name it shows the user id.
const NAME_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Every chat account linked to `member` in the organization's app, oldest first. Each one acts
/// as them, so they can see them all. Never another member's.
async fn linked(
    state: &AppState,
    org: Uuid,
    member: Uuid,
) -> AppResult<Vec<(Uuid, Uuid, String, chrono::DateTime<chrono::Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT l.id,i.id,l.external_user_id,l.created_at FROM chat_installs i \
         JOIN chat_links l ON l.install_id=i.id AND l.actor_id=$2 AND l.revoked_at IS NULL \
         WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL \
         ORDER BY l.created_at,l.id",
    )
    .bind(org)
    .bind(member)
    .fetch_all(&state.pool)
    .await?)
}

async fn accounts(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    account_list(&state, org, member).await.map(Json)
}

async fn account_list(state: &AppState, org: Uuid, member: Uuid) -> AppResult<Value> {
    let linked = linked(state, org, member).await?;
    let Some((_, install, ..)) = linked.first() else {
        return Ok(json!([]));
    };
    let install = super::install(state, *install).await.ok().flatten();
    let install = install.as_ref();
    let rows = linked.iter().map(|(id, _, chat_user, at)| async move {
        let name = match install {
            Some(install) => {
                tokio::time::timeout(NAME_WAIT, install.provider.user_name(install, chat_user))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .flatten()
            }
            None => None,
        };
        json!({"id": id, "userId": chat_user, "name": name, "linkedAt": at})
    });
    Ok(futures::future::join_all(rows).await.into())
}

async fn disconnect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, link)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    end_own(&state, org, member, Some(link)).await.map(Json)
}

async fn disconnect_all(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let member = member(&state, &user, org).await?;
    end_own(&state, org, member, None).await.map(Json)
}

/// Ends one of `member`'s own links, or all of them, and returns what is still linked.
async fn end_own(
    state: &AppState,
    org: Uuid,
    member: Uuid,
    only: Option<Uuid>,
) -> AppResult<Value> {
    let links: Vec<Uuid> = linked(state, org, member)
        .await?
        .into_iter()
        .map(|(link, ..)| link)
        .filter(|link| only.is_none_or(|only| only == *link))
        .collect();
    if links.is_empty() && only.is_some() {
        return Err(AppError::NotFound);
    }
    let mut tx = state.pool.begin().await?;
    super::link::end(&mut tx, &links, Some(super::link::DISCONNECTED_BY_MEMBER)).await?;
    tx.commit().await?;
    account_list(state, org, member).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Choice {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    profile: Option<String>,
}

/// The member's Slack link in the organization's app: (install, chat user).
async fn own_link(state: &AppState, org: Uuid, member: Uuid) -> AppResult<Option<(Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT i.id,l.external_user_id FROM chat_installs i \
         JOIN chat_links l ON l.install_id=i.id AND l.actor_id=$2 AND l.revoked_at IS NULL \
         WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL \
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
}

/// The organization's live Slack install metadata, used for the member-scoped direct-messages view.
async fn live_install(pool: &sqlx::PgPool, org: Uuid) -> AppResult<Option<SlackInstallMeta>> {
    Ok(sqlx::query_as(
        "SELECT i.workspace_id, i.workspace_name, i.app_id \
         FROM chat_installs i \
         WHERE i.org_id=$1 AND i.provider='slack' AND i.revoked_at IS NULL \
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
    let workspace_name = install.as_ref().and_then(|i| i.workspace_name.clone());
    let app_name = installed.then(|| super::app_name(state.config.origin()));
    let open_url = install
        .as_ref()
        .and_then(|i| open_in_slack_url(i.app_id.as_deref(), &i.workspace_id));
    Ok(match own_link(state, org, member).await? {
        Some(_) => {
            let profile =
                crate::system_mcp::events::updates::effective_slack(&state.pool, org, member)
                    .await?;
            json!({
                "installed": installed,
                "linked": true,
                "enabled": profile != "none",
                "adminEnabled": true,
                "profile": profile,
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
    let Some((install, chat_user)) = own_link(state, org, member).await? else {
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
            // Linked with no saved profile is Balanced: direct messages on.
            // Without app_id (an app not made by Hamster), openInSlackUrl stays null.
            // A Slack install has no project of its own.
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','Acme Slack','UBOT','token-ref',5)")
                .bind(install).bind(bob.org_id).execute(&pool).await?;
            // Not linked yet: a clear refusal, and the view says so.
            let refused = set(&state, bob.org_id, bob.actor_id, false).await;
            assert!(matches!(refused, Err(AppError::Invalid(_))));
            let unlinked = view(&state, bob.org_id, bob.actor_id).await?;
            assert_eq!(unlinked["linked"], false);
            assert_eq!(unlinked["installed"], true);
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
            // Off keeps the member's chat subscriptions: they also redraw the member's Slack Home.
            let chat_subscriptions = || async {
                sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat'")
                    .bind(bob.id).fetch_one(&pool).await
            };
            crate::system_mcp::events::chat::ensure(&state).await?;
            set(&state, bob.org_id, bob.actor_id, true).await?;
            crate::system_mcp::events::chat::ensure(&state).await?;
            assert!(chat_subscriptions().await? > 0);
            let subscribed = chat_subscriptions().await?;
            set(&state, bob.org_id, bob.actor_id, false).await?;
            assert_eq!(chat_subscriptions().await?, subscribed, "Studio off keeps them");
            crate::system_mcp::events::chat::ensure(&state).await?;
            assert_eq!(chat_subscriptions().await?, subscribed, "and so does the sweep");
            // The retired dm_prompts_enabled column does not gate adminEnabled.
            assert_eq!(view(&state, bob.org_id, bob.actor_id).await?["adminEnabled"], true);
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_member_sees_and_disconnects_only_their_own_slack_accounts()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_accounts", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let bob = events::member(&state, "Bob").await?;
            let ana = events::member(&state, "Ana").await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)")
                .bind(bob.org_id).bind(ana.actor_id).execute(&pool).await?;
            let install = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T1','UBOT','token-ref',5)")
                .bind(install).bind(bob.org_id).execute(&pool).await?;
            let connection = |actor: Uuid| {
                let (pool, org, project) = (pool.clone(), bob.org_id, bob.project_id);
                async move {
                    sqlx::query_scalar::<_, Uuid>("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'slack','Slack',$5,now()+interval '30 days') RETURNING id")
                        .bind(Uuid::new_v4()).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).fetch_one(&pool).await
                }
            };
            for (chat_user, actor) in [("U1", bob.actor_id), ("U2", bob.actor_id), ("U3", bob.actor_id), ("U9", ana.actor_id)] {
                link(&pool, install, chat_user, actor, connection(actor).await?).await?;
            }
            let (org, me) = (bob.org_id, bob.actor_id);
            let users = |list: &Value| -> Vec<String> {
                list.as_array().unwrap().iter().map(|a| a["userId"].as_str().unwrap().to_owned()).collect()
            };
            let list = account_list(&state, org, me).await?;
            assert_eq!(users(&list), ["U1", "U2", "U3"]);
            // Slack did not name them here: the id still says which account it is.
            assert!(list[0]["name"].is_null() && list[0]["linkedAt"].is_string());
            let id = |list: &Value, n: usize| Uuid::parse_str(list[n]["id"].as_str().unwrap()).unwrap();
            // Ana's link is not Bob's to see or end, and the other way round.
            let hers = account_list(&state, org, ana.actor_id).await?;
            assert_eq!(users(&hers), ["U9"]);
            assert!(matches!(end_own(&state, org, me, Some(id(&hers, 0))).await, Err(AppError::NotFound)));
            assert!(matches!(end_own(&state, org, ana.actor_id, Some(id(&list, 0))).await, Err(AppError::NotFound)));
            // A person outside the organization reaches nothing.
            let outsider = events::member(&state, "Cara").await?;
            let cara = CurrentUser { user_id: outsider.actor_id, session_id: Uuid::new_v4() };
            assert!(matches!(disconnect_all(State(state.clone()), cara, Path(org)).await, Err(AppError::NotFound)));

            let live = || sqlx::query_scalar::<_, String>("SELECT l.external_user_id FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id WHERE l.revoked_at IS NULL AND c.revoked_at IS NULL AND c.token_hash IS NOT NULL ORDER BY 1").fetch_all(&pool);
            assert_eq!(users(&end_own(&state, org, me, Some(id(&list, 0))).await?), ["U2", "U3"]);
            assert_eq!(live().await?, ["U2", "U3", "U9"]);
            assert!(matches!(end_own(&state, org, me, Some(id(&list, 0))).await, Err(AppError::NotFound)));
            assert_eq!(end_own(&state, org, me, None).await?, json!([]));
            assert_eq!(live().await?, ["U9"]);
            let records: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='chat_link.ended' AND actor_id=$1 AND data->>'reason'='disconnected_by_member'").bind(me).fetch_one(&pool).await?;
            assert_eq!(records, 3);
            Ok(())
        })
        .await
    }
}

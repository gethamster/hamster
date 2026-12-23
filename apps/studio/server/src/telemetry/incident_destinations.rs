//! Settings → Telemetry: who is told when a production incident opens.
//!
//! The DM choices need `manage_access` on the project. A channel also needs the chooser to be an
//! org admin, or to be in that private channel themselves, so nobody sends incident cards to a
//! channel they cannot see. Only private channels Hamster is already in are offered.
//!
//! `routes` choose who hears about one service's incidents instead. A save without `routes` keeps
//! them; `[]` removes them. Every save is refused when a route would then reach nobody.

use crate::{
    AppState,
    auth::CurrentUser,
    chat::{
        self,
        incident_notice::{
            self,
            routes::{self, Route},
        },
    },
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::types::Json as Stored;
use std::collections::HashMap;
use uuid::Uuid;

/// Channels checked for the chooser's membership, when they are not an org admin.
const MEMBERSHIP_CHECKS: usize = 30;
const MEMBERS_MAX: usize = 1000;

pub(super) fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/organizations/{org}/projects/{project}/telemetry/incident-destinations",
        get(show).put(save),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    notify_admins: bool,
    notify_adders: bool,
    channel: Option<String>,
    routes: Option<Vec<Route>>,
}

fn private(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

async fn allowed(state: &AppState, actor: Uuid, org: Uuid, resource: Uuid, action: &str) -> bool {
    state
        .authz
        .check(actor, org, resource, action)
        .await
        .is_ok()
}

/// The org's live Slack install, newest first.
async fn slack_install(state: &AppState, org: Uuid) -> AppResult<Option<chat::Install>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM chat_installs WHERE org_id=$1 AND provider='slack' AND revoked_at IS NULL \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    match id {
        Some(id) => chat::install(state, id).await,
        None => Ok(None),
    }
}

/// The chooser's own Slack user in this install, when linked.
async fn slack_user(state: &AppState, install: Uuid, actor: Uuid) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(
        "SELECT external_user_id FROM chat_links WHERE install_id=$1 AND actor_id=$2 AND revoked_at IS NULL \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(install)
    .bind(actor)
    .fetch_optional(&state.pool)
    .await?)
}

async fn in_channel(install: &chat::Install, channel: &str, user: &str) -> AppResult<bool> {
    Ok(
        chat::slack::conversation_members_only(&install.token, channel, MEMBERS_MAX)
            .await?
            .is_some_and(|members| members.iter().any(|m| m == user)),
    )
}

/// Private channels Hamster is in that this person may choose.
async fn choosable(
    state: &AppState,
    install: &chat::Install,
    actor: Uuid,
    org_admin: bool,
) -> AppResult<Vec<(String, String)>> {
    let channels = chat::slack::private_channels_cached(install.id, &install.token).await?;
    if org_admin {
        return Ok(channels);
    }
    let Some(user) = slack_user(state, install.id, actor).await? else {
        return Ok(Vec::new());
    };
    let mut mine = Vec::new();
    // ponytail: one members call per channel, capped; a users.conversations call needs a user token.
    for (id, name) in channels.into_iter().take(MEMBERSHIP_CHECKS) {
        if in_channel(install, &id, &user).await? {
            mine.push((id, name));
        }
    }
    Ok(mine)
}

/// The routes with each person's name.
async fn shown_routes(state: &AppState, project: Uuid) -> AppResult<Vec<Value>> {
    let routes = routes::load(&state.pool, project).await?;
    let people: Vec<Uuid> = routes.iter().flat_map(|r| r.people.clone()).collect();
    let names: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id,COALESCE(NULLIF(btrim(name),''),'a teammate') FROM users WHERE id=ANY($1)",
    )
    .bind(&people)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    let person = |id: &Uuid| json!({"id": id, "name": names.get(id).map_or("a former member", String::as_str)});
    Ok(routes
        .iter()
        .map(|route| {
            json!({
                "service": route.service,
                "people": route.people.iter().map(person).collect::<Vec<_>>(),
                "channel": route.channel,
            })
        })
        .collect())
}

/// `refresh` asks Slack for the channels again instead of using the list read lately.
async fn view(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    refresh: bool,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "read").await?;
    let choices = incident_notice::dm_choices(&state.pool, project).await?;
    let chosen = incident_notice::channel(&state.pool, project).await?.0;
    let routes = shown_routes(state, project).await?;
    let can_manage = allowed(state, actor, org, project, "manage_access").await;
    let install = slack_install(state, org).await?;
    let (channels, channels_error) = match (&install, can_manage) {
        (Some(install), true) => {
            if refresh {
                chat::slack::invalidate_private_channels(install.id);
            }
            let org_admin = allowed(state, actor, org, org, "manage_org").await;
            match choosable(state, install, actor, org_admin).await {
                Ok(list) => (list, None),
                Err(error) => {
                    tracing::warn!(%project, %error, "incident channel list did not load");
                    (
                        Vec::new(),
                        Some("Slack did not list the channels. Refresh to try again."),
                    )
                }
            }
        }
        _ => (Vec::new(), None),
    };
    let channel = chosen
        .as_ref()
        .map(|c| json!({"id": c.id, "name": c.name.clone().unwrap_or_else(|| c.id.clone())}));
    Ok(json!({
        "notifyAdmins": choices.admins,
        "notifyAdders": choices.adders,
        "channel": channel,
        "channelStopped": chosen.as_ref().is_some_and(|c| c.stopped),
        "routes": routes,
        "canManage": can_manage,
        "slackConnected": install.is_some(),
        "channels": channels.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "channelsError": channels_error,
    }))
}

#[derive(Default, Deserialize)]
struct ShowQuery {
    #[serde(default)]
    refresh: bool,
}

async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<ShowQuery>,
) -> AppResult<Response> {
    Ok(private(
        view(&state, user.user_id, org, project, query.refresh).await?,
    ))
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Save>,
) -> AppResult<Response> {
    Ok(private(
        store(&state, user.user_id, org, project, input).await?,
    ))
}

async fn store(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    input: Save,
) -> AppResult<Value> {
    write(state, actor, org, project, input).await?;
    view(state, actor, org, project, false).await
}

async fn write(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    input: Save,
) -> AppResult<()> {
    // The answer shows the setting, so changing it needs `read` too.
    state.authz.check(actor, org, project, "read").await?;
    state
        .authz
        .check(actor, org, project, "manage_access")
        .await?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL)",
    )
    .bind(project)
    .bind(org)
    .fetch_one(&state.pool)
    .await?;
    if !live {
        return Err(AppError::NotFound);
    }
    let current = incident_notice::channel(&state.pool, project).await?.0;
    let channel = input
        .channel
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());
    let chosen = match (channel, current) {
        (None, _) => None,
        // Keeping the saved, working channel needs no new check. Choosing a stopped one again
        // checks it and clears the stop.
        (Some(id), Some(saved)) if saved.id == id && !saved.stopped => {
            Some((saved.install, id, saved.name))
        }
        (Some(id), _) => Some(check_channel(state, actor, org, &id).await?),
    };
    let routes = input.routes.map(routes::checked).transpose()?;
    if let Some(routes) = &routes {
        routes::check_people(&state.pool, org, project, routes).await?;
        if chosen.is_none() && routes.iter().any(|route| route.channel) {
            return Err(AppError::Invalid(
                "Choose the incident channel first: a route posts in it.".into(),
            ));
        }
    }
    let mut tx = state.pool.begin().await?;
    // Holds the row until the commit, so another save cannot pair these routes with its channel.
    let Stored(kept): Stored<Vec<Route>> = sqlx::query_scalar(
        "INSERT INTO telemetry_incident_destinations(project_id,notify_admins,notify_adders,updated_by,routes,updated_at) \
         VALUES($1,$2,$3,$4,COALESCE($5,'[]'::jsonb),now()) \
         ON CONFLICT (project_id) DO UPDATE SET notify_admins=EXCLUDED.notify_admins,notify_adders=EXCLUDED.notify_adders, \
           routes=COALESCE($5,telemetry_incident_destinations.routes),updated_by=EXCLUDED.updated_by,updated_at=now() \
         RETURNING routes",
    )
    .bind(project)
    .bind(input.notify_admins)
    .bind(input.notify_adders)
    .bind(actor)
    .bind(routes.as_ref().map(Stored))
    .fetch_one(&mut *tx)
    .await?;
    routes::check_reached(&mut tx, org, project, &kept, chosen.is_some()).await?;
    // One incident channel per project: drop any other install's row, then save the choice.
    sqlx::query(
        "DELETE FROM chat_project_channels WHERE project_id=$1 AND purpose=$2 AND install_id IS DISTINCT FROM $3",
    )
    .bind(project)
    .bind(incident_notice::CHANNEL_PURPOSE)
    .bind(chosen.as_ref().map(|c| c.0))
    .execute(&mut *tx)
    .await?;
    match &chosen {
        Some((install, id, name)) => {
            sqlx::query(
                "INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name,updated_by) \
                 VALUES($1,$2,$3,$4,$5,$6) \
                 ON CONFLICT (install_id,project_id,purpose) DO UPDATE SET channel_id=EXCLUDED.channel_id, \
                   channel_name=EXCLUDED.channel_name,stopped_at=NULL,updated_by=EXCLUDED.updated_by,updated_at=now()",
            )
            .bind(install)
            .bind(project)
            .bind(incident_notice::CHANNEL_PURPOSE)
            .bind(id)
            .bind(name)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query("DELETE FROM chat_project_channels WHERE project_id=$1 AND purpose=$2")
                .bind(project)
                .bind(incident_notice::CHANNEL_PURPOSE)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    if let Some((install, ..)) = &chosen {
        // A repaired channel is checked again at the next incident, not judged by an old answer.
        chat::alignment::invalidate_health_cache_for_install(*install);
    }
    tracing::info!(%project, %actor, admins = input.notify_admins, adders = input.notify_adders,
        channel = chosen.is_some(), routes = routes.as_ref().map(Vec::len), "incident destinations saved");
    Ok(())
}

/// A channel this person may choose: a private channel in this workspace that Hamster is in,
/// and the chooser is an org admin or is in it.
async fn check_channel(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    channel: &str,
) -> AppResult<(Uuid, String, Option<String>)> {
    let Some(install) = slack_install(state, org).await? else {
        return Err(AppError::Invalid(
            "Connect Slack first, then choose a channel.".into(),
        ));
    };
    chat::thread_list::validate_slack_list_channel(&state.pool, &install, channel).await?;
    let org_admin = allowed(state, actor, org, org, "manage_org").await;
    if !org_admin {
        let member = match slack_user(state, install.id, actor).await? {
            Some(user) => in_channel(&install, channel, &user).await?,
            None => false,
        };
        if !member {
            return Err(AppError::Invalid(
                "Choose a private channel you are in. An admin can choose any channel Hamster is in."
                    .into(),
            ));
        }
    }
    let name = chat::slack::private_channels_cached(install.id, &install.token)
        .await
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|(id, _)| id == channel)
                .map(|(_, n)| n)
        });
    Ok((install.id, channel.to_owned(), name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system_mcp::events::tests as events;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_only_a_project_admin_changes_who_is_told() -> anyhow::Result<()> {
        studio_db::test_util::isolated("incident_destinations_api", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let (owner, editor) = events::decider_and_editor(&state).await?;
            let (org, project) = (owner.org_id, owner.project_id);
            // No row: both DM choices on, no channel, no Slack.
            let shown = view(&state, editor.actor_id, org, project, false).await?;
            assert_eq!((shown["notifyAdmins"].clone(), shown["notifyAdders"].clone()), (json!(true), json!(true)));
            assert_eq!(shown["canManage"], false);
            assert_eq!(shown["slackConnected"], false);
            assert_eq!(shown["channel"], Value::Null);
            // Without manage_access the change is refused and nothing is stored.
            let off = || Save { notify_admins: false, notify_adders: false, channel: None, routes: None };
            assert!(store(&state, editor.actor_id, org, project, off()).await.is_err());
            let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM telemetry_incident_destinations").fetch_one(&pool).await?;
            assert_eq!(rows, 0);
            // A project admin turns both off; everyone reads the new choice.
            let saved = store(&state, owner.actor_id, org, project, off()).await?;
            assert_eq!((saved["notifyAdmins"].clone(), saved["notifyAdders"].clone()), (json!(false), json!(false)));
            assert_eq!(saved["canManage"], true);
            let shown = view(&state, editor.actor_id, org, project, false).await?;
            assert_eq!(shown["notifyAdmins"], false);
            // Only an admin may change the channel: an editor and an org admin who cannot read the
            // project are refused, and the chosen channel stays.
            let install = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,revoked_at) VALUES($1,$2,'slack','T1','UBOT','ref',5,$3,NULL)")
                .bind(install).bind(org).bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name) VALUES($1,$2,'incidents','C1','ops')")
                .bind(install).bind(project).execute(&pool).await?;
            let steward = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Steward')").bind(steward).execute(&pool).await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')").bind(org).bind(steward).execute(&pool).await?;
            let role = Uuid::new_v4();
            sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Org only',ARRAY['manage_org'])")
                .bind(role).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
                .bind(Uuid::new_v4()).bind(org).bind(steward).bind(role).execute(&pool).await?;
            for actor in [editor.actor_id, steward] {
                for channel in [None, Some("C1"), Some("C2")] {
                    let save = Save { notify_admins: true, notify_adders: true, channel: channel.map(str::to_owned), routes: None };
                    assert!(matches!(store(&state, actor, org, project, save).await, Err(AppError::Forbidden)), "{channel:?}");
                }
            }
            let kept: (Option<String>, bool) = sqlx::query_as(
                "SELECT c.channel_id,d.notify_admins FROM chat_project_channels c JOIN telemetry_incident_destinations d USING(project_id)",
            )
            .fetch_one(&pool).await?;
            assert_eq!(kept, (Some("C1".into()), false));
            // Routes: a save without them keeps them, and `[]` removes them. The editor gets Slack messages.
            sqlx::query("DELETE FROM chat_project_channels").execute(&pool).await?;
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'UEDITOR',$3,$4)")
                .bind(Uuid::new_v4()).bind(install).bind(editor.actor_id).bind(editor.id).execute(&pool).await?;
            let routed = |routes: Option<Vec<Route>>| Save { notify_admins: false, notify_adders: false, channel: None, routes };
            let route = |person: Uuid, channel: bool| Some(vec![Route { service: "jobs".into(), people: vec![person], channel }]);
            write(&state, owner.actor_id, org, project, routed(route(editor.actor_id, false))).await?;
            let shown = json!([{"service": "jobs", "people": [{"id": editor.actor_id, "name": "Editor"}], "channel": false}]);
            assert_eq!(json!(shown_routes(&state, project).await?), shown);
            write(&state, owner.actor_id, org, project, routed(None)).await?;
            assert_eq!(json!(shown_routes(&state, project).await?), shown);
            assert!(matches!(write(&state, editor.actor_id, org, project, routed(Some(vec![]))).await, Err(AppError::Forbidden)));
            // Refused: someone who cannot read the project, and a post with no channel chosen.
            for refused in [route(steward, false), route(editor.actor_id, true)] {
                assert!(matches!(write(&state, owner.actor_id, org, project, routed(refused)).await, Err(AppError::Invalid(_))));
            }
            assert_eq!(json!(shown_routes(&state, project).await?), shown);
            write(&state, owner.actor_id, org, project, routed(Some(vec![]))).await?;
            assert!(shown_routes(&state, project).await?.is_empty());
            // A channel needs Slack.
            sqlx::query("UPDATE chat_installs SET revoked_at=now()").execute(&pool).await?;
            let channel = Save { notify_admins: true, notify_adders: true, channel: Some("C1".into()), routes: None };
            assert!(matches!(store(&state, owner.actor_id, org, project, channel).await, Err(AppError::Invalid(_))));
            Ok(())
        })
        .await
    }

    /// Whatever fields a save sends, it is refused when a route would then reach nobody.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_no_save_leaves_a_service_that_tells_nobody() -> anyhow::Result<()> {
        studio_db::test_util::isolated("incident_destinations_reach", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let (owner, editor) = events::decider_and_editor(&state).await?;
            let (org, project) = (owner.org_id, owner.project_id);
            let install = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UBOT','ref',5,$3)")
                .bind(install).bind(org).bind(project).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'UEDITOR',$3,$4)")
                .bind(Uuid::new_v4()).bind(install).bind(editor.actor_id).bind(editor.id).execute(&pool).await?;
            sqlx::query("INSERT INTO chat_project_channels(install_id,project_id,purpose,channel_id,channel_name) VALUES($1,$2,'incidents','C1','ops')")
                .bind(install).bind(project).execute(&pool).await?;
            let route = |service: &str, people: &[Uuid], channel: bool| Route { service: service.into(), people: people.to_vec(), channel };
            let save = |channel: Option<&str>, routes: Option<Vec<Route>>| Save {
                notify_admins: true, notify_adders: true, channel: channel.map(str::to_owned), routes,
            };
            let refused = |saved: AppResult<()>| match saved {
                Err(AppError::Invalid(message)) => message.to_string(),
                other => panic!("the save was not refused: {other:?}"),
            };
            let stored = || async {
                sqlx::query_as::<_, (Option<String>, bool, Value)>(
                    "SELECT (SELECT channel_id FROM chat_project_channels WHERE project_id=d.project_id),d.notify_admins,d.routes \
                     FROM telemetry_incident_destinations d",
                )
                .fetch_one(&pool).await
            };
            let own = vec![route("jobs", &[], true), route("billing", &[editor.actor_id], true)];
            write(&state, owner.actor_id, org, project, save(Some("C1"), Some(own))).await?;
            let before = stored().await?;

            // The web form sends no routes. "No channel" would silence jobs, but not billing.
            let mut form = save(None, None);
            form.notify_admins = false;
            let message = refused(write(&state, owner.actor_id, org, project, form).await);
            assert!(message.contains("Nobody would hear when jobs fails. Choose an incident channel"), "{message}");
            assert!(!message.contains("billing"), "{message}");
            assert_eq!(stored().await?, before, "a refused save changes nothing");
            // Another choice, with the channel kept, is saved.
            let mut form = save(Some("C1"), None);
            form.notify_adders = false;
            write(&state, owner.actor_id, org, project, form).await?;

            // A person who gets no Slack messages is nobody, for routes sent and for routes kept.
            let billing = || Some(vec![route("billing", &[editor.actor_id], false)]);
            write(&state, owner.actor_id, org, project, save(None, billing())).await?;
            sqlx::query("UPDATE chat_links SET dm_prompts=false").execute(&pool).await?;
            let before = stored().await?;
            for routes in [None, billing()] {
                let message = refused(write(&state, owner.actor_id, org, project, save(None, routes)).await);
                assert!(message.contains("Nobody would hear when billing fails, because no one chosen for it gets Slack messages"), "{message}");
            }
            assert_eq!(stored().await?, before);
            // Removing the route repairs it: the service gets the project's usual alerts again.
            write(&state, owner.actor_id, org, project, save(None, Some(vec![]))).await?;
            Ok(())
        })
        .await
    }
}

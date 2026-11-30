//! Connect, choose the project, disconnect: an organization admin manages the organization's
//! own app for each provider (Settings → Integrations). Credentials are taken once, proved with
//! the provider, and kept in the secret store. Reads only say that they are set.
use super::{Connected, Provider, ingress::request_url};
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::{get, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}",
            get(status).put(connect).delete(disconnect),
        )
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/project",
            put(choose_project),
        )
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/direct-messages",
            put(choose_direct_messages),
        )
}

/// Checks the caller manages `org` and names a provider Studio has.
pub(super) async fn admin(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    provider: &str,
) -> AppResult<Provider> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    Provider::parse(provider).ok_or(AppError::NotFound)
}

async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    view(&state, org, provider).await.map(Json)
}

pub(super) async fn view(state: &AppState, org: Uuid, provider: Provider) -> AppResult<Value> {
    let origin = super::public_origin(state);
    let url = request_url(&origin, provider, org);
    let row = sqlx::query(
        "SELECT i.dm_prompts_enabled,i.app_id,i.app_version,i.workspace_id,i.workspace_name,i.app_user_id,i.project_id,i.verified_at,i.created_at,(SELECT count(*) FROM chat_links l WHERE l.install_id=i.id AND l.revoked_at IS NULL) AS linked FROM chat_installs i WHERE i.org_id=$1 AND i.provider=$2 AND i.revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    let install = row.map(|r| {
        let app_id = r.get::<Option<String>, _>("app_id");
        let app_version = r.get::<Option<i64>, _>("app_version").unwrap_or(0);
        let manifest_version = provider.app_version();
        let update_available = app_version < manifest_version;
        let update_notes = if update_available && matches!(provider, Provider::Slack) {
            super::slack::update_notes(app_version, manifest_version)
        } else {
            Vec::new()
        };
        json!({
            "verifyUrl": app_id.as_deref().zip(r.get::<Option<String>, _>("workspace_id")).and_then(|(app, workspace)| provider.verify_url(&workspace, app)),
            // Only an app Studio made can be updated by Studio.
            "updateAvailable": update_available,
            "appVersion": app_version,
            "manifestVersion": manifest_version,
            "updateNotes": update_notes,
            "workspaceId": r.get::<Option<String>, _>("workspace_id"),
            "workspaceName": r.get::<Option<String>, _>("workspace_name"),
            "linkedPeople": r.get::<i64, _>("linked"),
            "appUserId": r.get::<Option<String>, _>("app_user_id"),
            "projectId": r.get::<Option<Uuid>, _>("project_id"),
            "directMessages": r.get::<bool, _>("dm_prompts_enabled"),
            "verifiedAt": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("verified_at"),
            "connectedAt": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
        })
    });
    Ok(json!({
        "provider": provider.as_str(),
        "available": secret_store::available(),
        "requestUrl": url,
        "setup": provider.setup(&super::AppAddress::of(state, provider, org)),
        "install": install,
        "pending": super::app::pending(state, org, provider).await?,
        // The organization's quiet time between unprompted posts (`ambient::settings`).
        "cooldownMinutes": super::ambient::settings::cooldown_minutes(&state.pool, org).await?,
    }))
}

/// Takes the pasted credentials, proves them with the provider, then stores them. A replaced
/// install for the same workspace keeps its project, links and open asks.
async fn connect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<Value>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let credentials = provider.credentials(&input)?;
    if !secret_store::available() {
        return Err(AppError::Unavailable(format!(
            "Credential storage is not set up on this instance, so the {} app cannot be saved.",
            provider.label()
        )));
    }
    let connected = provider.check(&credentials).await?;
    let install = Uuid::new_v4();
    let token_ref = secret_store::store(install, Uuid::new_v4(), &credentials.token).await?;
    let verification_ref = match &credentials.verification {
        Some(secret) => Some(secret_store::store(install, Uuid::new_v4(), secret).await?),
        None => None,
    };
    let stored: Secrets = vec![(
        install,
        std::iter::once(token_ref.clone())
            .chain(verification_ref.clone())
            .collect(),
    )];
    let saved = async {
        let mut tx = state.pool.begin().await?;
        // An app Studio made that still waits to be allowed must not replace this one later.
        let mut replaced = super::app::drop_pending(&mut tx, org, provider).await?;
        replaced.extend(
            swap(
                &mut tx,
                Swap {
                    org,
                    provider,
                    install,
                    token_ref,
                    verification_ref,
                    connected: &connected,
                    app: None,
                    project: None,
                },
            )
            .await?,
        );
        tx.commit().await?;
        AppResult::Ok(replaced)
    }
    .await;
    match saved {
        Ok(replaced) => revoke_secrets(replaced).await,
        Err(error) => {
            revoke_secrets(stored).await;
            return Err(error);
        }
    }
    view(&state, org, provider).await.map(Json)
}

/// Secret references by their owner (an install's id), to revoke after a commit.
pub(super) type Secrets = Vec<(Uuid, Vec<String>)>;

/// An app Studio made in the provider (`app`), as the install keeps it for later updates.
pub(super) struct MadeApp<'a> {
    pub id: &'a str,
    /// The manifest version the app was made or last updated with.
    pub version: i64,
    pub client_id: &'a str,
    /// The client secret, kept to ask the workspace again when an update adds permissions.
    pub client_ref: &'a str,
}

/// A new active install, as `swap` saves it.
pub(super) struct Swap<'a> {
    pub org: Uuid,
    pub provider: Provider,
    pub install: Uuid,
    pub token_ref: String,
    pub verification_ref: Option<String>,
    pub connected: &'a Connected,
    pub app: Option<MadeApp<'a>>,
    /// The project chosen while connecting; otherwise the replaced install's project is kept.
    pub project: Option<Uuid>,
}

/// Saves a new active install in place of the old one. A replaced install for the same
/// workspace keeps its project, links and open asks; another workspace's links end. Returns
/// the replaced installs, whose secrets the caller revokes after commit.
pub(super) async fn swap(tx: &mut sqlx::PgConnection, new: Swap<'_>) -> AppResult<Secrets> {
    let Swap {
        org,
        provider,
        install,
        token_ref,
        verification_ref,
        connected,
        app,
        project,
    } = new;
    let replaced: Secrets = sqlx::query_as(
        "UPDATE chat_installs SET revoked_at=now(), updated_at=now() WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL RETURNING id,array_remove(ARRAY[token_reference,verification_reference,client_reference],NULL)",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_all(&mut *tx)
    .await?;
    let earlier: Vec<Uuid> = replaced.iter().map(|(id, _)| *id).collect();
    sqlx::query(
        "INSERT INTO chat_installs(id,org_id,provider,workspace_id,workspace_name,app_user_id,verification_reference,token_reference,app_id,project_id,app_version,client_id,client_reference) SELECT $1,$2,$3,$4,NULLIF($9,''),$5,$6,$7,$10,COALESCE($11,(SELECT project_id FROM chat_installs WHERE id=ANY($8) LIMIT 1)),$12,$13,$14",
    )
    .bind(install)
    .bind(org)
    .bind(provider.as_str())
    .bind(&connected.workspace_id)
    .bind(&connected.app_user_id)
    .bind(&verification_ref)
    .bind(&token_ref)
    .bind(&earlier)
    .bind(&connected.workspace_name)
    .bind(app.as_ref().map(|a| a.id))
    .bind(project)
    .bind(app.as_ref().map(|a| a.version))
    .bind(app.as_ref().map(|a| a.client_id))
    .bind(app.as_ref().map(|a| a.client_ref))
    .execute(&mut *tx)
    .await?;
    // A same-workspace app update keeps the thread list. Another workspace starts without one.
    sqlx::query(
        "UPDATE chat_installs AS fresh SET thread_list_channel=kept.thread_list_channel, thread_list_connection=kept.thread_list_connection, updated_at=now() FROM chat_installs AS kept WHERE fresh.id=$1 AND kept.id=ANY($2) AND kept.workspace_id=$3",
    )
    .bind(install)
    .bind(&earlier)
    .bind(&connected.workspace_id)
    .execute(&mut *tx)
    .await?;
    // The same app's people, threads, channel settings, thread list and decision history move
    // to the new install (an app update re-consents into one); another workspace's do not.
    for table in [
        "chat_links",
        "chat_asks",
        "chat_link_offers",
        "chat_channels",
        "chat_mutes",
        "chat_ambient_messages",
        "chat_decisions",
        "chat_intros",
        "slack_thread_list_rows",
        "slack_thread_list_events",
    ] {
        sqlx::query(&format!(
            "UPDATE {table} SET install_id=$1 WHERE install_id IN (SELECT id FROM chat_installs WHERE id=ANY($2) AND workspace_id=$3)"
        ))
        .bind(install)
        .bind(&earlier)
        .bind(&connected.workspace_id)
        .execute(&mut *tx)
        .await?;
    }
    let ended = end_links(&mut *tx, &earlier).await?;
    tracing::info!(%org, %install, provider = provider.as_str(), workspace = %connected.workspace_id, ended, "chat app connected");
    Ok(replaced)
}

/// Removing the app ends everything it allowed: its links, the members' connections made by
/// linking, and its stored credentials.
async fn disconnect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<StatusCode> {
    let provider = admin(&state, &user, org, &provider).await?;
    let mut tx = state.pool.begin().await?;
    let removed: Secrets = sqlx::query_as(
        "UPDATE chat_installs SET revoked_at=now(), updated_at=now() WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL RETURNING id,array_remove(ARRAY[token_reference,verification_reference,client_reference],NULL)",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<Uuid> = removed.iter().map(|(id, _)| *id).collect();
    let ended = end_links(&mut tx, &ids).await?;
    // A pending consent ends too, so the app cannot come back after it is removed.
    let pending = super::app::drop_pending(&mut tx, org, provider).await?;
    tx.commit().await?;
    revoke_secrets(removed).await;
    revoke_secrets(pending).await;
    tracing::info!(%org, provider = provider.as_str(), ended, "chat app disconnected");
    Ok(StatusCode::NO_CONTENT)
}

/// Ends the links still on `installs` and the agent connections they made. Returns how many.
async fn end_links(tx: &mut sqlx::PgConnection, installs: &[Uuid]) -> AppResult<u64> {
    Ok(sqlx::query("WITH ended AS (UPDATE chat_links SET revoked_at=now() WHERE install_id=ANY($1) AND revoked_at IS NULL RETURNING connection_id) UPDATE agent_connections SET revoked_at=now() WHERE id IN (SELECT connection_id FROM ended) AND revoked_at IS NULL")
        .bind(installs)
        .execute(&mut *tx)
        .await?
        .rows_affected())
}

/// A replaced or removed install's secrets are deleted; a failure leaves an unused secret, logged.
pub(super) async fn revoke_secrets(installs: Secrets) {
    for (install, references) in installs {
        for reference in references {
            if let Err(error) = secret_store::revoke(install, &reference).await {
                tracing::warn!(%install, %error, "could not delete a replaced chat app secret");
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProjectChoice {
    project_id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DirectMessages {
    enabled: bool,
}

/// Whether the app sends each linked member the questions and messages that wait for them, in a
/// direct message (`prompts`). Off by default; off ends every member's prompts at once.
async fn choose_direct_messages(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<DirectMessages>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let install: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM chat_installs WHERE org_id=$1 AND provider=$2 AND revoked_at IS NULL",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    let Some(install) = install else {
        return Err(AppError::Invalid(format!(
            "Connect a {} app first.",
            provider.label()
        )));
    };
    super::prompts::set_enabled(&state.pool, install, input.enabled).await?;
    view(&state, org, provider).await.map(Json)
}

/// The project asks from this provider run in. Each linked member must also be able to read
/// it; a member who cannot is told so on their next message.
async fn choose_project(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<ProjectChoice>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let updated: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "UPDATE chat_installs i SET project_id=p.id, updated_at=now() FROM projects p WHERE i.org_id=$1 AND i.provider=$2 AND i.revoked_at IS NULL AND p.id=$3 AND p.org_id=$1 AND p.archived_at IS NULL RETURNING i.id, i.thread_list_channel",
    )
    .bind(org)
    .bind(provider.as_str())
    .bind(input.project_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some((install_id, thread_list_channel)) = updated else {
        return Err(AppError::Invalid(format!(
            "Connect a {} app first, then choose an active project of this organization.",
            provider.label()
        )));
    };
    if thread_list_channel.is_some() {
        super::thread_list::ensure_list_feed(
            &state,
            install_id,
            user.user_id,
            Some(input.project_id),
        )
        .await?;
    }
    view(&state, org, provider).await.map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::thread_list::{self, ParentPlace};
    use crate::chat::{Connected, Provider};

    struct Listed {
        org: Uuid,
        install: Uuid,
        connection: Uuid,
        resource: Uuid,
    }

    async fn listed(pool: &sqlx::PgPool, workspace: &str) -> anyhow::Result<Listed> {
        let (org, install, actor, project, connection, resource) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Chat test',$2)")
            .bind(org)
            .bind(format!("chat-{org}"))
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ada')")
            .bind(actor)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'P',$3)")
            .bind(project)
            .bind(org)
            .bind(format!("p-{project}"))
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at) VALUES($1,$2,$3,$4,'slack-thread-list','Slack two-way sync',now()+interval '1 day')")
            .bind(connection)
            .bind(actor)
            .bind(org)
            .bind(project)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,thread_list_channel,thread_list_connection) VALUES($1,$2,'slack',$3,'UBOT','token-ref',1,'C9',$4)")
            .bind(install)
            .bind(org)
            .bind(workspace)
            .bind(connection)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO slack_thread_list_rows(install_id,resource_id,channel_id,parent_ts,parent_body_hash) VALUES($1,$2,'C9','1.1','h1')")
            .bind(install)
            .bind(resource)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO slack_thread_list_events(install_id,resource_id,event_key) VALUES($1,$2,'e1')")
            .bind(install)
            .bind(resource)
            .execute(pool)
            .await?;
        Ok(Listed {
            org,
            install,
            connection,
            resource,
        })
    }

    async fn swap_workspace(
        pool: &sqlx::PgPool,
        org: Uuid,
        workspace: &str,
    ) -> anyhow::Result<Uuid> {
        let install = Uuid::new_v4();
        let connected = Connected {
            workspace_id: workspace.into(),
            workspace_name: "Acme".into(),
            app_user_id: "UBOT".into(),
        };
        let mut tx = pool.begin().await?;
        super::swap(
            &mut tx,
            Swap {
                org,
                provider: Provider::Slack,
                install,
                token_ref: "new-token".into(),
                verification_ref: None,
                connected: &connected,
                app: None,
                project: None,
            },
        )
        .await?;
        tx.commit().await?;
        Ok(install)
    }

    async fn held(
        pool: &sqlx::PgPool,
        install: Uuid,
    ) -> anyhow::Result<(Option<String>, Option<Uuid>, i64, i64)> {
        let row: (Option<String>, Option<Uuid>) = sqlx::query_as(
            "SELECT thread_list_channel, thread_list_connection FROM chat_installs WHERE id=$1",
        )
        .bind(install)
        .fetch_one(pool)
        .await?;
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM slack_thread_list_rows WHERE install_id=$1")
                .bind(install)
                .fetch_one(pool)
                .await?;
        let events: i64 =
            sqlx::query_scalar("SELECT count(*) FROM slack_thread_list_events WHERE install_id=$1")
                .bind(install)
                .fetch_one(pool)
                .await?;
        Ok((row.0, row.1, rows, events))
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_same_workspace_app_update_keeps_the_thread_list() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_swap_thread_list", |pool| async move {
            let same = listed(&pool, "T1").await?;
            let fresh = swap_workspace(&pool, same.org, "T1").await?;
            assert_eq!(
                held(&pool, fresh).await?,
                (Some("C9".into()), Some(same.connection), 1, 1)
            );
            assert_eq!(held(&pool, same.install).await?.2, 0);
            assert_eq!(held(&pool, same.install).await?.3, 0);
            assert_eq!(
                thread_list::resource_for_parent(&pool, fresh, "C9", "1.1").await?,
                Some(ParentPlace::Current(same.resource))
            );
            let revoked: bool =
                sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM chat_installs WHERE id=$1")
                    .bind(same.install)
                    .fetch_one(&pool)
                    .await?;
            assert!(revoked);

            let other = listed(&pool, "T-other").await?;
            let elsewhere = swap_workspace(&pool, other.org, "T-new").await?;
            assert_eq!(held(&pool, elsewhere).await?, (None, None, 0, 0));
            assert_eq!(
                held(&pool, other.install).await?,
                (Some("C9".into()), Some(other.connection), 1, 1)
            );
            assert_eq!(
                thread_list::resource_for_parent(&pool, elsewhere, "C9", "1.1").await?,
                None
            );
            assert_eq!(
                thread_list::resource_for_parent(&pool, other.install, "C9", "1.1").await?,
                Some(ParentPlace::Current(other.resource))
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_choose_project_starts_thread_list_feed_when_channel_was_saved_first()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_choose_project_feed", |pool| async move {
            let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
            let owner = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Owner',$2)")
                .bind(owner)
                .bind(format!("{owner}@example.test"))
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            let mut projects = Vec::new();
            for slug in ["p1", "p2"] {
                let project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                    .bind(project)
                    .bind(org)
                    .bind(slug)
                    .bind(format!("{slug}-{project}"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                    .bind(project)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                projects.push(project);
            }
            let install_id = Uuid::new_v4();
            // Channel saved while project_id is still NULL -> no thread_list_connection yet.
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,thread_list_channel) VALUES($1,$2,'slack','T1','UBOT','token-ref',8,NULL,'C9')")
                .bind(install_id)
                .bind(org)
                .execute(&pool)
                .await?;

            let user = CurrentUser {
                user_id: owner,
                session_id: Uuid::new_v4(),
            };
            let _ = choose_project(
                State(state.clone()),
                user.clone(),
                Path((org, "slack".into())),
                Json(ProjectChoice {
                    project_id: projects[0],
                }),
            )
            .await?;

            let conn1: Option<Uuid> = sqlx::query_scalar(
                "SELECT thread_list_connection FROM chat_installs WHERE id=$1",
            )
            .bind(install_id)
            .fetch_one(&pool)
            .await?;
            let conn1 = conn1.expect("choose_project should create thread_list_connection");
            let conn1_project: Uuid =
                sqlx::query_scalar("SELECT project_id FROM agent_connections WHERE id=$1")
                    .bind(conn1)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(conn1_project, projects[0]);
            let subs1: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat-thread-list'",
            )
            .bind(conn1)
            .fetch_one(&pool)
            .await?;
            assert_eq!(subs1, 2);

            // Switching to a second project replaces the feed connection with one for project 2.
            let _ = choose_project(
                State(state.clone()),
                user,
                Path((org, "slack".into())),
                Json(ProjectChoice {
                    project_id: projects[1],
                }),
            )
            .await?;
            let conn2: Uuid = sqlx::query_scalar(
                "SELECT thread_list_connection FROM chat_installs WHERE id=$1",
            )
            .bind(install_id)
            .fetch_one(&pool)
            .await?;
            assert_ne!(conn2, conn1);
            let conn2_project: Uuid =
                sqlx::query_scalar("SELECT project_id FROM agent_connections WHERE id=$1")
                    .bind(conn2)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(conn2_project, projects[1]);
            let subs2: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='chat-thread-list'",
            )
            .bind(conn2)
            .fetch_one(&pool)
            .await?;
            assert_eq!(subs2, 2);
            Ok(())
        })
        .await
    }
}

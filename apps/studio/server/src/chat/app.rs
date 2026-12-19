//! Connect, the usual way: Studio makes the organization's app in the provider. The admin gives
//! a one-time provider token (never stored), the provider makes the app, and the admin allows
//! it on the provider's consent page. The provider's redirect brings a code back, which Studio
//! trades for the app's credential and saves as the install (`setup::swap`).
//!
//! The install keeps the app's client secret, so an update that adds permissions (`update`)
//! can send the admin to the consent page again.
//!
//! The redirect carries no Studio session: on a local stack it arrives through a public tunnel,
//! not the browser's Studio origin. A one-time state proves it instead. Only the state's hash is
//! stored, it expires, and finishing consumes it in the same transaction as the install swap.
use super::{
    Provider,
    link::{digest, one_time_token},
    public_origin,
    setup::{MadeApp, Secrets, Swap, admin, revoke_secrets, swap, view},
};
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// How long a made app waits to be allowed. Some workspaces need their owner's approval first.
const PENDING_DAYS: i32 = 7;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/app",
            put(start).delete(cancel),
        )
        .route(
            "/api/v1/admin/organizations/{org}/chat/{provider}/app/authorize",
            post(resume),
        )
        .route("/api/v1/chat/{provider}/authorized", get(authorized))
}

/// Where the provider sends the admin back after the consent page.
pub(crate) fn redirect_url(origin: &str, provider: Provider) -> String {
    format!(
        "{}/api/v1/chat/{}/authorized",
        origin.trim_end_matches('/'),
        provider.as_str()
    )
}

/// The waiting app, for Settings: what to show and whether the last attempt failed.
pub(super) async fn pending(
    state: &AppState,
    org: Uuid,
    provider: Provider,
) -> AppResult<Option<Value>> {
    let row = sqlx::query(
        "SELECT app_id,failure,created_at FROM chat_setups WHERE org_id=$1 AND provider=$2 AND expires_at>now()",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map(|r| {
        json!({
            "appId": r.get::<String, _>("app_id"),
            "failure": r.get::<Option<String>, _>("failure"),
            "createdAt": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
        })
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    /// The provider's one-time token for making apps (Slack: an app configuration token).
    provider_token: String,
    /// Optional default project, kept for older clients; Studio no longer asks for one.
    project_id: Option<Uuid>,
}

/// Makes the app and returns the consent page to send the admin to.
async fn start(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
    Json(input): Json<Start>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    if !secret_store::available() {
        return Err(AppError::Unavailable(format!(
            "Credential storage is not set up on this instance, so the {} app cannot be saved.",
            provider.label()
        )));
    }
    if let Some(project) = input.project_id {
        let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL)")
            .bind(project)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
        if !active {
            return Err(AppError::Invalid(
                "Choose an active project of this organization.".into(),
            ));
        }
    }
    let address = super::AppAddress::of(&state, provider, org);
    if !address.redirect_url.starts_with("https://") {
        return Err(AppError::Invalid(format!(
            "{} can reach this instance only over HTTPS, so Hamster cannot make the app. Set it up by hand.",
            provider.label()
        )));
    }
    let created = provider.create_app(&input.provider_token, &address).await?;
    match save(
        &state,
        org,
        provider,
        user.user_id,
        input.project_id,
        &created,
        &address.redirect_url,
    )
    .await
    {
        Ok(url) => Ok(Json(json!({ "authorizeUrl": url }))),
        Err(error) => {
            provider
                .delete_app(&input.provider_token, &created.app_id)
                .await;
            Err(error)
        }
    }
}

/// Stores the made app's secrets and its waiting row, in place of an earlier waiting app.
async fn save(
    state: &AppState,
    org: Uuid,
    provider: Provider,
    by: Uuid,
    project: Option<Uuid>,
    created: &super::Created,
    redirect: &str,
) -> AppResult<String> {
    let install = Uuid::new_v4();
    let client_ref = secret_store::store(install, Uuid::new_v4(), &created.client_secret).await?;
    let verification_ref = match &created.verification {
        Some(secret) => match secret_store::store(install, Uuid::new_v4(), secret).await {
            Ok(reference) => Some(reference),
            Err(error) => {
                revoke_secrets(vec![(install, vec![client_ref])]).await;
                return Err(error);
            }
        },
        None => None,
    };
    let waiting = Waiting {
        install,
        app_id: &created.app_id,
        client_id: &created.client_id,
        client_ref: &client_ref,
        verification_ref: verification_ref.as_deref(),
        project,
        verified: false,
        initiated_by: Some(by),
    };
    let saved = wait(state, org, provider, waiting, redirect).await;
    if saved.is_err() {
        revoke_secrets(vec![(
            install,
            std::iter::once(client_ref)
                .chain(verification_ref)
                .collect(),
        )])
        .await;
    }
    saved
}

/// An app that waits for an admin to allow it: a new one, or an existing one whose update
/// added permissions. Its secrets are already stored under `install`.
pub(super) struct Waiting<'a> {
    pub install: Uuid,
    pub app_id: &'a str,
    pub client_id: &'a str,
    pub client_ref: &'a str,
    pub verification_ref: Option<&'a str>,
    pub project: Option<Uuid>,
    /// The provider already checked the app's request URL.
    pub verified: bool,
    /// The admin who started it, named on the update notices once it is allowed.
    pub initiated_by: Option<Uuid>,
}

/// Saves the waiting row, in place of an earlier one, and returns the consent link.
pub(super) async fn wait(
    state: &AppState,
    org: Uuid,
    provider: Provider,
    app: Waiting<'_>,
    redirect: &str,
) -> AppResult<String> {
    let token = one_time_token()?;
    let mut tx = state.pool.begin().await?;
    let earlier = drop_pending(&mut tx, org, provider).await?;
    sqlx::query(
        "INSERT INTO chat_setups(install_id,org_id,provider,app_id,client_id,client_reference,verification_reference,state_hash,project_id,expires_at,app_version,verified_at,initiated_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,now()+make_interval(days=>$10),$11,CASE WHEN $12 THEN now() END,$13)",
    )
    .bind(app.install)
    .bind(org)
    .bind(provider.as_str())
    .bind(app.app_id)
    .bind(app.client_id)
    .bind(app.client_ref)
    .bind(app.verification_ref)
    .bind(digest(&token))
    .bind(app.project)
    .bind(PENDING_DAYS)
    .bind(provider.app_version())
    .bind(app.verified)
    .bind(app.initiated_by)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    revoke_secrets(earlier).await;
    tracing::info!(%org, install = %app.install, provider = provider.as_str(), app = %app.app_id, "chat app waiting to be allowed");
    consent_url(&provider.authorize_url(app.client_id), redirect, &token)
}

/// Removes the waiting app's row. Returns its secrets for the caller to revoke after commit.
pub(super) async fn drop_pending(
    tx: &mut sqlx::PgConnection,
    org: Uuid,
    provider: Provider,
) -> AppResult<Secrets> {
    Ok(sqlx::query_as(
        "DELETE FROM chat_setups WHERE org_id=$1 AND provider=$2 RETURNING install_id,array_remove(ARRAY[client_reference,verification_reference],NULL)",
    )
    .bind(org)
    .bind(provider.as_str())
    .fetch_all(&mut *tx)
    .await?)
}

fn consent_url(base: &str, redirect: &str, state: &str) -> AppResult<String> {
    let mut url = reqwest::Url::parse(base).map_err(|_| {
        AppError::Unavailable(
            "The provider sent a consent page Hamster could not read. Try again.".into(),
        )
    })?;
    url.query_pairs_mut()
        .append_pair("redirect_uri", redirect)
        .append_pair("state", state);
    Ok(url.into())
}

/// A new consent link for the waiting app, after the admin left the consent page or it failed.
async fn resume(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let token = one_time_token()?;
    let client: Option<String> = sqlx::query_scalar(
        "UPDATE chat_setups SET state_hash=$3, failure=NULL WHERE org_id=$1 AND provider=$2 AND expires_at>now() RETURNING client_id",
    )
    .bind(org)
    .bind(provider.as_str())
    .bind(digest(&token))
    .fetch_optional(&state.pool)
    .await?;
    let client = client.ok_or_else(|| {
        AppError::Invalid(format!(
            "Nothing waits in {}. Connect again.",
            provider.label()
        ))
    })?;
    let url = consent_url(
        &provider.authorize_url(&client),
        &redirect_url(&public_origin(&state), provider),
        &token,
    )?;
    Ok(Json(json!({ "authorizeUrl": url })))
}

/// Stops waiting. The app stays in the provider until someone deletes it there.
async fn cancel(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, provider)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    let provider = admin(&state, &user, org, &provider).await?;
    let mut tx = state.pool.begin().await?;
    let earlier = drop_pending(&mut tx, org, provider).await?;
    tx.commit().await?;
    revoke_secrets(earlier).await;
    view(&state, org, provider).await.map(Json)
}

#[derive(Deserialize)]
struct Back {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

/// The provider's redirect after the consent page. It always lands the admin on Settings,
/// which shows the install, or why it did not finish.
async fn authorized(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(back): Query<Back>,
) -> Response {
    let Some(provider) = Provider::parse(&provider) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let page = crate::system_mcp::links::SettingsPage::OrganizationAgents;
    let origin = state.config.origin().trim_end_matches('/').to_owned();
    let has_code = back.code.is_some();
    let url = match finish(&state, provider, back).await {
        Ok(Finished::Known) => page.url(&origin),
        Ok(Finished::Unknown { has_state }) => {
            // The admin chose Install in the provider's app directory or app settings, or the
            // consent link expired. No token is stored from a redirect Studio did not start.
            tracing::warn!(
                provider = provider.as_str(),
                has_state,
                has_code,
                "chat app consent redirect matched no waiting app; nothing installed"
            );
            // A state Studio once issued (expired, or already used by a replayed redirect)
            // changed nothing; only a redirect without one started in the provider.
            let note = if has_state { STALE_INSTALL } else { UNVERIFIED_INSTALL };
            format!("{origin}/?{note}{}", page.hash())
        }
        Err(error) => {
            tracing::warn!(provider = provider.as_str(), %error, "chat app consent not finished");
            page.url(&origin)
        }
    };
    Redirect::to(&url).into_response()
}

/// The query Settings reads to say an install that started in the provider must be finished
/// from Hamster. A fixed value: nothing from the redirect is passed on.
const UNVERIFIED_INSTALL: &str = "chatInstall=unverified";
/// The query Settings reads to say the consent link was no longer valid, so nothing changed.
const STALE_INSTALL: &str = "chatInstall=stale";

/// What the consent redirect matched.
#[derive(Debug, PartialEq, Eq)]
enum Finished {
    /// A waiting app started from Settings; its install is made or its failure is saved.
    Known,
    /// No state, or a state no waiting app holds: the install did not start in Hamster.
    Unknown { has_state: bool },
}

async fn finish(state: &AppState, provider: Provider, back: Back) -> AppResult<Finished> {
    let Some(token) = back.state.filter(|s| !s.is_empty() && s.len() <= 128) else {
        return Ok(Finished::Unknown { has_state: false });
    };
    // An unknown or expired state finds nothing: nothing is installed.
    let Some(row) = sqlx::query(
        "SELECT install_id,org_id,app_id,app_version,client_id,client_reference,verification_reference,project_id,verified_at,initiated_by FROM chat_setups WHERE state_hash=$1 AND provider=$2 AND expires_at>now()",
    )
    .bind(digest(&token))
    .bind(provider.as_str())
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(Finished::Unknown { has_state: true });
    };
    let install: Uuid = row.get("install_id");
    let result = match (back.error, back.code) {
        (Some(_), _) | (None, None) => Err(AppError::Invalid(format!(
            "The app was not allowed in {}. Choose Continue in {} to try again.",
            provider.label(),
            provider.label()
        ))),
        (None, Some(code)) => connect(state, provider, &row, &code).await,
    };
    if let Err(error) = &result {
        let message = match error {
            AppError::Invalid(m) | AppError::Unavailable(m) => m.clone(),
            _ => "Hamster could not finish connecting. Choose Continue to try again.".into(),
        };
        sqlx::query("UPDATE chat_setups SET failure=left($2,512) WHERE install_id=$1")
            .bind(install)
            .bind(message)
            .execute(&state.pool)
            .await?;
    }
    result.map(|()| Finished::Known)
}

/// Trades the code for the app's credential and makes the install from the waiting row.
async fn connect(
    state: &AppState,
    provider: Provider,
    row: &sqlx::postgres::PgRow,
    code: &str,
) -> AppResult<()> {
    let install: Uuid = row.get("install_id");
    let org: Uuid = row.get("org_id");
    let client_ref: String = row.get("client_reference");
    let client_secret = secret_store::read(install, &client_ref).await?;
    let redirect = redirect_url(&public_origin(state), provider);
    let (credentials, connected) = provider
        .exchange(row.get("client_id"), &client_secret, code, &redirect)
        .await?;
    let token_ref = secret_store::store(install, Uuid::new_v4(), &credentials.token).await?;
    let app_id: String = row.get("app_id");
    let client_id: String = row.get("client_id");
    // The new bot token is revoked again when the install is not made.
    let made: AppResult<Option<Secrets>> = async {
        let mut tx = state.pool.begin().await?;
        // Consumes the state; a second redirect with the same state finds nothing.
        let consumed = sqlx::query("DELETE FROM chat_setups WHERE install_id=$1")
            .bind(install)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if consumed == 0 {
            return Ok(None);
        }
        let replaced = swap(
            &mut tx,
            Swap {
                org,
                provider,
                install,
                token_ref: token_ref.clone(),
                verification_ref: row.get("verification_reference"),
                connected: &connected,
                app: Some(MadeApp {
                    id: &app_id,
                    version: row.get("app_version"),
                    client_id: Some(&client_id),
                    client_ref: Some(&client_ref),
                }),
                project: row.get("project_id"),
            },
        )
        .await?;
        // The provider may have checked the request URL while the app waited.
        sqlx::query("UPDATE chat_installs SET verified_at=$2 WHERE id=$1 AND $2 IS NOT NULL")
            .bind(install)
            .bind(row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("verified_at"))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(replaced))
    }
    .await;
    match made {
        Ok(Some(replaced)) => {
            super::slack::invalidate_install_caches(install);
            revoke_secrets(replaced).await;
            // An update that needed consent is applied now: edit the admins' update notices,
            // which `swap` moved to this install.
            super::slack::update_notice::settle_soon(
                state,
                provider,
                install,
                row.get("app_version"),
                row.get("initiated_by"),
            );
        }
        Ok(None) => revoke_secrets(vec![(install, vec![token_ref])]).await,
        Err(error) => {
            revoke_secrets(vec![(install, vec![token_ref])]).await;
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Back, Finished, finish};
    use crate::chat::Provider;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_a_redirect_hamster_did_not_start_installs_nothing() -> anyhow::Result<()> {
        studio_db::test_util::isolated("chat_app_unverified_redirect", |pool| async move {
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let back = |state: Option<&str>| Back {
                code: Some("slack-code".into()),
                state: state.map(Into::into),
                error: None,
            };
            assert_eq!(
                finish(&state, Provider::Slack, back(None)).await?,
                Finished::Unknown { has_state: false }
            );
            assert_eq!(
                finish(&state, Provider::Slack, back(Some("not-a-hamster-state"))).await?,
                Finished::Unknown { has_state: true }
            );
            let installs: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_installs")
                .fetch_one(&pool)
                .await?;
            assert_eq!(installs, 0);
            Ok(())
        })
        .await
    }

    #[test]
    fn consent_url_carries_redirect_and_state() {
        let url = super::consent_url(
            "https://slack.com/oauth/v2/authorize?client_id=1.2&scope=chat:write",
            "https://team.example.dev/api/v1/chat/slack/authorized",
            "abc",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://slack.com/oauth/v2/authorize?client_id=1.2&scope=chat:write&redirect_uri=https%3A%2F%2Fteam.example.dev%2Fapi%2Fv1%2Fchat%2Fslack%2Fauthorized&state=abc"
        );
    }
}

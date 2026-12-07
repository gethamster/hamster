use super::*;
use crate::{auth::CurrentUser, variables::sealed};
use axum::{Json, Router, extract::State, routing::get};
use serde::Deserialize;
use sqlx::Row;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/web-search", get(read).put(save))
        .layer(axum::extract::DefaultBodyLimit::max(16_384))
}

pub(super) struct Settings {
    pub provider: String,
    pub server: Option<String>,
    pub owner: Uuid,
    pub secret: Option<String>,
}
// Hosted tenant admins do not own the network. Only operator-owned local placements
// may use a private search server; the value is never supplied by a Settings request.
pub(super) fn private_server_allowed(config: &crate::config::Config) -> bool {
    config.local_container
        || (config.bind.ip().is_loopback()
            && (config.installation == "standalone"
                || url::Url::parse(config.origin()).is_ok_and(|url| match url.host() {
                    Some(url::Host::Domain(host)) => host == "localhost",
                    Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
                    Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
                    None => false,
                })))
}
fn canonical_provider(provider: &str) -> &str {
    // Keep the already-published value readable/writable, but expose one choice.
    if provider == "builtin" {
        "auto"
    } else {
        provider
    }
}
pub(super) async fn load(state: &AppState) -> AppResult<Settings> {
    load_on(&state.pool).await
}
pub(super) async fn load_on<'e, E: sqlx::PgExecutor<'e>>(executor: E) -> AppResult<Settings> {
    let row = sqlx::query("SELECT provider,server_url,secret_owner,secret_ref FROM web_search_settings WHERE singleton")
        .fetch_optional(executor).await?;
    Ok(match row {
        Some(row) => Settings {
            provider: canonical_provider(row.get::<&str, _>("provider")).into(),
            server: row.get("server_url"),
            owner: row.get("secret_owner"),
            secret: row.get("secret_ref"),
        },
        None => Settings {
            provider: "auto".into(),
            server: None,
            owner: Uuid::nil(),
            secret: None,
        },
    })
}
async fn admin(state: &AppState, user: &CurrentUser) -> AppResult<()> {
    let identity = crate::auth::identity::IdentityConfig::from_env()?.ok_or(AppError::Forbidden)?;
    if !crate::auth::identity::installation_admin(&state.pool, user, &identity.issuer).await? {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
fn projection(settings: &Settings) -> Value {
    json!({"provider":settings.provider,"serverUrl":settings.server,"hasApiKey":settings.secret.is_some()})
}
async fn read(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    admin(&state, &user).await?;
    Ok(Json(projection(&load(&state).await?)))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    provider: String,
    server_url: Option<String>,
    api_key: Option<String>,
}
async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    admin(&state, &user).await?;
    let provider = canonical_provider(&input.provider).to_owned();
    if !["auto", "off", "brave", "tavily", "exa", "searxng"].contains(&provider.as_str()) {
        return Err(invalid("Choose a Web search provider."));
    }
    let server = if provider == "searxng" {
        let raw = input.server_url.as_deref().unwrap_or("");
        let url =
            url::Url::parse(raw).map_err(|_| invalid("Enter your SearXNG server address."))?;
        if raw.len() > 2048
            || !["http", "https"].contains(&url.scheme())
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid(
                "Enter an HTTP or HTTPS SearXNG server address without credentials or a query.",
            ));
        }
        if !private_server_allowed(&state.config) {
            super::transport::validate_hosted_server(&url).await?;
        }
        Some(url.to_string())
    } else {
        None
    };
    let mut tx = state.pool.begin().await?;
    // Serialize settings replacement and secret retirement, including the first save.
    sqlx::query("SELECT pg_advisory_xact_lock(77932218)")
        .execute(&mut *tx)
        .await?;
    let old = load_on(&mut *tx).await?;
    let owner = if old.owner.is_nil() {
        Uuid::new_v4()
    } else {
        old.owner
    };
    let uses_key = ["brave", "tavily", "exa"].contains(&provider.as_str());
    let key = zeroize::Zeroizing::new(input.api_key.unwrap_or_default());
    let secret = if uses_key && !key.is_empty() {
        if key.len() > 8192 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(invalid("Enter an API key without spaces."));
        }
        let (keys, _) = sealed::ready()?;
        Some(sealed::store_with(&mut *tx, keys, owner, Uuid::new_v4(), &key, None).await?)
    } else if uses_key && old.provider == provider {
        old.secret.clone()
    } else {
        None
    };
    if uses_key && secret.is_none() {
        return Err(invalid("Enter the provider’s API key."));
    }
    sqlx::query("INSERT INTO web_search_settings(singleton,secret_owner,provider,server_url,secret_ref) VALUES(true,$1,$2,$3,$4) ON CONFLICT(singleton) DO UPDATE SET provider=excluded.provider,server_url=excluded.server_url,secret_ref=excluded.secret_ref")
        .bind(owner).bind(&provider).bind(&server).bind(&secret).execute(&mut *tx).await?;
    if let Some(previous) = old
        .secret
        .filter(|previous| Some(previous) != secret.as_ref())
    {
        sealed::revoke_with(&mut *tx, owner, &previous).await?;
    }
    tx.commit().await?;
    Ok(Json(projection(&Settings {
        provider,
        server,
        owner,
        secret,
    })))
}

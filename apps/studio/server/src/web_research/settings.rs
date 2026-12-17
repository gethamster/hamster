use super::*;
use crate::{
    auth::{
        CurrentUser,
        identity::{Administrator, AdministratorCheck, IdentityConfig, installation_admin_on},
    },
    system_mcp::links::SettingsPage,
    variables::sealed,
};
use axum::{Json, Router, extract::State, routing::get};
use serde::Deserialize;
use sqlx::{PgConnection, Row};
use studio_identity::settings::{
    Authority, Caller, Definition, Entries, InputValue, Resolution, SafeValue, Scope, Target,
    ValueKind, Visibility,
};

const PROVIDERS: &[&str] = &["auto", "off", "brave", "tavily", "exa", "searxng"];
const AGENT_PROVIDERS: &[&str] = &["auto", "off"];
const MAX_SERVER_ADDRESS_BYTES: usize = 2048;
const KEY_PROVIDERS: &[&str] = &["brave", "tavily", "exa"];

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
const READ_SETTINGS: &str =
    "SELECT provider,server_url,secret_owner,secret_ref FROM web_search_settings WHERE singleton";

pub(super) async fn load_on<'e, E: sqlx::PgExecutor<'e>>(executor: E) -> AppResult<Settings> {
    let row = sqlx::query(READ_SETTINGS).fetch_optional(executor).await?;
    Ok(from_row(row))
}

fn from_row(row: Option<sqlx::postgres::PgRow>) -> Settings {
    match row {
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
    }
}
async fn admin(
    db: &mut PgConnection,
    caller: Caller<'_>,
    check: AdministratorCheck,
) -> AppResult<()> {
    let identity = IdentityConfig::from_env()?.ok_or(AppError::Forbidden)?;
    let administrator = match caller.authority {
        Authority::Browser(user) => Administrator::Browser(user.session_id),
        Authority::Agent(_) => Administrator::Agent,
    };
    if !installation_admin_on(db, caller.actor(), administrator, &identity.issuer, check).await? {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

fn browser(user: CurrentUser) -> Caller<'static> {
    Caller {
        authority: Authority::Browser(user),
        target: Target::Instance,
    }
}

fn signed_in_handoff(
    state: &AppState,
    control: &str,
    value: SafeValue,
    reason: &'static str,
) -> Resolution {
    Resolution::NeedsPerson {
        value,
        reason,
        url: SettingsPage::InstanceWebSearch.control_url(&state.config.origin(), control),
    }
}

async fn visible(state: &AppState, caller: Caller<'_>) -> AppResult<Option<Settings>> {
    let mut conn = state.pool.acquire().await?;
    match admin(&mut conn, caller, AdministratorCheck::Read).await {
        Ok(()) => Ok(Some(load_on(&mut *conn).await?)),
        Err(AppError::Forbidden) => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn definitions() -> impl Iterator<Item = &'static Definition> {
    CONTROLS.iter()
}

const PROVIDER: Definition = Definition {
    key: "web-search/provider",
    scope: Scope::Instance,
    page: "web-search",
    label: "Web search provider",
    search_words: &[
        "web search",
        "search provider",
        "turn off web search",
        "enable web search",
    ],
    entries: Entries::One {
        kind: ValueKind::Choice {
            options: AGENT_PROVIDERS,
        },
        visibility: Visibility::Hidden,
        resolve: |state, caller| {
            Box::pin(async move {
                let Some(settings) = visible(state, caller).await? else {
                    return Ok(Resolution::Refused);
                };
                Ok(provider_decision(state, &settings))
            })
        },
        change: Some(|state, caller, value, expected| {
            Box::pin(async move {
                let (InputValue::Text(provider), InputValue::Text(expected)) = (value, expected)
                else {
                    return Err(invalid("Choose a Web search provider."));
                };
                let saved = change(state, caller, Change::Agent { provider, expected }).await?;
                Ok(SafeValue::Text(saved.provider))
            })
        }),
    },
};

static CONTROLS: &[Definition] = &[
    PROVIDER,
    Definition {
        key: "web-search/server-address",
        scope: Scope::Instance,
        page: "web-search",
        label: "Web search server address",
        search_words: &["web search", "searxng", "server address"],
        entries: Entries::One {
            kind: ADDRESS_KIND,
            visibility: Visibility::Hidden,
            resolve: |state, caller| {
                Box::pin(async move {
                    let Some(settings) = visible(state, caller).await? else {
                        return Ok(Resolution::Refused);
                    };
                    Ok(address_decision(state, &settings))
                })
            },
            change: None,
        },
    },
    Definition {
        key: "web-search/api-key",
        scope: Scope::Instance,
        page: "web-search",
        label: "Web search API key",
        search_words: &["web search", "search key", "api key"],
        entries: Entries::One {
            kind: ValueKind::Secret,
            visibility: Visibility::Hidden,
            resolve: |state, caller| {
                Box::pin(async move {
                    let Some(settings) = visible(state, caller).await? else {
                        return Ok(Resolution::Refused);
                    };
                    Ok(key_decision(state, &settings))
                })
            },
            change: None,
        },
    },
];
const ADDRESS_KIND: ValueKind = ValueKind::Address {
    max_bytes: MAX_SERVER_ADDRESS_BYTES,
};

fn provider_decision(state: &AppState, settings: &Settings) -> Resolution {
    let value = SafeValue::Text(settings.provider.clone());
    if AGENT_PROVIDERS.contains(&settings.provider.as_str()) {
        Resolution::Changeable { value }
    } else {
        signed_in_handoff(
            state,
            "provider",
            value,
            "Switch providers in signed-in Web search settings to review what will be removed.",
        )
    }
}

fn address_decision(state: &AppState, settings: &Settings) -> Resolution {
    let value = settings
        .server
        .clone()
        .map_or(SafeValue::Absent, SafeValue::Text);
    signed_in_handoff(
        state,
        if settings.provider == "searxng" {
            "server-address"
        } else {
            "provider"
        },
        value,
        if settings.provider == "searxng" {
            "Set the SearXNG server address in signed-in Web search settings."
        } else {
            "Choose SearXNG in signed-in Web search settings to enter its server address."
        },
    )
}

fn key_decision(state: &AppState, settings: &Settings) -> Resolution {
    let value = SafeValue::SecretPresence {
        present: settings.secret.is_some(),
    };
    signed_in_handoff(
        state,
        if KEY_PROVIDERS.contains(&settings.provider.as_str()) {
            "api-key"
        } else {
            "provider"
        },
        value,
        if KEY_PROVIDERS.contains(&settings.provider.as_str()) {
            "Enter a provider API key in signed-in Web search settings."
        } else {
            "Choose Brave, Tavily or Exa in signed-in Web search settings to enter its API key."
        },
    )
}

fn projection(settings: &Settings) -> Value {
    json!({"provider":settings.provider,"serverUrl":settings.server,"hasApiKey":settings.secret.is_some()})
}
async fn read(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    let caller = browser(user);
    let settings = visible(&state, caller).await?.ok_or(AppError::Forbidden)?;
    Ok(Json(projection(&settings)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Form {
    provider: String,
    server_url: Option<String>,
    api_key: Option<String>,
}

enum Change {
    Browser(Form),
    Agent { provider: String, expected: String },
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(form): Json<Form>,
) -> AppResult<Json<Value>> {
    let caller = browser(user);
    {
        let mut db = state.pool.acquire().await?;
        admin(&mut db, caller, AdministratorCheck::Read).await?;
    }
    let settings = change(&state, caller, Change::Browser(form)).await?;
    Ok(Json(projection(&settings)))
}

async fn change(state: &AppState, caller: Caller<'_>, change: Change) -> AppResult<Settings> {
    let requested = match &change {
        Change::Browser(form) => &form.provider,
        Change::Agent { provider, .. } => provider,
    };
    let provider = canonical_provider(requested).to_owned();
    let allowed = match &change {
        Change::Browser(_) => PROVIDERS,
        Change::Agent { .. } => AGENT_PROVIDERS,
    };
    if !allowed.contains(&provider.as_str()) {
        return Err(invalid("Choose a Web search provider."));
    }
    let server = match &change {
        Change::Browser(form) if provider == "searxng" => {
            let raw = form.server_url.as_deref().unwrap_or("");
            let url =
                url::Url::parse(raw).map_err(|_| invalid("Enter your SearXNG server address."))?;
            if raw.len() > MAX_SERVER_ADDRESS_BYTES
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
        }
        _ => None,
    };
    let rechecked = match caller.authority {
        Authority::Agent(grant) => Some((
            grant,
            crate::agent_access::recheck_member(state, grant.id).await?,
        )),
        Authority::Browser(_) => None,
    };
    let mut tx = state.pool.begin().await?;
    // Serialize settings replacement and secret retirement, including the first save.
    sqlx::query("SELECT pg_advisory_xact_lock(77932218)")
        .execute(&mut *tx)
        .await?;
    if let Some((admitted, rechecked)) = rechecked {
        let live = crate::agent_access::rechecked_grant_on(
            state,
            &rechecked,
            admitted.project_id,
            Some(&mut tx),
        )
        .await?;
        if live.actor_id != admitted.actor_id || live.org_id != admitted.org_id {
            return Err(AppError::Forbidden);
        }
    }
    admin(&mut tx, caller, AdministratorCheck::Write).await?;
    let old = from_row(
        sqlx::query(&format!("{READ_SETTINGS} FOR UPDATE"))
            .fetch_optional(&mut *tx)
            .await?,
    );
    let key = zeroize::Zeroizing::new(match change {
        Change::Browser(form) => form.api_key.unwrap_or_default(),
        Change::Agent { expected, .. } => {
            if expected != old.provider {
                return Err(AppError::Conflict(
                    "The Web search provider changed. Read it again before saving.".into(),
                ));
            }
            if !AGENT_PROVIDERS.contains(&old.provider.as_str()) {
                return Err(AppError::Forbidden);
            }
            String::new()
        }
    });
    if let Authority::Agent(grant) = caller.authority {
        crate::agent_access::audit_operation_in(
            &mut *tx,
            grant,
            crate::settings::UPDATE,
            &Value::Null,
            crate::settings::audit_subject(caller.target.scope().as_str(), PROVIDER.key),
            true,
        )
        .await?;
        if old.provider == provider {
            tx.commit().await?;
            return Ok(old);
        }
    }
    let owner = if old.owner.is_nil() {
        Uuid::new_v4()
    } else {
        old.owner
    };
    let uses_key = KEY_PROVIDERS.contains(&provider.as_str());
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
    Ok(Settings {
        provider,
        server,
        owner,
        secret,
    })
}

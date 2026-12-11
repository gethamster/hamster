//! OAuth clients: those this installation configures, MCP clients that register themselves
//! (RFC 7591), and MCP clients whose `client_id` is the URL of their client metadata document
//! (`client_metadata`). Registration grants nothing. A registered client is a public PKCE
//! client marked unverified, and every connection still needs a signed-in member to consent
//! to one project on Studio's own page.
use super::*;
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

pub(super) const PREFIX: &str = "dcr_";
const MAX_REDIRECTS: usize = 10;
const MAX_NAME: usize = 100;
/// Unused registrations are bounded so anonymous registration cannot grow the table without
/// limit; they lapse after a day, and a used one lapses 90 days after its last token.
pub(super) const MAX_UNUSED: i64 = 1000;
pub(super) const BODY_MAX_BYTES: usize = 16 * 1024;
/// `open` (the default) or `off`. Off, only configured clients can connect: registration is
/// refused and not advertised, and earlier registrations can no longer start a connection.
const SETTING: &str = "STUDIO_AGENT_OAUTH_REGISTRATION";

fn parse(value: Option<&str>) -> Option<bool> {
    match value {
        None | Some("open") => Some(true),
        Some("off") => Some(false),
        Some(_) => None,
    }
}
pub(super) fn validate_setting() -> anyhow::Result<()> {
    let value = studio_core::env::var(SETTING).ok();
    anyhow::ensure!(
        parse(value.as_deref()).is_some(),
        "{SETTING} must be `open` or `off`"
    );
    Ok(())
}
/// Whether MCP clients may register themselves. An unreadable value fails closed.
pub(super) fn open() -> bool {
    parse(studio_core::env::var(SETTING).ok().as_deref()).unwrap_or(false)
}

pub(super) struct Client {
    pub client_id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    /// Configured by this installation, rather than registered by the client itself.
    pub verified: bool,
    /// The provider this installation configured the client as.
    pub provider: Option<String>,
    /// For a client metadata document, the host that publishes it: its `client_id`'s host.
    pub publisher: Option<String>,
}

impl Client {
    /// Whether the client may use this redirect URL: one it lists, exactly. A metadata
    /// document's loopback HTTP URL also matches on any port (RFC 8252 §7.3), because a
    /// published document cannot know the port a local client listens on.
    pub fn allows_redirect(&self, uri: &str) -> bool {
        self.redirect_uris.iter().any(|listed| {
            listed == uri
                || (self.publisher.is_some() || self.client_id == GIT_CLIENT_ID)
                    && loopback_on_any_port(listed, uri)
        })
    }
}

fn loopback_on_any_port(listed: &str, uri: &str) -> bool {
    let (Ok(mut listed), Ok(mut uri)) = (url::Url::parse(listed), url::Url::parse(uri)) else {
        return false;
    };
    let loopback = match listed.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    listed.scheme() == "http"
        && loopback
        && listed.set_port(None).is_ok()
        && uri.set_port(None).is_ok()
        && listed == uri
}

/// A configured client, a live registration, or a client metadata document, read again when
/// its stored copy is over an hour old. A document that cannot be used is `Invalid`.
pub(super) async fn find(state: &AppState, id: &str) -> AppResult<Option<Client>> {
    lookup(state, id, true).await
}

/// The agent kit's Git credential helper: a public PKCE client Studio itself knows, on every
/// install, whatever the registration setting. It returns to a loopback port the helper
/// listens on, and may ask only for the Git resource (`AuthorizationRequest::validate`).
pub const GIT_CLIENT_ID: &str = "hamster-git";

async fn lookup(state: &AppState, id: &str, refresh: bool) -> AppResult<Option<Client>> {
    if id == GIT_CLIENT_ID {
        return Ok(Some(Client {
            client_id: GIT_CLIENT_ID.to_owned(),
            name: "Hamster agent kit".to_owned(),
            redirect_uris: vec![
                "http://127.0.0.1/callback".to_owned(),
                "http://localhost/callback".to_owned(),
            ],
            verified: true,
            provider: None,
            publisher: None,
        }));
    }
    if let Some(client) = state
        .config
        .agent_oauth_clients
        .iter()
        .find(|c| c.client_id == id)
    {
        return Ok(Some(Client {
            client_id: client.client_id.clone(),
            name: client.name.clone(),
            redirect_uris: client.redirect_uris.clone(),
            verified: true,
            provider: Some(client.provider.clone()),
            publisher: None,
        }));
    }
    if !open() {
        return Ok(None);
    }
    if client_metadata::is_document(id) {
        return client_metadata::find(state, id, refresh).await;
    }
    if !id.starts_with(PREFIX) {
        return Ok(None);
    }
    let row: Option<(String, Vec<String>)> = sqlx::query_as(
        "SELECT name,redirect_uris FROM agent_oauth_registrations WHERE client_id=$1 AND expires_at>now()",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map(|(name, redirect_uris)| Client {
        client_id: id.to_owned(),
        name,
        redirect_uris,
        verified: false,
        provider: None,
        publisher: None,
    }))
}

/// The callback ChatGPT registers when the authorization server returns RFC 9207 `iss`.
pub const CHATGPT_REDIRECT_URI: &str = "https://chatgpt.com/connector_platform_oauth_redirect";
/// The callback Claude's web, Desktop, mobile and Cowork clients share.
pub const CLAUDE_REDIRECT_URI: &str = "https://claude.ai/api/mcp/auth_callback";
/// The web callback of Cursor's agents, Grok Bot among them.
pub const CURSOR_WEB_REDIRECT_URI: &str = "https://www.cursor.com/agents/mcp/oauth/callback";

/// A host's OAuth callback: one exact URL, or a prefix the host owns followed by one path segment.
enum Callback {
    Exact(&'static str),
    Prefix(&'static str),
}

impl Callback {
    fn matches(&self, uri: &str) -> bool {
        match self {
            Callback::Exact(callback) => uri == *callback,
            Callback::Prefix(prefix) => uri.strip_prefix(prefix).is_some_and(|segment| {
                !segment.is_empty() && !segment.contains(['/', '?', '#', '.'])
            }),
        }
    }
}

/// Hosts their HTTPS OAuth callbacks identify. A client whose every redirect is one host's own
/// HTTPS callback can only redeem codes at that host, so it is that host whatever name it
/// registered. ChatGPT also uses a per-connector callback under its own path. A loopback
/// callback never pins: any local process can listen on it, so a client that registers one
/// (Cursor's IDE adds `http://localhost:8787/callback`) is known by its name only.
const HOST_REDIRECTS: [(&str, &[Callback]); 3] = [
    (
        "openai",
        &[
            Callback::Exact(CHATGPT_REDIRECT_URI),
            Callback::Prefix("https://chatgpt.com/connector/oauth/"),
        ],
    ),
    ("claude", &[Callback::Exact(CLAUDE_REDIRECT_URI)]),
    ("cursor", &[Callback::Exact(CURSOR_WEB_REDIRECT_URI)]),
];

/// The agent host an OAuth client is: `openai`, `claude`, `codex`, `cursor`, `grok` or `other`.
/// `pinned` when its redirects are that host's own, so the kind is not just a chosen name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Host {
    pub kind: &'static str,
    pub pinned: bool,
}

/// The name this OAuth client registered with (or the configured client's name), for telling
/// which coding client a connection is (`read setup`). `None` when it is not a live client.
pub async fn client_name(state: &AppState, client_id: &str) -> AppResult<Option<String>> {
    Ok(lookup(state, client_id, false)
        .await?
        .map(|client| client.name))
}

/// Which host this OAuth client is, or `None` when it is neither configured nor a live
/// registration. The kind comes from the redirects first, then from the configured provider,
/// then from the registered or published name. The kind chooses what a connection sees; only a
/// pinned host can be trusted with a person's decision (`mcp_apps::decides`). A metadata
/// document is read from its stored copy, whatever its age, so this never fetches it.
pub async fn host(state: &AppState, client_id: &str) -> AppResult<Option<Host>> {
    Ok(lookup(state, client_id, false)
        .await?
        .map(|client| classify(&client)))
}

fn classify(client: &Client) -> Host {
    if let Some(kind) = pinned_kind(&client.redirect_uris) {
        return Host { kind, pinned: true };
    }
    let kind = match client.provider.as_deref() {
        Some("claude") => "claude",
        Some("openai") => "openai",
        Some("grok") => "grok",
        Some(_) => "other",
        None => registered_kind(&client.name),
    };
    Host {
        kind,
        pinned: false,
    }
}

fn pinned_kind(uris: &[String]) -> Option<&'static str> {
    if uris.is_empty() {
        return None;
    }
    HOST_REDIRECTS
        .iter()
        .find(|(_, own)| {
            uris.iter()
                .all(|uri| own.iter().any(|callback| callback.matches(uri)))
        })
        .map(|(kind, _)| *kind)
}

/// The client a self-chosen registration name points to.
fn registered_kind(name: &str) -> &'static str {
    let name = name.to_lowercase();
    let has = |word: &str| {
        name.split(|c: char| !c.is_alphanumeric())
            .any(|part| part == word)
    };
    if has("grok") || has("xai") {
        "grok"
    } else if has("codex") {
        // OpenAI's, but not ChatGPT: Codex has no Work chat or dot to subscribe to events from.
        "codex"
    } else if has("chatgpt") || has("openai") {
        "openai"
    } else if has("claude") || has("anthropic") {
        "claude"
    } else if has("cursor") {
        // Cursor agents, Grok Bot among them, register as Cursor.
        "cursor"
    } else {
        "other"
    }
}

/// Keep a registration that a member connected for as long as its connections can be renewed.
pub(super) async fn used(conn: &mut sqlx::PgConnection, id: &str) -> AppResult<()> {
    sqlx::query("UPDATE agent_oauth_registrations SET last_used_at=now(),expires_at=greatest(expires_at,now()+interval '90 days') WHERE client_id=$1")
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// RFC 7591 client metadata. Unrecognized metadata is ignored, and requested values Studio
/// does not offer (a client secret, refresh tokens) are replaced in the response, as the RFC
/// allows: every registration is a public client using S256 PKCE.
#[derive(Deserialize)]
pub(super) struct Metadata {
    redirect_uris: Option<Vec<String>>,
    client_name: Option<String>,
}

fn refuse(error: &str, description: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":error,"error_description":description})),
    )
        .into_response()
}

pub(super) fn redirects(uris: Option<Vec<String>>) -> Result<Vec<String>, &'static str> {
    let uris = uris.unwrap_or_default();
    if uris.is_empty() || uris.len() > MAX_REDIRECTS {
        return Err("Register 1 to 10 redirect URLs.");
    }
    for uri in &uris {
        let exact = uri.len() <= 2048
            && url::Url::parse(uri).is_ok_and(|url| safe_url(&url) && url.as_str() == uri);
        if !exact {
            return Err("Redirect URLs must be exact canonical HTTPS or loopback HTTP URLs.");
        }
    }
    let mut unique = uris.clone();
    unique.sort();
    unique.dedup();
    Ok(unique)
}

/// The client's own name, or the host of `redirect` when it gives none.
pub(super) fn name(requested: Option<&str>, redirect: &str) -> String {
    let cleaned: String = requested
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let name = if cleaned.is_empty() {
        redirect_host(redirect)
    } else {
        cleaned
    };
    name.chars().take(MAX_NAME).collect()
}

/// Shown on the consent page so a member can tell where an unverified client sends them.
pub(super) fn redirect_host(uri: &str) -> String {
    url::Url::parse(uri)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

pub(super) async fn register(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> AppResult<Response> {
    if !open() {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "register",
            channel = "agent",
            outcome = "rejected",
            error_code = "registration_disabled",
            "MCP OAuth dynamic client registration disabled"
        );
        return Err(AppError::Forbidden);
    }
    let Ok(input) = serde_json::from_slice::<Metadata>(&body) else {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "register",
            channel = "agent",
            outcome = "rejected",
            error_code = "invalid_client_metadata",
            "MCP OAuth client registration rejected"
        );
        return Ok(refuse(
            "invalid_client_metadata",
            "Send client metadata as a JSON object.",
        ));
    };
    let redirect_uris = match redirects(input.redirect_uris) {
        Ok(uris) => uris,
        Err(description) => {
            tracing::warn!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.mcp_oauth",
                stage = "register",
                channel = "agent",
                outcome = "rejected",
                error_code = "invalid_redirect_uri",
                "MCP OAuth client registration rejected"
            );
            return Ok(refuse("invalid_redirect_uri", description));
        }
    };
    let name = name(input.client_name.as_deref(), &redirect_uris[0]);
    let client_id = format!("{PREFIX}{}", random()?);
    let mut tx = state.pool.begin().await?;
    sqlx::query("DELETE FROM agent_oauth_registrations WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let unused: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_oauth_registrations WHERE last_used_at IS NULL",
    )
    .fetch_one(&mut *tx)
    .await?;
    if unused >= MAX_UNUSED {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "register",
            channel = "agent",
            client_name = %name,
            outcome = "rejected",
            error_code = "registration_capacity_exceeded",
            "MCP OAuth client registration capacity exceeded"
        );
        return Err(AppError::Unavailable(
            "Client registration is busy. Try again later.".into(),
        ));
    }
    let issued: i64 = sqlx::query_scalar("INSERT INTO agent_oauth_registrations(client_id,name,redirect_uris,expires_at) VALUES($1,$2,$3,now()+interval '1 day') RETURNING extract(epoch FROM created_at)::bigint")
        .bind(&client_id)
        .bind(&name)
        .bind(&redirect_uris)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.mcp_oauth",
        stage = "register",
        channel = "agent",
        client_id = %client_id,
        client_name = %name,
        outcome = "ok",
        "MCP OAuth client registered"
    );
    Ok((
        StatusCode::CREATED,
        Json(registered(&client_id, &name, &redirect_uris, issued)),
    )
        .into_response())
}

fn registered(client_id: &str, name: &str, redirect_uris: &[String], issued: i64) -> Value {
    json!({
        "client_id": client_id,
        "client_id_issued_at": issued,
        "client_name": name,
        "redirect_uris": redirect_uris,
        "grant_types": ["authorization_code"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "scope": "system:access",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_host_is_pinned_only_by_its_own_redirects() -> anyhow::Result<()> {
        let registered = |name: &str, redirect_uris: &[&str]| {
            classify(&Client {
                client_id: "dcr_x".into(),
                name: name.into(),
                redirect_uris: redirect_uris.iter().map(|uri| (*uri).into()).collect(),
                verified: false,
                provider: None,
                publisher: None,
            })
        };
        let pinned = |kind| Host { kind, pinned: true };
        let named = |kind| Host {
            kind,
            pinned: false,
        };
        let (claude, cursor) = (CLAUDE_REDIRECT_URI, CURSOR_WEB_REDIRECT_URI);
        let cursor_ide = "http://localhost:8787/callback";
        assert_eq!(
            registered("Anything", &[CHATGPT_REDIRECT_URI]),
            pinned("openai")
        );
        let per_connector = "https://chatgpt.com/connector/oauth/c_7f3a";
        assert_eq!(
            registered("Anything", &[per_connector, CHATGPT_REDIRECT_URI]),
            pinned("openai")
        );
        for outside in [
            "https://chatgpt.com/connector/oauth/",
            "https://chatgpt.com/connector/oauth/a/b",
            "https://chatgpt.com/connector/oauth/a?x=1",
            "https://chatgpt.com/connector/oauthx/a",
        ] {
            assert_eq!(
                registered("ChatGPT", &[outside]),
                named("openai"),
                "{outside}"
            );
        }
        assert_eq!(registered("Anything", &[claude]), pinned("claude"));
        assert_eq!(registered("Anything", &[cursor]), pinned("cursor"));
        assert_eq!(registered("Cursor", &[cursor, cursor_ide]), named("cursor"));
        assert_eq!(registered("Anything", &[cursor_ide]), named("other"));
        assert_eq!(
            registered("Claude", &[claude, "https://attacker.example/cb"]),
            named("claude")
        );
        assert_eq!(registered("Anything", &[]), named("other"));
        assert_eq!(
            registered("ChatGPT", &[CHATGPT_REDIRECT_URI, claude]),
            named("openai")
        );
        assert_eq!(
            registered("Claude", &["http://127.0.0.1:33418/callback"]),
            named("claude")
        );

        let client = |client_id: &str, provider: &str, redirect_uris: &[&str]| OAuthClient {
            client_id: client_id.into(),
            name: "Client".into(),
            provider: provider.into(),
            redirect_uris: redirect_uris.iter().map(|uri| (*uri).into()).collect(),
        };
        let state = super::super::oauth::tests::state(
            "https://studio.example",
            vec![
                client("chatgpt", "other", &[CHATGPT_REDIRECT_URI]),
                client(
                    "mixed",
                    "openai",
                    &[CHATGPT_REDIRECT_URI, "http://127.0.0.1:33418/callback"],
                ),
            ],
        )
        .await?;
        assert_eq!(host(&state, "chatgpt").await?, Some(pinned("openai")));
        assert_eq!(host(&state, "mixed").await?, Some(named("openai")));
        assert_eq!(host(&state, "unknown").await?, None);
        Ok(())
    }

    #[test]
    fn registration_names_choose_the_kind() {
        for (name, kind) in [
            ("Grok", "grok"),
            ("Grok Bot (xAI)", "grok"),
            ("ChatGPT", "openai"),
            ("Claude Desktop", "claude"),
            ("Grokky Tools", "other"),
            ("Cursor", "cursor"),
            ("", "other"),
        ] {
            assert_eq!(registered_kind(name), kind, "{name}");
        }
    }

    /// The names each client was seen registering with: ChatGPT and Claude by their own
    /// callbacks, Codex by its client metadata document (`client_name` "Codex", loopback
    /// callbacks), grok.com's connector as "Grok", and Grok Bot as "Cursor" with Cursor's
    /// callbacks. Codex is not ChatGPT: it has no ChatGPT Work chat or dot to subscribe from.
    #[test]
    fn each_client_seen_registering_gets_its_own_kind() {
        let client = |name: &str, redirect_uris: &[&str]| {
            classify(&Client {
                client_id: "dcr_x".into(),
                name: name.into(),
                redirect_uris: redirect_uris.iter().map(|uri| (*uri).into()).collect(),
                verified: false,
                provider: None,
                publisher: None,
            })
            .kind
        };
        let loopback = ["http://127.0.0.1/callback", "http://localhost/callback"];
        assert_eq!(client("ChatGPT", &[CHATGPT_REDIRECT_URI]), "openai");
        assert_eq!(client("Claude", &[CLAUDE_REDIRECT_URI]), "claude");
        assert_eq!(client("Codex", &loopback), "codex");
        assert_eq!(client("Grok", &["https://grok.com/oauth/callback"]), "grok");
        assert_eq!(
            client(
                "Cursor",
                &[CURSOR_WEB_REDIRECT_URI, "http://localhost:8787/callback"]
            ),
            "cursor"
        );
        for (name, kind) in [
            ("ChatGPT", "openai"),
            ("OpenAI", "openai"),
            ("Codex", "codex"),
            ("Codex CLI", "codex"),
            ("Claude", "claude"),
            ("Grok", "grok"),
            ("Cursor", "cursor"),
        ] {
            assert_eq!(registered_kind(name), kind, "{name}");
        }
    }

    #[test]
    fn redirects_must_be_exact_https_or_loopback() {
        let ok = |uri: &str| redirects(Some(vec![uri.into()])).is_ok();
        assert!(ok("https://grok.com/oauth/callback"));
        assert!(ok("http://127.0.0.1:33418/callback"));
        assert!(ok("http://localhost:8080/cb"));
        assert!(!ok("http://grok.com/callback"));
        assert!(!ok("https://GROK.com/callback"));
        assert!(!ok("https://grok.com/callback#x"));
        assert!(!ok("https://user@grok.com/callback"));
        assert!(!ok("cursor://anysphere.cursor-retrieval/oauth"));
        assert!(redirects(None).is_err());
        assert!(redirects(Some(vec![])).is_err());
        assert!(redirects(Some(vec!["https://a.example/cb".into(); 11])).is_err());
        assert_eq!(
            redirects(Some(vec!["https://a.example/cb".into(); 2])).unwrap(),
            vec!["https://a.example/cb"]
        );
    }

    #[test]
    fn setting_defaults_open_and_rejects_unknown_values() {
        assert_eq!(parse(None), Some(true));
        assert_eq!(parse(Some("open")), Some(true));
        assert_eq!(parse(Some("off")), Some(false));
        assert_eq!(parse(Some("OFF")), None);
        assert_eq!(parse(Some("")), None);
    }

    #[test]
    fn names_are_plain_bounded_text_or_the_redirect_host() {
        assert_eq!(
            name(Some("  Grok\n\u{7}Bot "), "https://x.example/cb"),
            "Grok Bot"
        );
        assert_eq!(name(None, "https://grok.com/cb"), "grok.com");
        assert_eq!(name(Some(" \t"), "https://grok.com/cb"), "grok.com");
        assert_eq!(
            name(Some(&"a".repeat(500)), "https://x.example/cb").len(),
            MAX_NAME
        );
    }

    #[test]
    fn response_offers_only_public_authorization_code() {
        let value = registered("dcr_x", "Grok", &["https://grok.com/cb".into()], 1);
        assert_eq!(value["token_endpoint_auth_method"], "none");
        assert_eq!(value["grant_types"], json!(["authorization_code"]));
        assert!(value.get("client_secret").is_none());
    }
}

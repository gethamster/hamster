//! OAuth clients: those this installation configures, and MCP clients that register
//! themselves (RFC 7591). Registration grants nothing. A registered client is a public PKCE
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
const MAX_UNUSED: i64 = 1000;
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
}

/// A configured client, or a live registration.
pub(super) async fn find(state: &AppState, id: &str) -> AppResult<Option<Client>> {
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
        }));
    }
    if !id.starts_with(PREFIX) || !open() {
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
    }))
}

/// The callback ChatGPT registers when the authorization server returns RFC 9207 `iss`.
pub const CHATGPT_REDIRECT_URI: &str = "https://chatgpt.com/connector_platform_oauth_redirect";

/// Whether this OAuth client is ChatGPT: it exists and every redirect it registered is
/// ChatGPT's callback, so a client that adds any other redirect is not. This chooses which
/// tools a connection sees; it grants nothing.
pub async fn chatgpt_client(state: &AppState, client_id: &str) -> AppResult<bool> {
    Ok(find(state, client_id)
        .await?
        .is_some_and(|client| only_chatgpt(&client.redirect_uris)))
}

fn only_chatgpt(uris: &[String]) -> bool {
    !uris.is_empty() && uris.iter().all(|uri| uri == CHATGPT_REDIRECT_URI)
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

fn redirects(uris: Option<Vec<String>>) -> Result<Vec<String>, &'static str> {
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

/// The client's own name, or its redirect host when it gives none.
fn name(requested: Option<&str>, redirect: &str) -> String {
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
        return Err(AppError::Forbidden);
    }
    let Ok(input) = serde_json::from_slice::<Metadata>(&body) else {
        return Ok(refuse(
            "invalid_client_metadata",
            "Send client metadata as a JSON object.",
        ));
    };
    let redirect_uris = match redirects(input.redirect_uris) {
        Ok(uris) => uris,
        Err(description) => return Ok(refuse("invalid_redirect_uri", description)),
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
    async fn chatgpt_client_requires_every_redirect() -> anyhow::Result<()> {
        let client = |client_id: &str, redirect_uris: &[&str]| OAuthClient {
            client_id: client_id.into(),
            name: "Client".into(),
            provider: "openai".into(),
            redirect_uris: redirect_uris.iter().map(|uri| (*uri).into()).collect(),
        };
        let state = super::super::oauth::tests::state(
            "https://studio.example",
            vec![
                client("chatgpt", &[CHATGPT_REDIRECT_URI]),
                client(
                    "mixed",
                    &[CHATGPT_REDIRECT_URI, "http://127.0.0.1:33418/callback"],
                ),
                client("other", &["https://chatgpt.com/connector/oauth/abc"]),
            ],
        )
        .await?;
        assert!(chatgpt_client(&state, "chatgpt").await?);
        assert!(!chatgpt_client(&state, "mixed").await?);
        assert!(!chatgpt_client(&state, "other").await?);
        assert!(!chatgpt_client(&state, "unknown").await?);
        assert!(!only_chatgpt(&[]));
        Ok(())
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

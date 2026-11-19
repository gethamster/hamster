//! OAuth clients identified by a Client ID Metadata Document
//! (draft-ietf-oauth-client-id-metadata-document). The `client_id` is an HTTPS URL, and the JSON
//! document served there names the client and lists its redirect URLs. Only the URL's owner can
//! publish that document, so its name is shown without the warning a self-registered client
//! gets, as the account server does. Like a registration, a document grants nothing: every
//! connection still needs a signed-in member's consent.
//!
//! The document is fetched under SSRF guards: a canonical public HTTPS URL, every resolved
//! address public and pinned for the connection, no proxy, no redirects, a 5-second limit and at
//! most 5 KiB of JSON. A valid document is kept with registrations and read again after an hour.
use super::*;
use registration::Client;
use serde_json::Value;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::Duration,
};
use url::{Host, Url};

const MAX_CLIENT_ID: usize = 512;
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_DOCUMENT_BYTES: usize = 5 * 1024;
/// More addresses than this for one host is refused rather than checked one by one.
const MAX_ADDRESSES: usize = 16;

/// Whether a `client_id` names a metadata document rather than a configured or registered client.
pub(super) fn is_document(id: &str) -> bool {
    id.starts_with("https://")
}

/// Why Studio does not use a client metadata document. Each reason completes the sentence
/// "Studio cannot use this agent's client metadata document: …".
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refusal(pub &'static str);

impl From<Refusal> for AppError {
    fn from(Refusal(reason): Refusal) -> Self {
        AppError::Invalid(format!(
            "Studio cannot use this agent's client metadata document: {reason}. Start again from the agent."
        ))
    }
}

/// The client a document's URL names: from a fresh stored copy, or fetched and stored now.
/// With `refresh` off a stored copy of any age is used and nothing is fetched, so classifying an
/// existing connection never waits on the network.
pub(super) async fn find(state: &AppState, id: &str, refresh: bool) -> AppResult<Option<Client>> {
    let row: Option<(String, Vec<String>, bool)> = sqlx::query_as(
        "SELECT name,redirect_uris,fetched_at>now()-interval '1 hour' FROM agent_oauth_registrations WHERE client_id=$1 AND fetched_at IS NOT NULL AND expires_at>now()",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    match row {
        Some((name, redirect_uris, fresh)) if fresh || !refresh => {
            Ok(Some(client(id, name, redirect_uris)))
        }
        _ if !refresh => Ok(None),
        _ => fetch_and_store(state, id).await.map(Some),
    }
}

async fn fetch_and_store(state: &AppState, id: &str) -> AppResult<Client> {
    let url = metadata_url(id)?;
    let host = url.host_str().unwrap_or_default();
    if !crate::auth::limits::admit_document_fetch(host) {
        return Err(AppError::Unavailable(
            "Studio is reading too many agent client metadata documents. Try again in a minute."
                .into(),
        ));
    }
    let document = tokio::time::timeout(FETCH_TIMEOUT, fetch(&url))
        .await
        .map_err(|_| Refusal("it did not arrive within 5 seconds"))??;
    let (name, redirect_uris) = validate(id, &document)?;
    store(state, id, &name, &redirect_uris).await?;
    Ok(client(id, name, redirect_uris))
}

fn client(id: &str, name: String, redirect_uris: Vec<String>) -> Client {
    Client {
        client_id: id.to_owned(),
        name,
        redirect_uris,
        verified: true,
        provider: None,
        publisher: Some(registration::redirect_host(id)),
    }
}

/// Keep a valid document. An unused one lapses after a day and counts toward the cap on unused
/// registrations; a token exchange keeps it as long as a registration (`registration::used`).
async fn store(state: &AppState, id: &str, name: &str, redirect_uris: &[String]) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("DELETE FROM agent_oauth_registrations WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let (unused, known): (i64, bool) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE last_used_at IS NULL),coalesce(bool_or(client_id=$1),false) FROM agent_oauth_registrations",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if !known && unused >= registration::MAX_UNUSED {
        return Err(AppError::Unavailable(
            "Agent sign-in is busy. Try again later.".into(),
        ));
    }
    sqlx::query("INSERT INTO agent_oauth_registrations(client_id,name,redirect_uris,fetched_at,expires_at) VALUES($1,$2,$3,now(),now()+interval '1 day') ON CONFLICT(client_id) DO UPDATE SET name=excluded.name,redirect_uris=excluded.redirect_uris,fetched_at=excluded.fetched_at,expires_at=greatest(agent_oauth_registrations.expires_at,excluded.expires_at) WHERE agent_oauth_registrations.fetched_at IS NOT NULL")
        .bind(id)
        .bind(name)
        .bind(redirect_uris)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// The part of the client metadata Studio reads. Unknown fields are ignored (RFC 7591 §2).
#[derive(Deserialize)]
struct Metadata {
    client_id: Option<String>,
    client_name: Option<String>,
    redirect_uris: Option<Vec<String>>,
    token_endpoint_auth_method: Option<String>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
    client_secret: Option<Value>,
}

/// Whether the document lets Studio treat the client as public (`none`). The plural
/// `token_endpoint_auth_methods_supported` wins; without it the singular is read; with neither,
/// `none` is assumed (draft-ietf-oauth-client-id-metadata-document-03 §5).
fn permits_none(metadata: &Metadata) -> bool {
    match (
        &metadata.token_endpoint_auth_methods_supported,
        &metadata.token_endpoint_auth_method,
    ) {
        (Some(methods), _) => methods.iter().any(|m| m == "none"),
        (None, Some(method)) => method == "none",
        (None, None) => true,
    }
}

/// The name and redirect URLs of a fetched document, checked against the URL it came from.
/// Redirect URLs follow the same rules as a registration's.
fn validate(id: &str, document: &Value) -> Result<(String, Vec<String>), Refusal> {
    let metadata =
        Metadata::deserialize(document).map_err(|_| Refusal("it is not valid client metadata"))?;
    if metadata.client_id.as_deref() != Some(id) {
        return Err(Refusal("its client_id is not its own URL"));
    }
    if metadata.client_secret.is_some() {
        return Err(Refusal("it contains a client_secret"));
    }
    if !permits_none(&metadata) {
        return Err(Refusal(
            "it does not allow a public client without a secret",
        ));
    }
    if metadata
        .grant_types
        .as_ref()
        .is_some_and(|grants| !grants.iter().any(|g| g == "authorization_code"))
    {
        return Err(Refusal("its grant_types do not include authorization_code"));
    }
    if metadata
        .response_types
        .as_ref()
        .is_some_and(|types| !types.iter().any(|t| t == "code"))
    {
        return Err(Refusal("its response_types do not include code"));
    }
    let redirect_uris = registration::redirects(metadata.redirect_uris).map_err(|_| {
        Refusal("its redirect_uris must be 1 to 10 exact HTTPS or loopback HTTP URLs")
    })?;
    let name = registration::name(metadata.client_name.as_deref(), id);
    Ok((name, redirect_uris))
}

/// The URL a document may be fetched from: canonical HTTPS with a path, no credentials or
/// fragment, and never a loopback name or a private, loopback or link-local literal address.
fn metadata_url(id: &str) -> Result<Url, Refusal> {
    if id.len() > MAX_CLIENT_ID {
        return Err(Refusal("its URL is longer than 512 characters"));
    }
    let url = Url::parse(id).map_err(|_| Refusal("its URL is not valid"))?;
    if url.scheme() != "https" {
        return Err(Refusal("its URL does not use HTTPS"));
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err(Refusal("its URL contains credentials or a fragment"));
    }
    if url.path().is_empty() || url.path() == "/" {
        return Err(Refusal("its URL has no path"));
    }
    if url.as_str() != id {
        return Err(Refusal("its URL is not in canonical form"));
    }
    let public = match url.host() {
        Some(Host::Domain(domain)) => domain != "localhost" && !domain.ends_with(".localhost"),
        Some(Host::Ipv4(ip)) => public_address(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => public_address(IpAddr::V6(ip)),
        None => false,
    };
    if !public {
        return Err(Refusal("its URL does not name a public host"));
    }
    Ok(url)
}

/// Whether an address is globally routable. Private, loopback, link-local, unique-local, CGNAT,
/// documentation, multicast, NAT64, 6to4 and reserved ranges are not.
fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_v4(mapped);
            }
            let s = ip.segments();
            !(ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x0064 && s[1] == 0xff9b)
                || s[0] == 0x2002)
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240)
}

/// The HTTP client every document fetch uses: no proxy, no redirects, bounded time.
fn client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(FETCH_TIMEOUT)
        .timeout(FETCH_TIMEOUT)
}

/// Resolve the host once, refuse it unless every address is public, and pin the connection to
/// those addresses so a second DNS answer cannot send it elsewhere. TLS still checks the name.
async fn fetch(url: &Url) -> Result<Value, Refusal> {
    let unreachable = || Refusal("Studio could not reach it");
    let mut builder = client_builder();
    if let Some(Host::Domain(domain)) = url.host() {
        let port = url.port_or_known_default().unwrap_or(443);
        let addresses: Vec<SocketAddr> = tokio::net::lookup_host((domain, port))
            .await
            .map_err(|_| unreachable())?
            .take(MAX_ADDRESSES + 1)
            .collect();
        if addresses.is_empty()
            || addresses.len() > MAX_ADDRESSES
            || addresses.iter().any(|a| !public_address(a.ip()))
        {
            return Err(Refusal(
                "its host does not resolve only to public addresses",
            ));
        }
        builder = builder.resolve_to_addrs(domain, &addresses);
    }
    let client = builder.build().map_err(|_| unreachable())?;
    download(&client, url.clone()).await
}

/// Read one document: status 200, an `application/json` body of at most 5 KiB, a JSON object.
async fn download(client: &reqwest::Client, url: Url) -> Result<Value, Refusal> {
    let unreachable = || Refusal("Studio could not reach it");
    let mut response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| unreachable())?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(Refusal("its URL did not answer 200 OK"));
    }
    let json = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return Err(Refusal("it is not served as application/json"));
    }
    let too_large = || Refusal("it is larger than 5 KiB");
    if response
        .content_length()
        .is_some_and(|n| n > MAX_DOCUMENT_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| unreachable())? {
        if body.len() + chunk.len() > MAX_DOCUMENT_BYTES {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    let document: Value = serde_json::from_slice(&body).map_err(|_| Refusal("it is not JSON"))?;
    if !document.is_object() {
        return Err(Refusal("it is not a JSON object"));
    }
    Ok(document)
}

#[cfg(test)]
#[path = "client_metadata_tests.rs"]
mod tests;

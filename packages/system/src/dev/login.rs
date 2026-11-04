//! How the fixture members sign in: with the password accounts the fixture seeds in the
//! stack's identity service, or, without one, a short-lived link verified by Studio's
//! `/auth/local` route.
use super::{
    layout::{Layout, ports},
    secrets::Secrets,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;

const CONTEXT: &[u8] = b"system-local-sign-in:v1:";

pub const FOUNDER: (&str, &str) = ("team-founder", "Local founder");
pub const TEAMMATE: (&str, &str) = ("team-demo", "Demo teammate");

/// Studio's browser origin. SUPABUILD_DEV_PUBLIC_ORIGIN puts it behind a public HTTPS
/// tunnel (for example a cloudflared quick tunnel to the web port), so hosted MCP clients
/// such as ChatGPT or Grok can reach this stack; sign-in redirects follow it.
pub fn origin() -> String {
    public_origin(std::env::var("SUPABUILD_DEV_PUBLIC_ORIGIN").ok().as_deref())
        .unwrap_or_else(|| format!("http://localhost:{}", ports().web))
}

/// An `https://host[:port]` origin without a path, or none.
fn public_origin(value: Option<&str>) -> Option<String> {
    let url = url::Url::parse(value?.trim()).ok()?;
    let bare = url.path() == "/" && url.query().is_none() && url.fragment().is_none();
    (url.scheme() == "https" && url.host_str().is_some() && bare)
        .then(|| url.origin().ascii_serialization())
}

pub fn link(secrets: &Secrets, (identity, name): (&str, &str)) -> String {
    let expires = chrono::Utc::now().timestamp() + 110;
    let payload = URL_SAFE_NO_PAD
        .encode(json!({"identity":identity,"name":name,"expires":expires}).to_string());
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secrets.smoke_token.as_bytes()).expect("any key length");
    mac.update(CONTEXT);
    mac.update(payload.as_bytes());
    let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{}/auth/local?code={payload}.{signature}", origin())
}

/// The member's seeded identity-service account (email, password), when there is one.
pub fn account(layout: &Layout, (identity, _): (&str, &str)) -> Option<(String, String)> {
    let logins: serde_json::Value =
        serde_json::from_slice(&std::fs::read(layout.path("fixture/logins.json")).ok()?).ok()?;
    let account = &logins["accounts"][format!("smoke:{identity}")];
    Some((
        account["email"].as_str()?.to_owned(),
        account["password"].as_str()?.to_owned(),
    ))
}

/// What to show for signing in, and the page to open.
pub fn sign_in(layout: &Layout, secrets: &Secrets, who: (&str, &str)) -> (String, String) {
    match account(layout, who) {
        Some((email, password)) => (
            format!("{}  email {email}  password {password}", origin()),
            origin(),
        ),
        None => {
            let link = link(secrets, who);
            (link.clone(), link)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::public_origin;

    #[test]
    fn only_a_bare_https_origin_replaces_localhost() {
        assert_eq!(
            public_origin(Some("https://a-b.trycloudflare.com/")).as_deref(),
            Some("https://a-b.trycloudflare.com")
        );
        for refused in [
            None,
            Some(""),
            Some("http://a.example"),
            Some("https://a.example/x"),
            Some("a.example"),
        ] {
            assert_eq!(public_origin(refused), None, "{refused:?}");
        }
    }
}

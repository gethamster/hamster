//! Short-lived local sign-in links, verified by Studio's `/auth/local` route.
use super::{layout::ports, secrets::Secrets};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;

const CONTEXT: &[u8] = b"system-local-sign-in:v1:";

pub const FOUNDER: (&str, &str) = ("team-founder", "Local founder");
pub const TEAMMATE: (&str, &str) = ("team-demo", "Demo teammate");

pub fn origin() -> String {
    format!("http://localhost:{}", ports::WEB)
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

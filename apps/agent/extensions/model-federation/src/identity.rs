use crate::{Config, Error, Result, bounded_body};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use std::{future::Future, pin::Pin};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// A trusted host source. Implementations must never source tokens from sandbox guests.
pub trait IdentitySource: Send + Sync {
    fn token<'a>(
        &'a self,
        audience: &'a str,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;
}
/// The attached model-only Google service account. No IAM keys or developer credentials.
pub struct GoogleMetadata {
    client: reqwest::Client,
}
impl GoogleMetadata {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: crate::client()?,
        })
    }
}
impl IdentitySource for GoogleMetadata {
    fn token<'a>(
        &'a self,
        audience: &'a str,
        cancel: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        Box::pin(async move {
            let request=self.client.get("http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/identity")
                .header("Metadata-Flavor","Google").query(&[("audience",audience),("format","full")]);
            let response = tokio::select! { _=cancel.cancelled()=>return Err(Error::Cancelled), r=request.send()=>r.map_err(|_|Error::Identity)? };
            if !response.status().is_success()
                || response
                    .headers()
                    .get("metadata-flavor")
                    .and_then(|h| h.to_str().ok())
                    != Some("Google")
            {
                return Err(Error::Identity);
            }
            let bytes = bounded_body(response, 16_384).await?;
            String::from_utf8(bytes).map_err(|_| Error::Identity)
        })
    }
}
#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
}
#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    sub: String,
    email: String,
    exp: u64,
    iat: u64,
    #[serde(default)]
    nbf: Option<u64>,
}
/// Local claim pinning supplements provider signature verification; it does not replace it.
pub(crate) fn validate(raw: &str, config: &Config, now: u64) -> Result<u64> {
    if raw.len() > 16_384
        || !raw
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_ .".contains(&c))
        || raw.contains(' ')
    {
        return Err(Error::Identity);
    }
    let parts: Vec<_> = raw.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|s| s.is_empty()) {
        return Err(Error::Identity);
    }
    let header: Header = serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(parts[0])
            .map_err(|_| Error::Identity)?,
    )
    .map_err(|_| Error::Identity)?;
    let bytes = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(parts[1])
            .map_err(|_| Error::Identity)?,
    );
    let claims: Claims = serde_json::from_slice(&bytes).map_err(|_| Error::Identity)?;
    if header.alg != "RS256"
        || header.kid.is_empty()
        || header.kid.len() > 256
        || claims.iss != "https://accounts.google.com"
        || claims.aud != config.provider.audience()
        || claims.sub != config.google_subject
        || claims.email != config.google_email
        || claims.exp <= now.saturating_add(30)
        || claims.exp > now.saturating_add(3630)
        || claims.iat > now.saturating_add(30)
        || claims.iat >= claims.exp
        || claims.exp.saturating_sub(claims.iat) > 3600
        || claims.nbf.is_some_and(|n| n > now.saturating_add(30))
    {
        return Err(Error::Identity);
    }
    Ok(claims.exp)
}

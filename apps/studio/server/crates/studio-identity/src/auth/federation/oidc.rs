use super::config::{Provider, endpoint};
use crate::error::{AppError, AppResult};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
}

#[derive(Deserialize)]
pub struct Claims {
    pub sub: String,
    pub exp: i64,
    pub nonce: String,
    pub aud: serde_json::Value,
    pub azp: Option<String>,
    pub name: Option<String>,
    pub email: Option<String>,
    pub email_verified: Option<bool>,
}

pub fn unavailable() -> AppError {
    AppError::Unavailable("Sign-in provider is unavailable. Try again.".into())
}

pub fn client() -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| unavailable())
}

async fn json<T: serde::de::DeserializeOwned>(response: reqwest::Response) -> AppResult<T> {
    if !response.status().is_success() {
        return Err(unavailable());
    }
    let bytes = super::super::google::bounded_body(response, 256 * 1024).await?;
    serde_json::from_slice(&bytes).map_err(|_| unavailable())
}

fn provider_endpoint(provider: &Provider, value: &str, local: bool) -> AppResult<()> {
    let target = endpoint(value, local).map_err(|_| unavailable())?;
    let issuer = endpoint(&provider.issuer, local).map_err(|_| unavailable())?;
    let google = provider.issuer == "https://accounts.google.com"
        && target.scheme() == "https"
        && matches!(
            target.host_str(),
            Some("accounts.google.com" | "oauth2.googleapis.com" | "www.googleapis.com")
        );
    if target.origin() != issuer.origin() && !google {
        return Err(unavailable());
    }
    Ok(())
}

pub async fn discover(provider: &Provider, local: bool) -> AppResult<Discovery> {
    let uri = format!(
        "{}/.well-known/openid-configuration",
        provider.issuer.trim_end_matches('/')
    );
    let d: Discovery = json(client()?.get(uri).send().await.map_err(|_| unavailable())?).await?;
    if d.issuer != provider.issuer {
        return Err(unavailable());
    }
    for value in [&d.authorization_endpoint, &d.token_endpoint, &d.jwks_uri] {
        provider_endpoint(provider, value, local)?;
    }
    Ok(d)
}

pub async fn exchange(
    provider: &Provider,
    code: &str,
    verifier: &str,
    nonce: &str,
    callback: &str,
    local: bool,
) -> AppResult<Claims> {
    let discovery = discover(provider, local).await?;
    let secret = provider
        .client_secret_env
        .as_ref()
        .map(|name| studio_core::env::var(name).map_err(|_| unavailable()))
        .transpose()?;
    if secret.as_deref() == Some("") {
        return Err(unavailable());
    }
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", &provider.client_id),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", callback),
    ]
    .into_iter()
    .chain(secret.as_deref().map(|value| ("client_secret", value)))
    .collect::<Vec<_>>();
    #[derive(Deserialize)]
    struct Token {
        id_token: String,
    }
    let token: Token = json(
        client()?
            .post(&discovery.token_endpoint)
            .form(&form)
            .send()
            .await
            .map_err(|_| unavailable())?,
    )
    .await?;
    if token.id_token.len() > 32768 {
        return Err(AppError::Unauthorized);
    }
    let header = decode_header(&token.id_token).map_err(|_| AppError::Unauthorized)?;
    if !matches!(
        header.alg,
        Algorithm::RS256 | Algorithm::ES256 | Algorithm::EdDSA
    ) {
        return Err(AppError::Unauthorized);
    }
    let kid = header
        .kid
        .as_deref()
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .ok_or(AppError::Unauthorized)?;
    let keys: JwkSet = json(
        client()?
            .get(&discovery.jwks_uri)
            .send()
            .await
            .map_err(|_| unavailable())?,
    )
    .await?;
    let matching: Vec<_> = keys
        .keys
        .iter()
        .filter(|j| j.common.key_id.as_deref() == Some(kid))
        .collect();
    if matching.len() != 1 {
        return Err(AppError::Unauthorized);
    }
    let jwk = matching[0];
    use jsonwebtoken::jwk::{KeyAlgorithm, KeyOperations, PublicKeyUse};
    let expected = match header.alg {
        Algorithm::RS256 => KeyAlgorithm::RS256,
        Algorithm::ES256 => KeyAlgorithm::ES256,
        Algorithm::EdDSA => KeyAlgorithm::EdDSA,
        _ => return Err(AppError::Unauthorized),
    };
    if jwk
        .common
        .public_key_use
        .as_ref()
        .is_some_and(|v| *v != PublicKeyUse::Signature)
        || jwk
            .common
            .key_operations
            .as_ref()
            .is_some_and(|v| !v.contains(&KeyOperations::Verify))
        || jwk
            .common
            .key_algorithm
            .as_ref()
            .is_some_and(|v| *v != expected)
    {
        return Err(AppError::Unauthorized);
    }
    let key = DecodingKey::from_jwk(jwk).map_err(|_| AppError::Unauthorized)?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[&provider.issuer]);
    validation.set_audience(&[&provider.client_id]);
    validation.validate_nbf = true;
    validation.leeway = 0;
    validation.required_spec_claims.extend([
        "sub".into(),
        "exp".into(),
        "aud".into(),
        "iss".into(),
    ]);
    let claims = decode::<Claims>(&token.id_token, &key, &validation)
        .map_err(|_| AppError::Unauthorized)?
        .claims;
    let audience_count = claims.aud.as_array().map_or(1, Vec::len);
    if claims.sub.is_empty()
        || claims.sub.len() > 255
        || claims.nonce != nonce
        || claims
            .azp
            .as_deref()
            .is_some_and(|azp| azp != provider.client_id)
        || (audience_count > 1 && claims.azp.as_deref() != Some(provider.client_id.as_str()))
    {
        return Err(AppError::Unauthorized);
    }
    Ok(claims)
}

#[cfg(test)]
#[path = "public_pkce_tests.rs"]
mod public_pkce_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn metadata_cannot_redirect_credentials_to_another_origin() {
        let p = Provider {
            id: "company".into(),
            name: "Company".into(),
            issuer: "https://id.example/realm".into(),
            client_id: "app".into(),
            client_secret_env: Some("TEST_SECRET".into()),
        };
        assert!(provider_endpoint(&p, "https://id.example/token", false).is_ok());
        assert!(provider_endpoint(&p, "https://evil.example/token", false).is_err());
        assert!(provider_endpoint(&p, "http://id.example/token", false).is_err());
    }
}

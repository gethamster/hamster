//! Canonical principals and verification for short-lived internal access tokens.
//!
//! Token verification establishes identity, audience and lifetime. The resource
//! owner must additionally enforce the current grant and execution binding.
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Local OIDC authority for integration tests.
#[cfg(feature = "test-util")]
pub mod test_util;

mod oidc;
pub use oidc::{Authority, Token};
mod service;
pub use service::{ServiceClient, read_private_secret};

/// Directional Ed25519 session proofs, separate from Zitadel access tokens.
pub mod proof;

/// An identity is the exact issuer/subject pair, independent of a session or email.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(try_from = "PrincipalFields")]
pub struct Principal {
    issuer: String,
    subject: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrincipalFields {
    issuer: String,
    subject: String,
}

impl TryFrom<PrincipalFields> for Principal {
    type Error = Error;

    fn try_from(value: PrincipalFields) -> Result<Self, Self::Error> {
        Self::new(value.issuer, value.subject)
    }
}

impl Principal {
    /// Stable gateway membership key containing both provider-owned identifiers.
    pub fn gateway_subject(&self) -> String {
        serde_json::json!([self.issuer(), self.subject()]).to_string()
    }

    /// Construct a principal without normalizing either provider-owned identifier.
    ///
    /// # Errors
    /// Rejects empty, oversized, whitespace-containing or control-containing identifiers.
    pub fn new(issuer: impl Into<String>, subject: impl Into<String>) -> Result<Self, Error> {
        let issuer = issuer.into();
        let subject = subject.into();
        if !identifier(&issuer) || !identifier(&subject) {
            return Err(Error::InvalidPrincipal);
        }
        Ok(Self { issuer, subject })
    }

    /// The exact configured OIDC issuer.
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The issuer-owned subject; never an application session ID.
    pub fn subject(&self) -> &str {
        &self.subject
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && !value.chars().any(char::is_whitespace)
        && !value.chars().any(char::is_control)
}

/// A verifier's operator-owned trust configuration, never supplied by a token.
pub struct Trust<'a> {
    pub issuer: &'a str,
    pub audience: &'a str,
    /// Maximum accepted lifetime in seconds, independent of clock skew.
    pub max_lifetime_seconds: u64,
}

/// Authenticated token data; resource authorization remains with its owning service.
pub struct VerifiedToken {
    pub principal: Principal,
    pub token_id: String,
    pub issued_at: u64,
    pub expires_at: u64,
    claims: Value,
}

impl VerifiedToken {
    /// Read authenticated application claims, which cannot by themselves grant permission.
    pub fn claims(&self) -> &Value {
        &self.claims
    }
}

/// Verification errors contain no credentials or token payloads.
#[derive(Debug, thiserror::Error, Eq, PartialEq)]
pub enum Error {
    #[error("invalid principal")]
    InvalidPrincipal,
    #[error("invalid token trust configuration")]
    InvalidTrust,
    #[error("invalid access token")]
    InvalidToken,
    /// The identity service could not answer: no connection, no complete reply within
    /// the client's timeout (a reply that stalls past it included), or a 502-504 from its
    /// proxy. Waiting for it may help. Also returned when the local clock or random
    /// source fails.
    #[error("identity service unavailable")]
    Unavailable,
    /// The identity service refused the request with a 4xx, such as a 401 for rejected
    /// client credentials. The service answered and turned the client away: waiting will
    /// not change it.
    #[error("identity service rejected the request")]
    Rejected,
    /// The identity service answered, but not with a usable reply: a non-2xx other than a
    /// 4xx or a 502-504 (such as its own 500), an oversized body, a reply cut off before
    /// its end (other than by the timeout), or a body that is not the expected JSON. It
    /// did not refuse the client, but it did not serve it either.
    #[error("identity service request failed")]
    Failed,
}

impl Error {
    /// How an identity service's non-2xx status reads: a 502-504 from its proxy is
    /// [`Error::Unavailable`], a 4xx is [`Error::Rejected`], and any other is
    /// [`Error::Failed`]. Other clients of the same service (Studio's own Zitadel calls)
    /// read it this way too.
    #[must_use]
    pub fn from_status(status: reqwest::StatusCode) -> Self {
        match status.as_u16() {
            502..=504 => Self::Unavailable,
            400..=499 => Self::Rejected,
            _ => Self::Failed,
        }
    }

    /// How a failed request or body read reads: only a connection that was never made or
    /// a reply that did not complete in time, including one that stalls mid-body past the
    /// client's timeout, means the identity service could not answer. A reply cut off after
    /// it began for any other reason, or one that does not decode, is a failed answer.
    #[must_use]
    #[allow(clippy::needless_pass_by_value)] // Fits `map_err(Error::from_transport)`.
    pub fn from_transport(error: reqwest::Error) -> Self {
        if error.is_connect() || error.is_timeout() {
            Self::Unavailable
        } else {
            Self::Failed
        }
    }
}

/// Select one signing key for a supported asymmetric OIDC algorithm.
///
/// # Errors
/// Rejects ambiguous key IDs, non-signing keys, algorithm mismatches and symmetric keys.
pub fn verification_key(
    keys: &JwkSet,
    kid: &str,
    algorithm: Algorithm,
) -> Result<DecodingKey, Error> {
    use jsonwebtoken::jwk::{KeyAlgorithm, KeyOperations, PublicKeyUse};
    if !identifier(kid) || kid.len() > 256 {
        return Err(Error::InvalidToken);
    }
    let mut matching = keys
        .keys
        .iter()
        .filter(|key| key.common.key_id.as_deref() == Some(kid));
    let key = matching.next().ok_or(Error::InvalidToken)?;
    if matching.next().is_some() {
        return Err(Error::InvalidToken);
    }
    let expected = match algorithm {
        Algorithm::RS256 => KeyAlgorithm::RS256,
        Algorithm::RS384 => KeyAlgorithm::RS384,
        Algorithm::RS512 => KeyAlgorithm::RS512,
        Algorithm::ES256 => KeyAlgorithm::ES256,
        Algorithm::ES384 => KeyAlgorithm::ES384,
        Algorithm::EdDSA => KeyAlgorithm::EdDSA,
        _ => return Err(Error::InvalidToken),
    };
    if key
        .common
        .public_key_use
        .as_ref()
        .is_some_and(|v| *v != PublicKeyUse::Signature)
        || key
            .common
            .key_operations
            .as_ref()
            .is_some_and(|v| !v.contains(&KeyOperations::Verify))
        || key
            .common
            .key_algorithm
            .as_ref()
            .is_some_and(|v| *v != expected)
    {
        return Err(Error::InvalidToken);
    }
    let encoded = serde_json::to_value(key).map_err(|_| Error::InvalidToken)?;
    if algorithm == Algorithm::EdDSA && (encoded["kty"] != "OKP" || encoded["crv"] != "Ed25519") {
        return Err(Error::InvalidToken);
    }
    DecodingKey::from_jwk(key).map_err(|_| Error::InvalidToken)
}

/// Verify an Ed25519 token against an explicitly trusted public key set.
///
/// # Errors
/// Rejects invalid signatures, ambiguous keys, wrong issuers/audiences, expired
/// or future tokens, unbounded lifetimes and missing principal/token identities.
pub fn verify(
    token: &str,
    keys: &JwkSet,
    trust: &Trust<'_>,
    now: u64,
) -> Result<VerifiedToken, Error> {
    if !identifier(trust.issuer) || !identifier(trust.audience) || trust.max_lifetime_seconds == 0 {
        return Err(Error::InvalidTrust);
    }
    if token.len() > 16 * 1024 {
        return Err(Error::InvalidToken);
    }
    let invalid = |_| Error::InvalidToken;
    let header = decode_header(token).map_err(invalid)?;
    if header.alg != Algorithm::EdDSA {
        return Err(Error::InvalidToken);
    }
    let kid = header
        .kid
        .filter(|v| identifier(v))
        .ok_or(Error::InvalidToken)?;
    let key = verification_key(keys, &kid, Algorithm::EdDSA)?;
    let mut validation = Validation::new(Algorithm::EdDSA);
    validation.set_issuer(&[trust.issuer]);
    validation.set_audience(&[trust.audience]);
    validation.set_required_spec_claims(&["iss", "sub", "aud", "exp", "iat", "jti"]);
    // Check time against one caller-supplied clock below, without implicit leeway.
    validation.validate_exp = false;
    validation.validate_nbf = false;
    let claims = decode::<Value>(token, &key, &validation)
        .map_err(invalid)?
        .claims;
    let issued_at = claims["iat"].as_u64().ok_or(Error::InvalidToken)?;
    let expires_at = claims["exp"].as_u64().ok_or(Error::InvalidToken)?;
    if issued_at > now
        || expires_at <= now
        || expires_at <= issued_at
        || expires_at - issued_at > trust.max_lifetime_seconds
        || claims
            .get("nbf")
            .is_some_and(|v| v.as_u64().is_none_or(|n| n > now))
    {
        return Err(Error::InvalidToken);
    }
    let principal = Principal::new(
        claims["iss"].as_str().ok_or(Error::InvalidToken)?,
        claims["sub"].as_str().ok_or(Error::InvalidToken)?,
    )
    .map_err(|_| Error::InvalidToken)?;
    let token_id = claims["jti"]
        .as_str()
        .filter(|v| identifier(v))
        .ok_or(Error::InvalidToken)?
        .to_owned();
    Ok(VerifiedToken {
        principal,
        token_id,
        issued_at,
        expires_at,
        claims,
    })
}

#[cfg(test)]
mod tests;

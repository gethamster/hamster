//! Canonical principals and verification for short-lived internal access tokens.
//!
//! Token verification establishes identity, audience and lifetime. The resource
//! owner must additionally enforce the current grant and execution binding.
//! It also holds the out-of-turn capability list that binding verification enforces,
//! the thread agent's own ports, which are reserved from previews, and the bounds on a
//! sandbox's wake that the preview open page waits out, the names by which a caller
//! renews the token of an open sandbox access stream, and whether coding uses Cursor.
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

/// Local OIDC authority for integration tests.
#[cfg(feature = "test-util")]
pub mod test_util;

mod oidc;
pub use oidc::{Authority, Token};
mod service;
pub use service::{
    ISSUER_TRANSPORT_CA_FILE, ISSUER_TRANSPORT_ORIGIN, ServiceClient, read_private_secret,
};

/// Directional P-384 session proofs, separate from Zitadel access tokens.
pub mod proof;

/// TLS policy for enrolled private service peers, independent of public clients.
pub mod private_tls;

/// The Studio tool capabilities a thread minion's runtime calls outside any model turn:
/// re-declaring the previews it restored after a wake, and the idle suspension with its
/// code checkpoint. Studio admits these, and only these, on a generation's binding
/// without a harness session; the agent limits its out-of-turn clients to them. Adding
/// one widens what a binding key can call without a session.
pub const RUNTIME_CAPABILITIES: &[&str] = &[
    "web.search",
    "web.fetch",
    "team.verdict_refresh.claim",
    "team.verdict_refresh.complete",
    "team.preview",
    "team.code_checkpoint",
    "team.suspend",
    "team.source.authorize_remote",
    // The knowledge a delivery used, for the delivery fetch log (`apps/agent/src/knowledge_use.rs`).
    "team.knowledge.used",
    // Knowledge on demand from the sandbox's `knowledge` command, outside any turn
    // (`apps/agent/src/knowledge_fetch.rs`).
    "team.knowledge.read",
    "team.knowledge.search",
];

/// Whether delivery may start Cursor sessions; Studio offers Cursor for coding only then. Off
/// since Foundry, November 2026: every Cursor start in a thread sandbox failed with "Start
/// coding provider: Permission denied", and a connected Cursor was chosen before the built-in
/// session. Turn this on again once a thread runs Cursor end to end.
pub const CURSOR_CODING: bool = false;

/// Port the thread agent serves on inside its sandbox. The sandbox entry
/// (`apps/agent/sandbox/entry.sh`) spells it again in shell, in
/// the agent's `--bind`: change both together.
pub const AGENT_PORT: u16 = 18785;
/// The agent's System relay: a reserved guest-loopback endpoint inside the sandbox, never
/// exposed directly by the guest network.
pub const SYSTEM_RELAY_PORT: u16 = 18786;
/// Ports the thread agent itself serves inside its sandbox, which no preview may name.
/// The agent refuses to declare them; Studio refuses them on `team.preview`, which is the
/// boundary, since anything holding the binding key can call it.
pub const RESERVED_PREVIEW_PORTS: [u16; 2] = [AGENT_PORT, SYSTEM_RELAY_PORT];

/// How long a sandbox may wait for a node, as while its node pool scales up, before
/// the owner reports that it does not serve and alerts. The sandbox is kept and goes on
/// waiting. Its start window opens once a node takes it.
pub const SANDBOX_CAPACITY_WITHIN: Duration = Duration::from_secs(600);
/// How long a started sandbox has to serve its agent before the owner counts a loss.
pub const SANDBOX_START_WITHIN: Duration = Duration::from_secs(180);
/// How long a woken thread's runtime gives each restored preview app to answer.
pub const PREVIEW_READY_WITHIN: Duration = Duration::from_secs(150);
/// How long the preview open page waits for a suspended thread's app before it gives
/// up: the sandbox's wait for a node, its start window, then its app's ready window.
pub const PREVIEW_WAKE_WITHIN: Duration = SANDBOX_CAPACITY_WITHIN
    .saturating_add(SANDBOX_START_WITHIN)
    .saturating_add(PREVIEW_READY_WITHIN);

/// Response header by which sandbox access says that a `ForwardTcp` stream takes a newer
/// token in a frame. An older sandbox access sends no such header and ends a stream that
/// sends the frame, so a caller sends the frame only after it read this header with the
/// value [`STREAM_RENEWAL_VERSION`].
pub const STREAM_RENEWAL_HEADER: &str = "x-system-stream-renewal";
/// The one renewal frame format: a `TcpForwardFrame` whose only field is
/// [`STREAM_RENEWAL_FIELD`], a string that holds the caller's newer token.
pub const STREAM_RENEWAL_VERSION: &str = "1";
/// Protobuf field number of the newer token in a renewal frame. OpenShell's frame uses
/// fields 1 and 2. Protobuf keeps 50000 to 99999 for an organization's own use, so a
/// later OpenShell field cannot take this number. Sandbox access consumes the frame; the
/// gateway never receives it.
pub const STREAM_RENEWAL_FIELD: u32 = 50_001;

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
    /// The trust configuration is invalid: a misconfigured issuer, signing keys or
    /// metadata, or a TLS handshake with the identity service that failed (its certificate
    /// is not trusted, or it does not speak TLS). Waiting will not change it.
    #[error("invalid trust configuration or failed TLS handshake with the identity service")]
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
    /// The issuer's address answered 404 for the OIDC discovery document, so nothing
    /// serves the identity service there. The credentials were not sent. Either the
    /// configured issuer is wrong, or the route to it is not in place: a proxy without
    /// the identity paths, or a hosted tenant whose public route is not published. It
    /// works once that route serves the issuer. Every caller that treats a 4xx as final
    /// treats this the same way.
    #[error("identity service is not served at its issuer address (discovery answered 404)")]
    NotServed,
    /// The request got no usable reply, though the service was not unreachable: a non-2xx
    /// other than a 4xx or a 502-504 (such as the service's own 500), an oversized body, a
    /// body that is not the expected JSON, or a request error other than a connect failure,
    /// a failed TLS handshake or the timeout, whether before the reply began (a connection
    /// reset once the request went out) or after (a reply cut off). A connection reset or
    /// closed during the TLS handshake is a connect failure, so [`Error::Unavailable`]. It
    /// was not refused, but it was not served either.
    #[error("identity service request failed")]
    Failed,
}

impl Error {
    /// How an identity service's non-2xx status reads: a 502-504 from its proxy is
    /// [`Error::Unavailable`], a 4xx is [`Error::Rejected`], and any other is
    /// [`Error::Failed`].
    #[must_use]
    pub fn from_status(status: reqwest::StatusCode) -> Self {
        match status.as_u16() {
            502..=504 => Self::Unavailable,
            400..=499 => Self::Rejected,
            _ => {
                tracing::warn!(
                    status = status.as_u16(),
                    "identity service answered a status that is not a refusal"
                );
                Self::Failed
            }
        }
    }

    /// How a request error reads. A TLS handshake that failed is [`Error::InvalidTrust`],
    /// though reqwest reports it as a connect error. Otherwise only a connection that was
    /// never made, or a request that did not complete in time (including a reply that
    /// stalls mid-body past the client's timeout), is [`Error::Unavailable`]; every other
    /// error, whether before or after the reply began, is [`Error::Failed`].
    #[must_use]
    #[allow(clippy::needless_pass_by_value)] // Fits `map_err(Error::from_transport)`.
    pub fn from_transport(error: reqwest::Error) -> Self {
        if tls_handshake_failed(&error) {
            Self::InvalidTrust
        } else if error.is_connect() || error.is_timeout() {
            Self::Unavailable
        } else {
            // `Failed` alone does not say what broke; the cause is not a secret.
            let error = error.without_url();
            tracing::warn!(%error, cause = ?std::error::Error::source(&error), "identity service request failed");
            Self::Failed
        }
    }
}

/// Whether `error` is a failed TLS handshake. reqwest reports the handshake as part of
/// connecting (`is_connect`); a TLS error later in the exchange, such as a fatal alert
/// while the body is read, is not one, and stays a failed request. The connector carries
/// the `rustls::Error` inside nested `io::Error`s, reached through `get_ref`, which
/// `source()` skips, so both are walked. A reset or close during the handshake carries a
/// plain `io::Error` instead, so it stays a connect error. Should the wrapping change,
/// this reads false and the failure stays a connect error (waited out): the safe
/// direction. The tests against an untrusted certificate pin the current shape.
#[must_use]
pub fn tls_handshake_failed(error: &reqwest::Error) -> bool {
    if !error.is_connect() {
        return false;
    }
    let mut cause = std::error::Error::source(error);
    while let Some(current) = cause {
        let mut wrapped = Some(current);
        while let Some(inner) = wrapped {
            if inner.is::<rustls::Error>() {
                return true;
            }
            wrapped = inner
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::get_ref)
                .map(|inner| inner as &(dyn std::error::Error + 'static));
        }
        cause = current.source();
    }
    false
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
    DecodingKey::from_jwk(signing_key(keys, kid, algorithm)?).map_err(|_| Error::InvalidToken)
}

fn signing_key<'a>(
    keys: &'a JwkSet,
    kid: &str,
    algorithm: Algorithm,
) -> Result<&'a jsonwebtoken::jwk::Jwk, Error> {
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
    Ok(key)
}

fn access_token_key(keys: &JwkSet, kid: &str, algorithm: Algorithm) -> Result<DecodingKey, Error> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use jsonwebtoken::jwk::{AlgorithmParameters, EllipticCurve};

    let key = signing_key(keys, kid, algorithm)?;
    let supported = match (&key.algorithm, algorithm) {
        (AlgorithmParameters::RSA(rsa), Algorithm::RS256 | Algorithm::RS384 | Algorithm::RS512) => {
            let modulus = URL_SAFE_NO_PAD
                .decode(&rsa.n)
                .map_err(|_| Error::InvalidToken)?;
            let first = modulus.iter().position(|byte| *byte != 0);
            first.is_some_and(|first| {
                (modulus.len() - first) * 8 - modulus[first].leading_zeros() as usize >= 3072
            })
        }
        (AlgorithmParameters::EllipticCurve(ec), Algorithm::ES384) => {
            ec.curve == EllipticCurve::P384
        }
        _ => false,
    };
    if !supported {
        return Err(Error::InvalidToken);
    }
    DecodingKey::from_jwk(key).map_err(|_| Error::InvalidToken)
}

/// Verify a token against an explicitly trusted public key set.
///
/// Accepts only RSA keys of at least 3072 bits and P-384.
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
    let kid = header
        .kid
        .filter(|v| identifier(v))
        .ok_or(Error::InvalidToken)?;
    let key = access_token_key(keys, &kid, header.alg)?;
    let mut validation = Validation::new(header.alg);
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

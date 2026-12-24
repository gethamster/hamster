//! Workload federation for one trusted, tenant-bound model connection.
//! No provider credential enters a sandbox, a log, or durable storage.
mod config;
mod identity;
pub use config::{Config, Owner, Provider};
pub use identity::{GoogleMetadata, IdentitySource};
use serde::Deserialize;
use std::{
    fmt,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::Mutex, time::Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// The error type of a 502 whose model request may have reached the provider without a
/// response. The model broker and the sandbox owner's relay mark their unknown outcomes
/// with it, and the native client never sends such a call again (see
/// `docs/model-broker-contract.md`). Both sides import this one value, so they cannot drift
/// within a build. They deploy separately, so a test pins the wire value.
pub const OUTCOME_UNKNOWN: &str = "model_relay_outcome_unknown";

/// The error type of the model broker's 429 when the provider rate limited a call (its
/// 429, or a 503 with `Retry-After`). The provider did not run the call, so it settles
/// `failed` and a new call may be sent after the wait. The body's `error.retryAfterMs`
/// carries the provider's `Retry-After` when it sent one; the native client waits it out
/// with bounded backoff (see `docs/model-broker-contract.md`). Both sides import this value.
pub const PROVIDER_RATE_LIMITED: &str = "model_provider_rate_limited";

/// Provider-error class the broker puts on `error.class`. Old clients ignore the field
/// and keep today's generic sentence. Both sides import these values.
pub const CLASS_CREDIT: &str = "credit";
pub const CLASS_KEY: &str = "key";
pub const CLASS_BUSY: &str = "busy";
pub const CLASS_PROVIDER: &str = "provider";
pub const CLASS_MODEL_NOT_FOUND: &str = "model_not_found";
pub const CLASS_OTHER: &str = "other";
/// What the broker adds on `error.code` when the request is longer than the model's context. Its
/// `class` stays [`CLASS_OTHER`], so an old client handles the answer as before. The value is
/// OpenAI's own code, which Adam reads on a direct connection too.
pub const CODE_OVER_CONTEXT: &str = "context_length_exceeded";
/// The broker's own billing refusal, never a provider class.
pub const CLASS_BILLING: &str = "billing";
/// The broker's own refusal, a 403, because billing has ended for the instance: adding credit
/// changes nothing.
pub const CLASS_BILLING_ENDED: &str = "billing_ended";
/// The broker's own refusal, a 429, because calls that still run hold the rest of the credit.
/// It comes back when they end.
pub const CLASS_CREDIT_HELD: &str = "credit_held";

/// Long-lasting classes are not retried. Brief ones retry as a provider error does today.
pub fn long_lasting_class(class: &str) -> bool {
    matches!(class, CLASS_CREDIT | CLASS_KEY | CLASS_MODEL_NOT_FOUND)
}

pub type Result<T> = std::result::Result<T, Error>;
/// Deliberately contains no remote diagnostics or credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Configuration,
    Identity,
    Provider,
    Expiration,
    Cancelled,
    Timeout,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Model federation {:?}", self)
    }
}
impl std::error::Error for Error {}

/// An in-memory credential. Its explicit accessor is only for a trusted transport header.
#[derive(Clone)]
pub struct Credential {
    token: Zeroizing<String>,
    deadline: Instant,
}
impl Credential {
    pub fn bearer(&self) -> &str {
        &self.token
    }
}
impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential([REDACTED])")
    }
}

/// Single-flight, expiry-aware exchange. A rejected old token cannot invalidate its replacement.
pub struct Federation {
    config: Config,
    source: Arc<dyn IdentitySource>,
    client: reqwest::Client,
    endpoint: String,
    cache: Mutex<Option<Credential>>,
}
impl Federation {
    pub fn new(
        config: Config,
        runtime_tenant: &str,
        source: Arc<dyn IdentitySource>,
    ) -> Result<Self> {
        config.validate_for(runtime_tenant)?;
        let endpoint = config.provider.endpoint().into();
        Ok(Self {
            config,
            source,
            client: client()?,
            endpoint,
            cache: Mutex::new(None),
        })
    }
    /// Resolve with one overall deadline, including a wait behind another exchange.
    pub async fn resolve(
        &self,
        rejected: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Credential> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        tokio::select! {
            biased;
            _=cancel.cancelled()=>Err(Error::Cancelled),
            result=tokio::time::timeout(Duration::from_secs(10),self.resolve_inner(rejected,cancel))=>result.map_err(|_|Error::Timeout)?,
        }
    }
    async fn resolve_inner(
        &self,
        rejected: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Credential> {
        let mut cache = self.cache.lock().await;
        if let Some(value) = cache.as_ref()
            && value.deadline > Instant::now()
            && rejected != Some(value.bearer())
        {
            return Ok(value.clone());
        }
        *cache = None;
        let started = Instant::now();
        let issued_lower_bound = now()?;
        let identity = Zeroizing::new(
            self.source
                .token(self.config.provider.audience(), cancel)
                .await?,
        );
        let subject_expiry = identity::validate(&identity, &self.config, now()?)?;
        let body = match &self.config.provider {
            Provider::OpenAi {
                identity_provider_id,
                service_account_id,
            } => {
                serde_json::json!({"grant_type":"urn:ietf:params:oauth:grant-type:token-exchange","subject_token_type":"urn:ietf:params:oauth:token-type:jwt","subject_token":identity.as_str(),"identity_provider_id":identity_provider_id,"service_account_id":service_account_id})
            }
            Provider::Anthropic {
                organization_id,
                federation_rule_id,
                service_account_id,
                workspace_id,
            } => {
                serde_json::json!({"grant_type":"urn:ietf:params:oauth:grant-type:jwt-bearer","assertion":identity.as_str(),"federation_rule_id":federation_rule_id,"organization_id":organization_id,"service_account_id":service_account_id,"workspace_id":workspace_id})
            }
        };
        let response = self
            .client
            .post(&self.endpoint)
            .json(&body)
            .send()
            .await
            .map_err(|_| Error::Provider)?;
        if !response.status().is_success() {
            return Err(Error::Provider);
        }
        let bytes = Zeroizing::new(bounded_body(response, 32_768).await?);
        let reply: Reply = serde_json::from_slice(&bytes).map_err(|_| Error::Provider)?;
        let current = now()?;
        let (token, lifetime) = reply.validate(
            &self.config.provider,
            issued_lower_bound,
            current,
            subject_expiry,
        )?;
        let deadline = started + Duration::from_secs(lifetime);
        if deadline <= Instant::now() {
            return Err(Error::Expiration);
        }
        let credential = Credential {
            token: Zeroizing::new(token),
            deadline,
        };
        *cache = Some(credential.clone());
        Ok(credential)
    }
}
#[derive(Deserialize)]
struct Reply {
    access_token: String,
    token_type: String,
    expires_in: u64,
    expires_at: Option<u64>,
    scope: Option<String>,
}
impl Reply {
    fn validate(
        self,
        provider: &Provider,
        started: u64,
        now: u64,
        subject_expiry: u64,
    ) -> Result<(String, u64)> {
        if self.token_type != "Bearer"
            || self.access_token.is_empty()
            || self.access_token.len() > 16_384
            || !self.access_token.bytes().all(|c| c.is_ascii_graphic())
            || self.expires_in <= 30
            || self.expires_in > provider.max_lifetime()
        {
            return Err(Error::Provider);
        }
        let absolute = match provider {
            Provider::OpenAi { .. } => self.expires_at.ok_or(Error::Expiration)?,
            Provider::Anthropic { .. } => self
                .expires_at
                .unwrap_or(started.saturating_add(self.expires_in)),
        };
        let limit = started
            .saturating_add(self.expires_in)
            .min(subject_expiry)
            .min(absolute);
        if limit <= now.saturating_add(30) {
            return Err(Error::Expiration);
        }
        let allowed = match provider {
            Provider::OpenAi { .. } => self.scope.as_deref().is_some_and(openai_scope),
            Provider::Anthropic { .. } => self.scope.as_deref() == Some("workspace:inference"),
        };
        if !allowed {
            return Err(Error::Provider);
        }
        Ok((
            self.access_token,
            limit.saturating_sub(started).saturating_sub(30),
        ))
    }
}

fn openai_scope(value: &str) -> bool {
    let scopes: Vec<_> = value.split_whitespace().collect();
    // Current Responses-only mappings use endpoint scopes. Keep each known
    // family separate so compatibility cannot admit broader or mixed grants.
    scopes.len() <= 2
        && scopes
            .iter()
            .enumerate()
            .all(|(index, scope)| !scopes[..index].contains(scope))
        && [
            ["api.model.request", "api.model.read"],
            ["api.responses.write", "api.responses.read"],
        ]
        .iter()
        .any(|family| {
            scopes.contains(&family[0]) && scopes.iter().all(|scope| family.contains(scope))
        })
}

fn now() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| Error::Expiration)
}
fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| Error::Configuration)
}
async fn bounded_body(mut response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(Error::Provider);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Provider)? {
        if body.len().saturating_add(chunk.len()) > max {
            return Err(Error::Provider);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
#[cfg(test)]
mod tests;

//! Operator configuration; no model or browser request may supply these values.
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Aggregate {
    pub max_calls: i64,
    pub max_input_bytes: i64,
    pub max_output_bytes: i64,
    pub window_seconds: i64,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub aggregate: Aggregate,
    pub max_calls: i32,
    pub max_input_bytes: i64,
    pub max_output_bytes: i64,
    pub max_output_tokens: i64,
    pub duration_seconds: i64,
}
impl Policy {
    pub fn validate(&self) -> AppResult<()> {
        if !(1..=10_000).contains(&self.aggregate.max_calls)
            || !(1024..=1_073_741_824).contains(&self.aggregate.max_input_bytes)
            || !(1024..=268_435_456).contains(&self.aggregate.max_output_bytes)
            || !(60..=3600).contains(&self.aggregate.window_seconds)
            || !(1..=100).contains(&self.max_calls)
            || !(1024..=67_108_864).contains(&self.max_input_bytes)
            || !(1024..=16_777_216).contains(&self.max_output_bytes)
            || !(1..=65_536).contains(&self.max_output_tokens)
            || !(60..=3600).contains(&self.duration_seconds)
        {
            return Err(AppError::Invalid(
                "A finite hosted model policy is required.".into(),
            ));
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct Config {
    pub tenant: String,
    authority: String,
    pub policy: Policy,
}
impl Config {
    pub fn new(tenant: String, authority: String, policy: Policy) -> AppResult<Self> {
        policy.validate()?;
        if tenant.is_empty()
            || tenant.len() > 128
            || !tenant
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || authority.len() < 32
            || authority.len() > 256
            || !authority.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(AppError::Invalid(
                "Invalid hosted model configuration.".into(),
            ));
        }
        Ok(Self {
            tenant,
            authority,
            policy,
        })
    }
    pub fn authenticate(&self, headers: &axum::http::HeaderMap) -> AppResult<()> {
        let mut values = headers.get_all(axum::http::header::AUTHORIZATION).iter();
        let token = values
            .next()
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.strip_prefix("Bearer "))
            .ok_or(AppError::Unauthorized)?;
        if values.next().is_some()
            || token
                .as_bytes()
                .ct_eq(self.authority.as_bytes())
                .unwrap_u8()
                != 1
        {
            return Err(AppError::Unauthorized);
        }
        Ok(())
    }
}
pub fn from_env() -> AppResult<Option<Config>> {
    let names = [
        "STUDIO_MODEL_TENANT_ID",
        "STUDIO_MODEL_BROKER_AUTHORITY",
        "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
    ];
    let vals = names.map(|n| crate::env::var(n).ok());
    if vals.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [Some(tenant), Some(authority), Some(policy)] = vals else {
        return Err(AppError::Invalid(
            "Hosted model configuration must be complete.".into(),
        ));
    };
    let policy = serde_json::from_str(&policy).map_err(|_| {
        AppError::Invalid(
            "Studio cannot use the hosted model limits. Ask an administrator to check them.".into(),
        )
    })?;
    if crate::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .ok()
        .as_ref()
        == Some(&authority)
    {
        return Err(AppError::Invalid(
            "Model broker authority must be separate from System authority.".into(),
        ));
    }
    Config::new(tenant, authority, policy).map(Some)
}
#[cfg(test)]
#[path = "model_access_config_tests.rs"]
mod tests;

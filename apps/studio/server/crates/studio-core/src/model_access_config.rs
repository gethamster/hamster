//! Operator configuration; no model or browser request may supply these values.
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
/// The instance's hourly count. Conversation calls are counted in it and never refused by it;
/// its amounts are recorded with the window and decide nothing. The count of built-in coding
/// uses its length.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Aggregate {
    pub max_calls: i64,
    pub max_input_bytes: i64,
    pub max_output_bytes: i64,
    pub window_seconds: i64,
}
impl Default for Aggregate {
    fn default() -> Self {
        Self {
            max_calls: 200,
            max_input_bytes: WINDOW_INPUT_CEILING,
            max_output_bytes: WINDOW_OUTPUT_CEILING,
            window_seconds: 3600,
        }
    }
}
// The built-in coding budget, used when the policy has no `coding` block. These are
// placeholders pending a cost decision; change them only with that decision.
/// Calls one thread's built-in coding session may make per coding window.
pub const CODING_MAX_CALLS: i32 = 300;
/// The output token limit of one coding call, under the broker's 64,000 ceiling.
pub const CODING_MAX_OUTPUT_TOKENS: i64 = 16_384;
/// How long a thread's coding window lasts.
pub const CODING_DURATION_SECONDS: i64 = 3600;
/// Coding calls every thread of the instance may make per aggregate window.
pub const CODING_AGGREGATE_MAX_CALLS: i64 = 3000;
/// The coding count's share of the instance's aggregate window. It has no window length
/// of its own: it counts the coding calls of the instance's current aggregate window.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct CodingAggregate {
    pub max_calls: i64,
}
impl Default for CodingAggregate {
    fn default() -> Self {
        Self {
            max_calls: CODING_AGGREGATE_MAX_CALLS,
        }
    }
}
/// The hard ceilings of one interactive window's bytes (the table's checks).
pub const WINDOW_INPUT_CEILING: i64 = 67_108_864;
pub const WINDOW_OUTPUT_CEILING: i64 = 16_777_216;
/// The hard ceilings of one aggregate window's bytes (the table's checks).
pub const AGGREGATE_INPUT_CEILING: i64 = 1_073_741_824;
pub const AGGREGATE_OUTPUT_CEILING: i64 = 268_435_456;
/// The budget of a delivery thread's built-in coding session (`class: "coding"` on a
/// reservation), counted apart from the conversation's own budget. `max_input_bytes` and
/// `max_output_bytes` are per-call limits and default to the policy's own. The coding
/// window and the coding aggregate count hold the per-call limit times their call limit,
/// within the hard ceilings; see `docs/model-studio-admission.md`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Coding {
    pub max_calls: i32,
    pub max_output_tokens: i64,
    pub duration_seconds: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_input_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_bytes: Option<i64>,
    pub aggregate: CodingAggregate,
}
impl Default for Coding {
    fn default() -> Self {
        Self {
            max_calls: CODING_MAX_CALLS,
            max_output_tokens: CODING_MAX_OUTPUT_TOKENS,
            duration_seconds: CODING_DURATION_SECONDS,
            max_input_bytes: None,
            max_output_bytes: None,
            aggregate: CodingAggregate::default(),
        }
    }
}
impl Coding {
    fn valid(&self) -> bool {
        (1..=1000).contains(&self.max_calls)
            && (1..=64_000).contains(&self.max_output_tokens)
            && (60..=3600).contains(&self.duration_seconds)
            && self
                .max_input_bytes
                .is_none_or(|n| (1024..=WINDOW_INPUT_CEILING).contains(&n))
            && self
                .max_output_bytes
                .is_none_or(|n| (1024..=WINDOW_OUTPUT_CEILING).contains(&n))
            && (1..=10_000).contains(&self.aggregate.max_calls)
    }
}
/// The coding budget with every limit resolved against its policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodingLimits {
    pub max_calls: i32,
    pub max_output_tokens: i64,
    pub duration_seconds: i64,
    /// One call's input and output bytes.
    pub call_input_bytes: i64,
    pub call_output_bytes: i64,
    pub aggregate_max_calls: i64,
}
impl CodingLimits {
    /// A coding window's bytes: the per-call limits times its calls, within the ceilings.
    pub fn window_bytes(&self) -> (i64, i64) {
        scaled(
            self,
            i64::from(self.max_calls),
            WINDOW_INPUT_CEILING,
            WINDOW_OUTPUT_CEILING,
        )
    }
    /// The instance's coding bytes in an aggregate window that allows `calls` coding calls.
    pub fn aggregate_bytes(&self, calls: i64) -> (i64, i64) {
        scaled(
            self,
            calls,
            AGGREGATE_INPUT_CEILING,
            AGGREGATE_OUTPUT_CEILING,
        )
    }
}
fn scaled(limits: &CodingLimits, calls: i64, input: i64, output: i64) -> (i64, i64) {
    (
        limits.call_input_bytes.saturating_mul(calls).min(input),
        limits.call_output_bytes.saturating_mul(calls).min(output),
    )
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// The input bytes and the output tokens of one call.
    pub max_input_bytes: i64,
    pub max_output_tokens: i64,
    // The hourly amounts below limit no conversation. They stay readable, because an account
    // site from before this still sends them, and an earlier Studio requires them.
    #[serde(default)]
    pub aggregate: Aggregate,
    #[serde(default = "conversation_calls")]
    pub max_calls: i32,
    /// Also the output bytes of one coding call when `coding` names none.
    #[serde(default = "coding_output_bytes")]
    pub max_output_bytes: i64,
    /// How long a conversation's counting window lasts.
    #[serde(default = "conversation_seconds")]
    pub duration_seconds: i64,
    /// Optional: without it the coding budget is the built-in default ([`Coding::default`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coding: Option<Coding>,
}
fn conversation_calls() -> i32 {
    20
}
fn coding_output_bytes() -> i64 {
    1_048_576
}
fn conversation_seconds() -> i64 {
    3600
}
impl Policy {
    /// The coding budget: the policy's `coding` block, or the built-in default.
    pub fn coding(&self) -> Coding {
        self.coding.clone().unwrap_or_default()
    }
    /// The coding budget's limits, with per-call bytes defaulting to this policy's.
    pub fn coding_limits(&self) -> CodingLimits {
        let coding = self.coding();
        CodingLimits {
            max_calls: coding.max_calls,
            max_output_tokens: coding.max_output_tokens,
            duration_seconds: coding.duration_seconds,
            call_input_bytes: coding.max_input_bytes.unwrap_or(self.max_input_bytes),
            call_output_bytes: coding.max_output_bytes.unwrap_or(self.max_output_bytes),
            aggregate_max_calls: coding.aggregate.max_calls,
        }
    }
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
            || !self.coding().valid()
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

//! The decision provider: one interface over decision-model APIs only (feature note §12). A
//! provider turns the neutral questions into its own wire request and reads its own answers back
//! into neutral `Answers`; Studio sends the request and owns the timeout. There is no chat or
//! completion endpoint and no fallback: any error comes back as a string and the caller stays
//! silent (fail closed, §12.4). Adapters are pure, so each is tested with fixtures.
pub mod foundry;
pub mod gemini;
pub mod jev;
pub mod openai;
pub mod wire;

use super::decide::{Answers, Question, Thresholds};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};

/// Tier 2 timeout (§12.4).
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// The provider kinds Studio has an adapter for. The stored name is `as_str`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Typesafe,
    Gemini,
    Openai,
    AzureFoundry,
}

impl Kind {
    pub const ALL: [Kind; 4] = [
        Kind::Typesafe,
        Kind::Gemini,
        Kind::Openai,
        Kind::AzureFoundry,
    ];

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Typesafe => "typesafe",
            Kind::Gemini => "gemini",
            Kind::Openai => "openai",
            Kind::AzureFoundry => "azure_foundry",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Typesafe => "Jev (through Hamster's model broker)",
            Kind::Gemini => "Gemini Decision 1 (Gemini API)",
            Kind::Openai => "OpenAI Decisions",
            Kind::AzureFoundry => "Microsoft-Decision-1.1 (Azure AI Foundry)",
        }
    }

    /// Whether the adapter's request and answer shapes were checked against the provider's
    /// published documentation. An unverified adapter is refused unless an operator names it in
    /// `STUDIO_DECISION_UNVERIFIED_PROVIDERS` (comma separated kind names).
    pub fn verified(self) -> bool {
        !matches!(self, Kind::AzureFoundry)
    }

    pub fn enabled(self) -> bool {
        self.verified()
            || studio_core::env::var("STUDIO_DECISION_UNVERIFIED_PROVIDERS")
                .is_ok_and(|list| list.split(',').any(|n| n.trim() == self.as_str()))
    }

    /// Whether Studio accepts `model` for the kind: a pinned id for each decision model, or, for
    /// Azure, a deployment name checked only for shape.
    pub fn model_ok(self, model: &str) -> bool {
        match self {
            Kind::Typesafe => jev::pinned_version(model),
            Kind::Gemini => model == gemini::MODEL,
            Kind::Openai => model == openai::MODEL,
            Kind::AzureFoundry => {
                !model.is_empty()
                    && model.len() <= 64
                    && model
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
            }
        }
    }
}

/// How a request proves who sends it. The key itself is added at send time and never kept here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auth {
    Bearer,
    Header(&'static str),
}

#[derive(Debug, PartialEq)]
pub enum Route {
    /// The provider's own endpoint, with the caller's key.
    Direct { url: String, auth: Auth },
    /// The model broker, which holds the platform key.
    Broker { path: &'static str },
}

#[derive(Debug)]
pub struct Request {
    pub route: Route,
    pub body: Value,
}

/// What a provider's answer carries once read.
#[derive(Debug, Default)]
pub struct Decision {
    pub answers: Answers,
    pub input_tokens: Option<i64>,
    /// What the call cost in USD, when the provider says (OpenRouter's `usage.cost`).
    pub cost_usd: Option<f64>,
    /// The upstream the model broker used (`openrouter`); `None` off the broker.
    pub upstream: Option<String>,
    /// The broker's billing receipt for the call; `None` when the call was not billed.
    pub billing_event: Option<String>,
}

pub trait DecisionProvider: Send + Sync {
    fn kind(&self) -> Kind;
    /// The pinned model id.
    fn model(&self) -> &str;
    /// Engage, reply and addressee thresholds for this provider and model version.
    fn thresholds(&self) -> Thresholds;
    /// The wire request for `state` and `questions`; an error means it cannot be asked.
    fn request(&self, state: &str, questions: &[Question]) -> Result<Request, String>;
    /// Reads a 2xx body. Any answer that is missing, refused or out of range is an error.
    fn parse(&self, body: &Value, questions: &[Question]) -> Result<Decision, String>;
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .expect("static client")
    })
}

/// The provider's error text from a non-2xx body: `{error:{message}}`, `{error:"code"}` (the
/// broker) or `{message}`.
pub fn error_message(body: &Value) -> &str {
    body["error"]["message"]
        .as_str()
        .or(body["error"].as_str())
        .or(body["message"].as_str())
        .unwrap_or("no message")
}

/// The header that carries a team's own OpenRouter key to the model broker.
const TEAM_KEY_HEADER: &str = "x-openrouter-key";
/// The header that carries a broker call's attribution. A header, so an older broker, which
/// forwards the body as sent, never passes it upstream.
const ATTRIBUTION_HEADER: &str = "x-decision-attribution";

/// Whether the broker itself refused, in a way that lasts until someone acts: it has no
/// OpenRouter key, or the instance has no credit. A reply that names its upstream came from
/// OpenRouter, not the broker. Passing faults (a timeout, `billing_unavailable`) are not here.
fn lasting_refusal(status: reqwest::StatusCode, upstream: Option<&str>, body: &Value) -> bool {
    upstream.is_none()
        && matches!(
            (status.as_u16(), body["error"].as_str()),
            (503, Some("not_configured")) | (402, Some("payment_required"))
        )
}

/// Asks the provider. `key` is the caller's credential. A broker route needs none; with one
/// (the team's own OpenRouter key) the broker uses it instead of the platform key, and the call
/// is not charged to the instance. A broker call also carries `attribution` (organization,
/// project, channel, tier), which the broker puts on the instance's billing receipt and never
/// sends upstream. Errors carry the status and the provider's message, never the key or the URL.
/// An error that starts with `not_configured` means no decision model can answer here, so the
/// caller works as it does without one; the broker's lasting refusals are such errors.
pub async fn decide(
    provider: &dyn DecisionProvider,
    key: Option<&str>,
    state: &str,
    questions: &[Question],
    attribution: Value,
) -> Result<Decision, String> {
    let request = provider.request(state, questions)?;
    let through_broker = matches!(request.route, Route::Broker { .. });
    let builder = match request.route {
        Route::Direct { url, auth } => {
            let key = key
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .ok_or("not_configured: no API key")?;
            let builder = client().post(url);
            match auth {
                Auth::Bearer => builder.bearer_auth(key),
                Auth::Header(name) => builder.header(name, key),
            }
        }
        Route::Broker { path } => {
            // ponytail: chat ids are ASCII; a non-ASCII tag fails the call (silence), not the bill.
            let builder = crate::model_access::sessions::broker(path)
                .map_err(|_| "not_configured: no broker authority")?
                .timeout(TIMEOUT)
                .header(ATTRIBUTION_HEADER, attribution.to_string());
            match key.map(str::trim).filter(|k| !k.is_empty()) {
                Some(key) => builder.header(TEAM_KEY_HEADER, key),
                None => builder,
            }
        }
    };
    let response = builder
        .json(&request.body)
        .send()
        .await
        .map_err(|e| format!("transport: {}", e.without_url()))?;
    let status = response.status();
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| v.len() <= 64)
            .map(str::to_owned)
    };
    let (upstream, billing_event) = (header("x-decision-upstream"), header("x-billing-event-id"));
    let body: Value = response
        .json()
        .await
        .map_err(|e| format!("status {status}: body: {}", e.without_url()))?;
    if !status.is_success() {
        let error = format!("status {status}: {}", error_message(&body));
        if through_broker && lasting_refusal(status, upstream.as_deref(), &body) {
            tracing::warn!(%error, "the model broker refuses decisions; work goes on without the decision model");
            return Err(format!("not_configured: {error}"));
        }
        return Err(error);
    }
    let mut decision = provider.parse(&body, questions)?;
    decision.upstream = upstream;
    decision.billing_event = billing_event;
    Ok(decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_brokers_own_lasting_refusals_count_as_not_configured() {
        let lasting = |status: u16, upstream, error: &str| {
            let status = reqwest::StatusCode::from_u16(status).unwrap();
            lasting_refusal(status, upstream, &serde_json::json!({ "error": error }))
        };
        assert!(lasting(503, None, "not_configured"));
        assert!(lasting(402, None, "payment_required"));
        // Passing faults keep holding the work, and OpenRouter's own refusal is not the broker's.
        assert!(!lasting(503, None, "billing_unavailable"));
        assert!(!lasting(429, None, "credit_held"));
        assert!(!lasting(402, Some("openrouter"), "payment_required"));
    }
}

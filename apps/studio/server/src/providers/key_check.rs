//! Checks a model API key with its provider before Studio saves it, so a mistyped
//! key fails where the person entered it, not at Chief's first turn.
//!
//! Only a provider's own refusal blocks the save. When the provider cannot be
//! reached from this Studio (no internet access, or a network that allows only
//! the sandboxes out), the key is saved unchecked and the reason is logged.
use super::*;
use std::{collections::BTreeMap, time::Duration};

struct Check {
    provider: &'static str,
    url: &'static str,
    header: &'static str,
    prefix: &'static str,
    extra: Option<(&'static str, &'static str)>,
}

fn check_for(library: &str) -> Option<Check> {
    match library {
        "openrouter" => Some(Check {
            provider: "OpenRouter",
            url: "https://openrouter.ai/api/v1/key",
            header: "authorization",
            prefix: "Bearer ",
            extra: None,
        }),
        "anthropic" => Some(Check {
            provider: "Anthropic",
            url: "https://api.anthropic.com/v1/models?limit=1",
            header: "x-api-key",
            prefix: "",
            extra: Some(("anthropic-version", "2023-06-01")),
        }),
        "openai" => Some(Check {
            provider: "OpenAI",
            url: "https://api.openai.com/v1/models",
            header: "authorization",
            prefix: "Bearer ",
            extra: None,
        }),
        _ => None,
    }
}

/// What the provider said about the key.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Accepted,
    Refused,
    Unknown(String),
}

fn verdict(status: reqwest::StatusCode) -> Verdict {
    match status.as_u16() {
        200..=299 => Verdict::Accepted,
        401 | 403 => Verdict::Refused,
        other => Verdict::Unknown(format!("the provider answered {other}")),
    }
}

/// Refuses a key its provider rejects; accepts any other library or an unreachable provider.
pub(super) async fn verify(library: &str, credentials: &BTreeMap<String, String>) -> AppResult<()> {
    let Some(check) = check_for(library) else {
        return Ok(());
    };
    let Some(key) = credentials.values().next() else {
        return Ok(());
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| AppError::Unavailable("Could not check the API key. Try again.".into()))?;
    let mut request = client
        .get(check.url)
        .header(check.header, format!("{}{key}", check.prefix));
    if let Some((name, value)) = check.extra {
        request = request.header(name, value);
    }
    let outcome = match request.send().await {
        Ok(response) => verdict(response.status()),
        Err(error) => Verdict::Unknown(error.without_url().to_string()),
    };
    match outcome {
        Verdict::Accepted => Ok(()),
        Verdict::Refused => Err(AppError::Invalid(format!(
            "{} refused this API key. Check that you copied the whole key, then try again.",
            check.provider
        ))),
        Verdict::Unknown(reason) => {
            tracing::warn!(provider = check.provider, %reason, "API key saved without a check");
            Ok(())
        }
    }
}

#[cfg(test)]
mod key_check_tests {
    use super::*;

    #[test]
    fn only_a_refusal_blocks_the_key() {
        assert_eq!(verdict(reqwest::StatusCode::OK), Verdict::Accepted);
        assert_eq!(verdict(reqwest::StatusCode::UNAUTHORIZED), Verdict::Refused);
        assert_eq!(verdict(reqwest::StatusCode::FORBIDDEN), Verdict::Refused);
        assert!(matches!(
            verdict(reqwest::StatusCode::TOO_MANY_REQUESTS),
            Verdict::Unknown(_)
        ));
    }

    #[test]
    fn checks_only_direct_model_keys() {
        for library in ["openrouter", "anthropic", "openai"] {
            assert!(check_for(library).is_some(), "{library}");
        }
        for library in ["openai-compatible", "claude-code", "codex", "bedrock"] {
            assert!(check_for(library).is_none(), "{library}");
        }
    }
}

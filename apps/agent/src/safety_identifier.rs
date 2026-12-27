//! Where the caller's safety identifier goes on a model call.
//!
//! The harness gives every `openai/…` model a digest of the signed-in person, under its own
//! option name. OpenAI takes it as `safety_identifier`. A server that only speaks OpenAI's
//! API may refuse a field it does not know, and has no use for the digest, so it gets none.

use adam::model::ModelRequest;
use serde_json::Value;

/// The harness's option name, which no provider reads.
pub(crate) const HARNESS: &str = "safetyIdentifier";
/// OpenAI's own field name.
pub(crate) const OPENAI: &str = "safety_identifier";

/// Gives the identifier to OpenAI under its field name and leaves it out for a server that
/// only speaks OpenAI's API. `endpoint` says the selected connection names such a server; the
/// two provider names that always mean one need no such hint.
pub(crate) fn place(request: &mut ModelRequest, provider: &str, endpoint: bool) {
    let is_openai = match provider {
        "openai.responses" => !endpoint,
        "openai.chat" | "openai-compatible.responses" => false,
        _ => return,
    };
    let Some(all) = request.provider_options.as_mut() else {
        return;
    };
    let Some(options) = all.get_mut("openai").and_then(Value::as_object_mut) else {
        return;
    };
    let identifier = options.shift_remove(HARNESS);
    if !is_openai {
        options.shift_remove(OPENAI);
    } else if let Some(identifier) = identifier {
        options.entry(OPENAI).or_insert(identifier);
    }
    if options.is_empty() {
        all.shift_remove("openai");
    }
    if all.is_empty() {
        request.provider_options = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adam::model::{
        LanguageModel as _,
        model_auth::transport::ModelAuth,
        providers::{OpenAiChatModel, OpenAiResponsesModel},
    };
    use adam_protocol::ModelMessage;
    use serde_json::json;

    fn auth() -> adam_protocol::SessionAuthContext {
        adam_protocol::SessionAuthContext {
            authenticator: "oidc".into(),
            issuer: Some("https://identity.example".into()),
            principal_id: "member".into(),
            principal_type: "user".into(),
            subject: Some("member".into()),
            attributes: Default::default(),
        }
    }

    /// The options the harness itself makes for a signed-in person's call.
    fn harness_request(authored: Value) -> ModelRequest {
        ModelRequest {
            provider_options: adam_harness::provider_safety::merge_provider_safety_identifier(
                &adam::model::reference_for_id("openai/any-model"),
                authored.as_object(),
                Some(&auth()),
            ),
            max_output_tokens: Some(12),
            ..ModelRequest::new(vec![ModelMessage::user_text("hello")])
        }
    }

    fn digest() -> String {
        adam_harness::provider_safety::invocation_owner_key(Some(&auth()))
    }

    fn chat_body(request: &ModelRequest) -> Value {
        let model = OpenAiChatModel::new("any-model", ModelAuth::ApiKey("unused".into()));
        assert_eq!(model.provider(), "openai.chat");
        Value::Object(model.build_body(request).unwrap())
    }

    fn responses_body(request: &ModelRequest) -> Value {
        let model = OpenAiResponsesModel::new("any-model", ModelAuth::ApiKey("unused".into()));
        assert_eq!(model.provider(), "openai.responses");
        Value::Object(model.build_body(request).unwrap())
    }

    #[test]
    fn openai_gets_the_identifier_under_its_own_field_name() {
        let mut request = harness_request(json!({}));
        place(&mut request, "openai.responses", false);
        let body = responses_body(&request);
        assert_eq!(body["safety_identifier"], digest());
        assert!(body.get("safetyIdentifier").is_none(), "{body}");
    }

    #[test]
    fn a_compatible_server_gets_no_identifier_and_keeps_every_other_option() {
        for (provider, endpoint) in [
            ("openai.chat", false),
            ("openai.chat", true),
            ("openai-compatible.responses", false),
            ("openai.responses", true),
        ] {
            let mut request = harness_request(json!({"openai": {"temperature": 0.5}}));
            place(&mut request, provider, endpoint);
            let body = if provider == "openai.chat" {
                chat_body(&request)
            } else {
                responses_body(&request)
            };
            assert!(!body.to_string().contains(&digest()), "{provider}: {body}");
            assert_eq!(body["temperature"], 0.5, "{provider}");
        }
    }

    #[test]
    fn a_request_with_only_the_identifier_keeps_no_empty_options() {
        let mut request = harness_request(json!({}));
        place(&mut request, "openai.chat", true);
        assert!(request.provider_options.is_none());
    }

    #[test]
    fn other_providers_keep_their_options() {
        for provider in ["openrouter.chat", "anthropic.messages", "gateway"] {
            let mut request = harness_request(json!({}));
            let before = request.provider_options.clone();
            place(&mut request, provider, false);
            assert_eq!(request.provider_options, before, "{provider}");
        }
    }
}

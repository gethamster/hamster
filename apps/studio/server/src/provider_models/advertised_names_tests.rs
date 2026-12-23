use super::{candidates, makers_limit};
use serde_json::Value;
use std::collections::BTreeMap;

/// OpenRouter's public list on 24 December 2026: every Anthropic, Google, OpenAI and Particle
/// model with its context window. When a model we offer is newer than this file, add its
/// entry from <https://openrouter.ai/api/v1/models>.
fn listed() -> BTreeMap<String, u64> {
    serde_json::from_str(include_str!("testdata/openrouter_limits.json")).unwrap()
}

fn limit(listed: &BTreeMap<String, u64>, provider: &str, model: &str) -> Option<u64> {
    makers_limit(provider, model).or_else(|| {
        candidates(provider, model)
            .iter()
            .find_map(|id| listed.get(id).copied())
    })
}

/// The models we offer by name: the agent's own defaults (its tests keep that file complete),
/// the ones Settings lists for ChatGPT, and the ones it accepts for Vertex.
fn offered() -> Vec<(String, String)> {
    let named: BTreeMap<String, Vec<String>> =
        serde_json::from_str(include_str!("../../../../../contracts/offered-models.json")).unwrap();
    let chatgpt = crate::providers::codex_models()
        .into_iter()
        .filter_map(|model| model["id"].as_str().map(str::to_owned));
    let vertex = studio_core::model_access_vertex_config::MODELS.map(str::to_owned);
    named
        .into_iter()
        .flat_map(|(provider, models)| models.into_iter().map(move |m| (provider.clone(), m)))
        .chain(chatgpt.map(|model| ("chatgpt".to_owned(), model)))
        .chain(vertex.into_iter().map(|model| ("vertex".to_owned(), model)))
        .collect()
}

#[test]
fn every_model_we_offer_has_a_limit() {
    let listed = listed();
    let missing: Vec<_> = offered()
        .into_iter()
        .filter(|(provider, model)| {
            // ChatGPT has one fixed limit, which must not exceed what the model takes.
            let (provider, least) = match provider.as_str() {
                "chatgpt" => ("openai", crate::provider_models::catalog::CHATGPT_WINDOW),
                other => (other, 1),
            };
            limit(&listed, provider, model).is_none_or(|tokens| tokens < least)
        })
        .collect();
    assert!(missing.is_empty(), "no limit for {missing:?}");
}

/// Every Claude model in the list, under each name a direct key or a Bedrock region gives it.
#[test]
fn every_listed_claude_is_found_under_its_direct_and_bedrock_names() {
    let listed = listed();
    let mut checked = 0;
    for (id, tokens) in &listed {
        let Some(dotted) = id.strip_prefix("anthropic/") else {
            continue;
        };
        let direct = dotted.replace('.', "-");
        for (provider, model) in [
            ("anthropic", dotted.to_owned()),
            ("anthropic", direct.clone()),
            ("anthropic", format!("{direct}-20260115")),
            ("anthropic", format!("{direct}-latest")),
            ("anthropic", format!("us.anthropic.{direct}")),
            ("openrouter", format!("anthropic/{dotted}")),
            ("openrouter", format!("anthropic/{dotted}:nitro")),
            ("openrouter", format!("anthropic/{direct}")),
            ("bedrock", format!("anthropic.{direct}")),
            ("bedrock", format!("us.anthropic.{direct}")),
            ("bedrock", format!("eu.anthropic.{direct}")),
            ("bedrock", format!("apac.anthropic.{direct}")),
            ("bedrock", format!("global.anthropic.{direct}-v1")),
            ("bedrock", format!("us.anthropic.{direct}-20260115-v1:0")),
        ] {
            let tokens = makers_limit(provider, &model).unwrap_or(*tokens);
            let found = limit(&listed, provider, &model);
            assert_eq!(found, Some(tokens), "{provider}/{model}");
            checked += 1;
        }
    }
    assert!(checked >= 14 * 20, "only {checked} names were checked");
}

/// The list says 1,000,000 for Sonnet 4.5, but Anthropic takes 200,000. A conversation that is
/// only shortened at the list's limit would be refused on every turn before it gets there.
#[test]
fn sonnet_4_5_has_its_makers_limit_on_a_direct_key_and_on_bedrock() {
    let listed = listed();
    for (provider, model) in [
        ("anthropic", "claude-sonnet-4.5"),
        ("anthropic", "claude-sonnet-4-5"),
        ("anthropic", "claude-sonnet-4-5-20250929"),
        ("anthropic", "claude-sonnet-4-5-latest"),
        ("anthropic", "us.anthropic.claude-sonnet-4-5-20250929-v1:0"),
        ("bedrock", "anthropic.claude-sonnet-4-5-20250929-v1:0"),
        ("bedrock", "us.anthropic.claude-sonnet-4-5"),
        ("bedrock", "us.anthropic.claude-sonnet-4-5-20250929-v1:0"),
        ("bedrock", "eu.anthropic.claude-sonnet-4-5-20250929-v1:0"),
        (
            "bedrock",
            "global.anthropic.claude-sonnet-4-5-20250929-v1:0",
        ),
    ] {
        let found = limit(&listed, provider, model);
        assert_eq!(found, Some(200_000), "{provider}/{model}");
    }
    let id = "anthropic/claude-sonnet-4.5";
    assert_eq!(limit(&listed, "openrouter", id), listed.get(id).copied());
    // Its neighbours keep the list's limit.
    for model in ["claude-sonnet-4-6", "claude-haiku-4-5", "claude-sonnet-5"] {
        assert_eq!(makers_limit("anthropic", model), None, "{model}");
    }
}

#[test]
fn every_listed_openai_model_is_found_with_and_without_a_date() {
    let listed = listed();
    for (id, tokens) in listed.iter().filter(|(id, _)| id.starts_with("openai/")) {
        let model = &id["openai/".len()..];
        assert_eq!(limit(&listed, "openai", model), Some(*tokens), "{model}");
        let dated = format!("{model}-2026-08-07");
        assert_eq!(limit(&listed, "openai", &dated), Some(*tokens), "{dated}");
    }
}

#[test]
fn an_older_claude_name_keeps_its_version_in_front() {
    for (model, id) in [
        ("claude-3-5-sonnet-20241022", "anthropic/claude-3.5-sonnet"),
        ("claude-3-haiku-20240307", "anthropic/claude-3-haiku"),
        ("claude-sonnet-4-20250514", "anthropic/claude-sonnet-4"),
    ] {
        assert!(candidates("anthropic", model).contains(&id.to_owned()));
    }
}

#[test]
fn a_model_the_list_does_not_know_is_never_given_another_models_limit() {
    let listed = listed();
    for (provider, model) in [
        ("anthropic", "claude-sonnet-9-9"),
        ("anthropic", "claude-sonnet-4-60"),
        ("openai", "gpt-6.1-sol-private"),
        ("openai", "é-2026-08-07"),
        ("openai", ""),
        ("bedrock", "amazon.nova-pro-v1:0"),
        ("vertex", "gemini-other"),
        ("openai-compatible", "openai/gpt-6.1-sol"),
    ] {
        assert_eq!(limit(&listed, provider, model), None, "{provider}/{model}");
    }
}

#[test]
fn the_offered_models_name_only_providers_the_agent_has() {
    let named: Value =
        serde_json::from_str(include_str!("../../../../../contracts/offered-models.json")).unwrap();
    for provider in named.as_object().unwrap().keys() {
        assert!(
            super::super::selection::compatible_provider(provider),
            "{provider}"
        );
    }
}

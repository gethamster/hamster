//! Deployment configuration shared by the root and declared specialists.
//! This module selects models; credential ownership remains with the runtime.
use std::sync::Arc;

use adam::{AgentDefinition, Export, Limit, Limits};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionProfile {
    Studio,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelProvider {
    Anthropic,
    OpenAi,
    ChatGpt,
    Tuara,
    Vertex,
}

pub const TUARA_BASE_URL: &str = "https://tuara.com/router/v1";
pub const TUARA_KEY_ENV: &str = "STUDIO_TUARA_API_KEY";
pub const TUARA_DEFAULT_MODEL: &str = "google/gemini-4-argon";
pub const VERTEX_MODEL: &str = "gemini-4-argon";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionConfig {
    pub profile: ExecutionProfile,
    pub provider: ModelProvider,
    pub model_id: String,
    pub context_window_tokens: u64,
    pub anthropic_local_endpoint: Option<String>,
}

impl ExecutionConfig {
    pub fn parse(profile: &str, provider: &str, model_id: Option<&str>) -> anyhow::Result<Self> {
        let profile = match profile {
            "studio" | "foundry" => ExecutionProfile::Studio,
            "local" => ExecutionProfile::Local,
            _ => anyhow::bail!("SYSTEM_AGENT_PROFILE must be studio or local"),
        };
        let (provider, default_model) = match provider {
            "anthropic" => (ModelProvider::Anthropic, "claude-sonnet-5"),
            "openai" => (ModelProvider::OpenAi, "gpt-6.1-sol"),
            "chatgpt" => (ModelProvider::ChatGpt, "gpt-6.1-sol"),
            "tuara" => (ModelProvider::Tuara, TUARA_DEFAULT_MODEL),
            "vertex" => (ModelProvider::Vertex, VERTEX_MODEL),
            _ => anyhow::bail!(
                "SYSTEM_AGENT_MODEL_PROVIDER must be anthropic, openai, chatgpt, tuara, or vertex"
            ),
        };
        let model_id = model_id.unwrap_or(default_model);
        anyhow::ensure!(
            provider != ModelProvider::Vertex || model_id == VERTEX_MODEL,
            "Vertex requires its qualified Gemini model"
        );
        anyhow::ensure!(
            valid_model_id(model_id, provider),
            "SYSTEM_AGENT_MODEL_ID must be an exact model identifier; only Tuara accepts provider/model"
        );
        Ok(Self {
            profile,
            provider,
            model_id: model_id.into(),
            context_window_tokens: 32_000,
            anthropic_local_endpoint: None,
        })
    }

    pub fn from_env() -> anyhow::Result<Self> {
        anyhow::ensure!(
            read_env("SYSTEM_AGENT_SANDBOX_BACKEND")?
                .as_deref()
                .is_none_or(|backend| matches!(backend, "docker" | "process" | "ax" | "openshell")),
            "SYSTEM_AGENT_SANDBOX_BACKEND must be docker, process, ax or openshell"
        );
        let profile = read_env("SYSTEM_AGENT_PROFILE")?.unwrap_or_else(|| "studio".into());
        let provider = read_env("SYSTEM_AGENT_MODEL_PROVIDER")?.unwrap_or_else(|| {
            if profile == "local" {
                "vertex".into()
            } else {
                "anthropic".into()
            }
        });
        let model = read_env("SYSTEM_AGENT_MODEL_ID")?;
        let config = Self::parse(&profile, &provider, model.as_deref())?;
        anyhow::ensure!(
            config.provider != ModelProvider::Vertex
                || config.profile == ExecutionProfile::Local
                || read_env("SYSTEM_AGENT_SANDBOX_BACKEND")?.as_deref() == Some("openshell")
                || (crate::minion::active()
                    && read_env("SYSTEM_AGENT_MODEL_BROKER_RELAY")?.as_deref() == Some("1")),
            "Vertex requires the OpenShell sandbox backend"
        );
        let window = read_env("SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS")?;
        let endpoint = read_env("SYSTEM_AGENT_ANTHROPIC_LOCAL_ENDPOINT")?;
        if let Some(endpoint) = &endpoint {
            let url = url::Url::parse(endpoint)?;
            anyhow::ensure!(
                config.profile == ExecutionProfile::Local
                    && config.provider == ModelProvider::Anthropic
                    && url.scheme() == "http"
                    && url.host_str() == Some("127.0.0.1")
                    && url.port().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "Local Anthropic transport requires an explicit loopback endpoint and local Anthropic profile"
            );
        }
        Ok(Self {
            context_window_tokens: context_window(window.as_deref())?,
            anthropic_local_endpoint: endpoint,
            ..config
        })
    }

    pub fn definition(&self, description: &str, specialist: bool) -> AgentDefinition {
        let model = match self.provider {
            ModelProvider::Anthropic => match &self.anthropic_local_endpoint {
                Some(endpoint) => adam::StaticModel::Instance(adam::ModelInstance {
                    provider: "anthropic".into(),
                    model_id: self.model_id.clone(),
                    base_url: Some(endpoint.clone()),
                    api_key_env: Some("SYSTEM_ANTHROPIC_TRANSPORT_TOKEN".into()),
                    api: None,
                    provider_options: None,
                }),
                None => adam::models::anthropic(&self.model_id),
            },
            ModelProvider::OpenAi => adam::models::openai(&self.model_id),
            ModelProvider::ChatGpt => adam::models::chatgpt(&self.model_id),
            ModelProvider::Vertex => adam::StaticModel::Instance(adam::ModelInstance {
                provider: "google.vertex.chat".into(),
                model_id: self.model_id.clone(),
                base_url: None,
                api_key_env: None,
                api: Some(adam::ModelApi::Gemini),
                provider_options: None,
            }),
            ModelProvider::Tuara => adam::StaticModel::Instance(adam::ModelInstance {
                provider: "openai".into(),
                model_id: self.model_id.clone(),
                base_url: Some(TUARA_BASE_URL.into()),
                api_key_env: Some(crate::integration_config::tuara_key_name().into()),
                api: Some(adam::ModelApi::ChatCompletions),
                provider_options: None,
            }),
        };
        AgentDefinition {
            description: Some(description.into()),
            // A conservative working budget also supports model IDs newer than
            // the pinned Adam catalog. Deployments may select a verified larger budget.
            model_context_window_tokens: Some(self.context_window_tokens),
            default_tools: Some(false),
            tool: Some(specialist),
            limits: Some(Limits {
                // Conversations remain available between visits; delegated work
                // keeps an absolute deadline in addition to its token budget.
                session_timeout_ms: Some(if specialist {
                    Limit::Value(86_400_000)
                } else {
                    Limit::Off(adam_protocol::False)
                }),
                max_input_tokens_per_session: Some(Limit::Value(1_000_000)),
                max_output_tokens_per_session: Some(Limit::Value(100_000)),
                ..Default::default()
            }),
            ..AgentDefinition::new(model)
        }
    }
}

fn valid_model_id(model: &str, provider: ModelProvider) -> bool {
    let segments: Vec<_> = model.split('/').collect();
    model.len() <= 128
        && segments.len()
            <= if provider == ModelProvider::Tuara {
                2
            } else {
                1
            }
        && segments.iter().all(|segment| {
            !segment.is_empty()
                && !matches!(*segment, "." | "..")
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        })
}

fn context_window(value: Option<&str>) -> anyhow::Result<u64> {
    let tokens = value
        .unwrap_or("32000")
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS must be an integer"))?;
    anyhow::ensure!(
        (4096..=2_000_000).contains(&tokens),
        "SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS must be between 4096 and 2000000"
    );
    Ok(tokens)
}

fn read_env(name: &str) -> anyhow::Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!("{name} must be valid Unicode"),
    }
}

pub fn definition(description: &str, specialist: bool) -> AgentDefinition {
    ExecutionConfig::from_env()
        .expect("Invalid System agent deployment configuration")
        .definition(description, specialist)
}

pub fn sandbox() -> Export {
    let definition = adam_sandbox::define_sandbox(adam_sandbox::DefineSandboxInput {
        backend: match read_env("SYSTEM_AGENT_SANDBOX_BACKEND")
            .expect("Valid sandbox backend configuration")
            .as_deref()
        {
            Some("openshell") => Some(adam::SandboxBackendSource::Factory(Arc::new(|| {
                Arc::new(crate::openshell::OpenShellBackend)
            }))),
            Some("ax") => Some(adam::SandboxBackendSource::Factory(Arc::new(|| {
                Arc::new(crate::ax::AxBackend)
            }))),
            Some(backend @ ("docker" | "process")) => Some(adam::SandboxBackendSource::Value(
                adam_sandbox::find_backend(backend)
                    .expect("Configured SDK sandbox backend must be linked"),
            )),
            None => None,
            Some(_) => {
                panic!("SYSTEM_AGENT_SANDBOX_BACKEND must be docker, process, ax or openshell")
            }
        },
        description: Some(
            "Isolated skill resources; System actions use authorized Studio tools.".into(),
        ),
        on_session: Some(Arc::new(|ctx: adam::SandboxSessionContext| {
            Box::pin(async move {
                let options = if std::env::var("SYSTEM_AGENT_SANDBOX_BACKEND").as_deref()
                    == Ok("openshell")
                {
                    crate::openshell::session_options(&ctx)?
                } else {
                    serde_json::json!({"networkPolicy": "deny-all"})
                };
                (ctx.use_session)(Some(options)).await?;
                Ok(())
            })
        })),
        ..Default::default()
    })
    .expect("Static System sandbox definition is valid");
    Export::Sandbox(Arc::new(definition))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_foundry_profile_retains_the_same_execution() {
        let canonical = ExecutionConfig::parse("studio", "tuara", None).unwrap();
        let legacy = ExecutionConfig::parse("foundry", "tuara", None).unwrap();
        assert_eq!(canonical.profile, legacy.profile);
        assert_eq!(canonical.provider, legacy.provider);
        assert_eq!(canonical.model_id, legacy.model_id);
    }

    #[test]
    #[ignore = "requires isolated synthetic legacy Tuara environment"]
    fn legacy_tuara_environment_resolves_the_configured_model() {
        assert!(std::env::var_os("STUDIO_TUARA_API_KEY").is_none());
        assert_eq!(
            std::env::var("FOUNDRY_TUARA_API_KEY").unwrap(),
            "synthetic-legacy-tuara-key"
        );
        let config = ExecutionConfig::parse("foundry", "tuara", None).unwrap();
        let adam::AgentModel::Static(adam::StaticModel::Instance(instance)) =
            config.definition("supervisor", false).model
        else {
            panic!("Tuara requires an explicit model instance");
        };
        assert_eq!(
            instance.api_key_env.as_deref(),
            Some("FOUNDRY_TUARA_API_KEY")
        );
        assert_eq!(
            crate::integration_config::var(TUARA_KEY_ENV).unwrap(),
            "synthetic-legacy-tuara-key"
        );
        let resolver = adam::model::resolve::DefaultModelResolver::from_env();
        assert!(resolver.resolve_instance(&instance).is_ok());
    }

    #[test]
    fn vertex_uses_the_native_pinned_google_model_without_a_key_environment() {
        let config = ExecutionConfig::parse("studio", "vertex", None).unwrap();
        assert_eq!(config.provider, ModelProvider::Vertex);
        assert_eq!(config.model_id, "gemini-4-argon");
        let adam::AgentModel::Static(adam::StaticModel::Instance(instance)) =
            config.definition("supervisor", false).model
        else {
            panic!("Vertex requires an explicit native provider instance");
        };
        assert_eq!(instance.provider, "google.vertex.chat");
        assert_eq!(instance.api, Some(adam::ModelApi::Gemini));
        assert_eq!(instance.api_key_env, None);
        assert_eq!(instance.base_url, None);
        assert!(ExecutionConfig::parse("local", "vertex", None).is_ok());
        for model in [
            "google/gemini-4-argon",
            "gemini-4-argon?key=private",
            "gemini-other",
        ] {
            assert!(ExecutionConfig::parse("studio", "vertex", Some(model)).is_err());
        }
    }

    #[test]
    fn tuara_routes_the_exact_google_model_over_chat_with_an_owning_key() {
        let config = ExecutionConfig::parse("studio", "tuara", None).unwrap();
        assert_eq!(config.model_id, "google/gemini-4-argon");
        let adam::AgentModel::Static(adam::StaticModel::Instance(instance)) =
            config.definition("supervisor", false).model
        else {
            panic!("Tuara must use an explicit native provider instance");
        };
        assert_eq!(instance.provider, "openai");
        assert_eq!(instance.model_id, "google/gemini-4-argon");
        assert_eq!(
            instance.base_url.as_deref(),
            Some("https://tuara.com/router/v1")
        );
        assert_eq!(instance.api, Some(adam::ModelApi::ChatCompletions));
        assert_eq!(
            instance.api_key_env.as_deref(),
            Some(crate::integration_config::tuara_key_name())
        );
        let resolver =
            adam::model::resolve::DefaultModelResolver::new(adam::model::resolve::EnvCredentials {
                openai_api_key: Some("unrelated-openai-key".into()),
                ..Default::default()
            });
        assert!(
            resolver.resolve_instance(&instance).is_err(),
            "Never borrow another provider's key"
        );
        let resolver =
            adam::model::resolve::DefaultModelResolver::new(adam::model::resolve::EnvCredentials {
                extra: [(
                    crate::integration_config::tuara_key_name().into(),
                    "synthetic-tuara-key".into(),
                )]
                .into(),
                ..Default::default()
            });
        let model = resolver.resolve_instance(&instance).unwrap();
        assert_eq!(model.provider(), "openai.chat");
        assert_eq!(model.model_id(), "google/gemini-4-argon");
        assert!(
            !model.supports_strict_token_budget(),
            "Unknown gateway counting must remain unqualified"
        );
    }

    #[test]
    fn tuara_qualified_models_do_not_relax_other_provider_identifiers() {
        for id in [
            "google/gemini-4-argon",
            "anthropic/claude-sonnet-5",
            "ticker-1",
        ] {
            assert_eq!(
                ExecutionConfig::parse("local", "tuara", Some(id))
                    .unwrap()
                    .model_id,
                id
            );
        }
        for id in [
            "/model",
            "provider/",
            "provider//model",
            "../model",
            "provider/../model",
            "https://host/model",
            "model?key=secret",
            "model\nsecret",
        ] {
            assert!(
                ExecutionConfig::parse("studio", "tuara", Some(id)).is_err(),
                "{id:?}"
            );
        }
        assert!(ExecutionConfig::parse("studio", "openai", Some("google/gemini-4-argon")).is_err());
    }

    #[test]
    fn conversations_have_no_expiry_and_specialists_keep_bounded_lifetimes() {
        for profile in ["studio", "local"] {
            let config = ExecutionConfig::parse(profile, "chatgpt", None).unwrap();
            for (specialist, timeout) in [
                (false, serde_json::json!(false)),
                (true, serde_json::json!(86_400_000)),
            ] {
                let definition = config.definition("agent", specialist);
                assert!(definition.validate().is_ok());
                let limits = definition.limits.unwrap();
                assert_eq!(
                    serde_json::to_value(limits.session_timeout_ms).unwrap(),
                    timeout
                );
                assert_eq!(
                    limits.max_input_tokens_per_session,
                    Some(Limit::Value(1_000_000))
                );
                assert_eq!(
                    limits.max_output_tokens_per_session,
                    Some(Limit::Value(100_000))
                );
            }
        }
    }

    #[test]
    fn context_budget_is_explicit_and_bounded() {
        assert_eq!(context_window(None).unwrap(), 32_000);
        assert_eq!(context_window(Some("128000")).unwrap(), 128_000);
        for invalid in ["0", "4095", "2000001", "-1", "unknown"] {
            assert!(context_window(Some(invalid)).is_err());
        }
        let config = ExecutionConfig::parse("local", "openai", None).unwrap();
        assert_eq!(
            config.definition("root", false).model_context_window_tokens,
            Some(32_000)
        );
    }

    #[test]
    fn rejects_ambiguous_deployment_and_model_configuration() {
        assert!(ExecutionConfig::parse("production", "anthropic", None).is_err());
        assert!(ExecutionConfig::parse("local", "unknown", None).is_err());
        for invalid in ["", "openai/gpt-6.1-sol", " model", "model\nsecret"] {
            assert!(ExecutionConfig::parse("studio", "openai", Some(invalid)).is_err());
        }
    }

    #[test]
    fn all_profiles_remove_ambient_tools_and_only_expose_declared_specialists() {
        for profile in ["studio", "local"] {
            for provider in ["anthropic", "openai", "chatgpt", "tuara"] {
                let config = ExecutionConfig::parse(profile, provider, None).unwrap();
                let root = config.definition("root", false);
                assert_eq!(root.default_tools, Some(false));
                assert_eq!(root.tool, Some(false));
                assert!(root.validate().is_ok());
                let child = config.definition("specialist", true);
                assert_eq!(child.default_tools, Some(false));
                assert_eq!(child.tool, Some(true));
            }
        }
    }
}

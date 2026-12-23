//! Deployment configuration of the two agents: Chief and a thread's delivery agent.
//! This module selects models; credential ownership remains with the runtime.
use std::sync::Arc;

use adam::{
    AgentDefinition, Export, Limit, Limits, ModelOptions, PromptCacheTtl, SessionUsageLimit,
};
use anyhow::Context as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionProfile {
    Studio,
    Local,
}

/// The enum, [`ModelProvider::ALL`] and the names come from one list, so a provider cannot be
/// missing from the checks that run over `ALL`.
macro_rules! model_providers {
    ($($variant:ident = $name:literal),+ $(,)?) => {
        /// The installation's model provider.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum ModelProvider {
            $($variant),+
        }

        impl ModelProvider {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The provider name Studio and the packaged environment use.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }
        }
    };
}

model_providers! {
    Anthropic = "anthropic",
    OpenAi = "openai",
    ChatGpt = "chatgpt",
    OpenRouter = "openrouter",
    Tuara = "tuara",
    Vertex = "vertex",
    Bedrock = "bedrock",
}

impl ModelProvider {
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|provider| provider.name() == name)
    }

    fn default_model(self) -> &'static str {
        match self {
            Self::Anthropic => "claude-sonnet-5",
            Self::OpenAi | Self::ChatGpt => "gpt-6.1-sol",
            Self::OpenRouter => OPENROUTER_DEFAULT_MODEL,
            Self::Tuara => TUARA_DEFAULT_MODEL,
            Self::Vertex => VERTEX_MODEL,
            Self::Bedrock => "us.anthropic.claude-sonnet-5-5",
        }
    }
}

pub const OPENROUTER_KEY_ENV: &str = "OPENROUTER_API_KEY";
pub const OPENROUTER_DEFAULT_MODEL: &str = "openai/gpt-oss-120b";
pub const TUARA_KEY_ENV: &str = "TUARA_API_KEY";
pub const TUARA_DEFAULT_MODEL: &str = "google/gemini-4-argon";
pub const VERTEX_MODEL: &str = "gemini-4-hydrogen";
pub const VERTEX_MODELS: [&str; 3] = [VERTEX_MODEL, "gemini-4-carbon", "gemini-4-argon"];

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
            "studio" => ExecutionProfile::Studio,
            "local" => ExecutionProfile::Local,
            _ => anyhow::bail!("SYSTEM_AGENT_PROFILE must be studio or local"),
        };
        let provider = ModelProvider::named(provider).context(
            "SYSTEM_AGENT_MODEL_PROVIDER must be anthropic, openai, chatgpt, openrouter, tuara, vertex, or bedrock",
        )?;
        let model_id = model_id.unwrap_or(provider.default_model());
        anyhow::ensure!(
            provider != ModelProvider::Vertex || VERTEX_MODELS.contains(&model_id),
            "Choose Gemini 4 Hydrogen, Carbon, or Argon for Vertex."
        );
        anyhow::ensure!(
            valid_model_id(model_id, provider),
            "SYSTEM_AGENT_MODEL_ID must be an exact model identifier; only OpenRouter and Tuara accept provider/model"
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
                    && (read_env("SYSTEM_AGENT_MODEL_BROKER_RELAY")?.as_deref() == Some("1")
                        || read_env("GOOGLE_VERTEX_AI_TOKEN")?.is_some())),
            "Vertex requires the OpenShell sandbox backend"
        );
        // Compilation reads this same profile to produce model descriptors without
        // runtime credentials. main validates the Bedrock transport through
        // model_access::install_from_env before starting any runtime.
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

    pub fn definition(&self, description: &str) -> AgentDefinition {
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
            ModelProvider::Bedrock => adam::StaticModel::Instance(adam::ModelInstance {
                provider: "anthropic".into(),
                model_id: self.model_id.clone(),
                base_url: None,
                api_key_env: None,
                api: Some(adam::ModelApi::Messages),
                provider_options: None,
            }),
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
            ModelProvider::OpenRouter | ModelProvider::Tuara => {
                let (provider, key) = if self.provider == ModelProvider::OpenRouter {
                    ("openrouter", OPENROUTER_KEY_ENV)
                } else {
                    ("tuara", TUARA_KEY_ENV)
                };
                adam::StaticModel::Instance(adam::ModelInstance {
                    provider: provider.into(),
                    model_id: self.model_id.clone(),
                    base_url: None,
                    // OpenShell supplies a placeholder for this exact credential.
                    // Explicit selection prevents a saved login or another key fallback.
                    api_key_env: Some(key.into()),
                    api: Some(adam::ModelApi::ChatCompletions),
                    provider_options: None,
                })
            }
        };
        AgentDefinition {
            description: Some(description.into()),
            // A conservative working budget also supports model IDs newer than
            // the pinned Adam catalog. Deployments may select a verified larger budget.
            model_context_window_tokens: Some(self.context_window_tokens),
            default_tools: Some(false),
            // Neither agent is another agent's tool: System has no child agents.
            tool: Some(false),
            limits: Some(Limits {
                // Conversations remain available between visits; delegated work
                // keeps an absolute deadline in addition to its token budget.
                session_timeout_ms: Some(Limit::Off(adam_protocol::False)),
                session_usage: Some(session_usage_limit(1_000_000, 100_000)),
            }),
            ..AgentDefinition::new(model)
        }
    }
}

fn valid_model_id(model: &str, provider: ModelProvider) -> bool {
    let segments: Vec<_> = model.split('/').collect();
    let router = matches!(provider, ModelProvider::OpenRouter | ModelProvider::Tuara);
    model.len() <= if router { 256 } else { 128 }
        && segments.len() <= if router { 2 } else { 1 }
        && segments.iter().all(|segment| {
            !segment.is_empty()
                && !matches!(*segment, "." | "..")
                && segment.bytes().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, b'-' | b'_' | b'.')
                        || router && c == b':'
                })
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

/// The per-session token budget of an agent that works in a tool loop: Chief and the delivery
/// agent. Adam's per-session gate adds up the input of every model call, cached or not, and a
/// loop sends its whole context again on each call, so a session spends its context size
/// times its calls. The 1M window of [`ExecutionConfig::definition`] was
/// spent by a 75k-token Chief ask in 17 calls and four minutes, before it had delegated
/// anything. Ten of those windows keep the gate for sessions that are defective, not busy.
/// A delivery runs unattended and Studio does not answer its gate, so it stops there; Chief
/// parks for the member's approval.
const LOOP_MAX_INPUT_TOKENS_PER_SESSION: u64 = 10_000_000;
const LOOP_MAX_OUTPUT_TOKENS_PER_SESSION: u64 = 1_000_000;

/// The delivery agent: [`ExecutionConfig::definition`] with a tool loop's session budget.
pub fn delivery_definition(description: &str) -> AgentDefinition {
    let config =
        ExecutionConfig::from_env().expect("Invalid System agent deployment configuration");
    with_loop_limits(crate::model_selection::definition(
        config,
        description,
        None,
    ))
}

/// How long a Chief conversation's harness session may stay parked after its latest settled
/// turn. Studio keeps the transcript and continues a later message in a new session, so an idle
/// session only holds sandbox storage: every model step journals the whole session history.
/// Without a deadline a parked session never reaches a terminal state, so its retention never
/// starts (team workspace sandbox f5393977 held 758 parked sessions in a 6.2 GB store).
pub const CHIEF_IDLE_SESSION_TIMEOUT_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

fn with_idle_session_timeout(mut definition: AgentDefinition) -> AgentDefinition {
    definition.limits.get_or_insert_default().session_timeout_ms =
        Some(Limit::Value(CHIEF_IDLE_SESSION_TIMEOUT_MS));
    definition
}

fn with_loop_limits(mut definition: AgentDefinition) -> AgentDefinition {
    let limits = definition.limits.get_or_insert_default();
    limits.session_usage = Some(session_usage_limit(
        LOOP_MAX_INPUT_TOKENS_PER_SESSION,
        LOOP_MAX_OUTPUT_TOKENS_PER_SESSION,
    ));
    definition
}

fn session_usage_limit(input_tokens: u64, output_tokens: u64) -> SessionUsageLimit {
    SessionUsageLimit::new(move |usage| {
        Ok(
            usage.window.input_tokens >= input_tokens
                || usage.window.output_tokens >= output_tokens,
        )
    })
}

/// Chief's turns are a person's messages, usually minutes apart: past the provider's default
/// five-minute prompt cache, so each turn would otherwise rewrite the whole prefix from cold.
pub fn chief_model_options() -> ModelOptions {
    ModelOptions {
        prompt_cache_ttl: Some(PromptCacheTtl::OneHour),
        ..Default::default()
    }
}

/// The conversation agent: [`ExecutionConfig::definition`] with a one-hour prompt cache and a
/// tool loop's session budget.
pub fn chief_definition(description: &str) -> AgentDefinition {
    let config =
        ExecutionConfig::from_env().expect("Invalid System agent deployment configuration");
    with_idle_session_timeout(with_loop_limits(crate::model_selection::definition(
        config,
        description,
        Some(chief_model_options()),
    )))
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
            // Chief's team workspace runs every conversation in one sandbox: each
            // conversation's commands stay in its own directory.
            Some("process")
                if crate::minion::binding()
                    .expect("Valid sandbox binding")
                    .is_some_and(|binding| binding.kind == "workspace") =>
            {
                Some(adam::SandboxBackendSource::Factory(Arc::new(|| {
                    Arc::new(
                        crate::conversation_sandbox::ConfinedProcessBackend::new()
                            .expect("The confined process sandbox backend is available"),
                    )
                })))
            }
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

    /// Studio checks that every model in this file has a context limit.
    #[test]
    fn every_default_model_is_in_the_list_of_offered_models() {
        let offered: std::collections::BTreeMap<String, Vec<String>> =
            serde_json::from_str(include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../contracts/offered-models.json"
            )))
            .unwrap();
        let defaults = ModelProvider::ALL
            .iter()
            .map(|provider| (provider.name(), provider.default_model()));
        let vertex = VERTEX_MODELS.map(|model| (ModelProvider::Vertex.name(), model));
        for (provider, model) in defaults.chain(vertex) {
            assert!(
                offered[provider].iter().any(|offered| offered == model),
                "add {provider}/{model} to contracts/offered-models.json"
            );
        }
    }

    #[test]
    fn bedrock_definitions_compile_without_runtime_credentials() {
        const CHILD: &str = "SYSTEM_TEST_BEDROCK_COMPILE";
        if std::env::var_os(CHILD).is_some() {
            let config = ExecutionConfig::from_env().unwrap();
            assert_eq!(config.model_id, "us.anthropic.claude-sonnet-4-6");
            let _ = chief_definition("Chief");
            let _ = delivery_definition("Delivery");
            assert!(crate::model_access::install_from_env().is_err());
            return;
        }
        for (profile, backend) in [("studio", "openshell"), ("local", "process")] {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "execution::tests::bedrock_definitions_compile_without_runtime_credentials",
                    "--nocapture",
                ])
                .env_clear()
                .env(CHILD, "1")
                .env("SYSTEM_AGENT_PROFILE", profile)
                .env("SYSTEM_AGENT_SANDBOX_BACKEND", backend)
                .env("SYSTEM_AGENT_MODEL_PROVIDER", "bedrock")
                .env("SYSTEM_AGENT_MODEL_ID", "us.anthropic.claude-sonnet-4-6")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }

    #[test]
    fn bedrock_keeps_its_model_identity_without_a_guest_credential() {
        let config = ExecutionConfig::parse("studio", "bedrock", None).unwrap();
        assert_eq!(config.provider, ModelProvider::Bedrock);
        assert_eq!(config.model_id, "us.anthropic.claude-sonnet-5-5");
        let adam::AgentModel::Static(adam::StaticModel::Instance(instance)) =
            config.definition("supervisor").model
        else {
            panic!("explicit descriptor required")
        };
        assert_eq!(instance.provider, "anthropic");
        assert_eq!(instance.api, Some(adam::ModelApi::Messages));
        assert!(instance.api_key_env.is_none());
        assert!(instance.base_url.is_none());
    }

    #[test]
    fn vertex_uses_the_native_google_model_without_a_key_environment() {
        let config = ExecutionConfig::parse("studio", "vertex", None).unwrap();
        assert_eq!(config.provider, ModelProvider::Vertex);
        assert_eq!(config.model_id, "gemini-4-hydrogen");
        let adam::AgentModel::Static(adam::StaticModel::Instance(instance)) =
            config.definition("supervisor").model
        else {
            panic!("Vertex requires an explicit native provider instance");
        };
        assert_eq!(instance.provider, "google.vertex.chat");
        assert_eq!(instance.api, Some(adam::ModelApi::Gemini));
        assert_eq!(instance.api_key_env, None);
        assert_eq!(instance.base_url, None);
        assert!(ExecutionConfig::parse("local", "vertex", None).is_ok());
        for model in VERTEX_MODELS {
            let selected = ExecutionConfig::parse("studio", "vertex", Some(model)).unwrap();
            assert_eq!(selected.model_id, model);
        }
        for model in [
            "google/gemini-4-argon",
            "gemini-4-argon?key=private",
            "gemini-other",
        ] {
            assert!(ExecutionConfig::parse("studio", "vertex", Some(model)).is_err());
        }
    }

    #[test]
    fn routers_preserve_provider_identity_and_use_only_their_attached_key() {
        for (provider, model_id, key) in [
            ("tuara", TUARA_DEFAULT_MODEL, TUARA_KEY_ENV),
            ("openrouter", OPENROUTER_DEFAULT_MODEL, OPENROUTER_KEY_ENV),
        ] {
            let config = ExecutionConfig::parse("studio", provider, None).unwrap();
            assert_eq!(config.model_id, model_id);
            let adam::AgentModel::Static(adam::StaticModel::Instance(instance)) =
                config.definition("supervisor").model
            else {
                panic!("Router must use an explicit native provider instance");
            };
            assert_eq!(instance.provider, provider);
            assert_eq!(instance.model_id, model_id);
            assert_eq!(instance.base_url, None);
            assert_eq!(instance.api, Some(adam::ModelApi::ChatCompletions));
            assert_eq!(instance.api_key_env.as_deref(), Some(key));
            let resolver = adam::model::resolve::DefaultModelResolver::new(
                adam::model::resolve::EnvCredentials {
                    openai_api_key: Some("unrelated-openai-key".into()),
                    ..Default::default()
                },
            );
            assert!(
                resolver.resolve_instance(&instance).is_err(),
                "Never borrow another provider's key"
            );
            let resolver = adam::model::resolve::DefaultModelResolver::new(
                adam::model::resolve::EnvCredentials {
                    extra: [(key.into(), "synthetic-gateway-placeholder".into())].into(),
                    ..Default::default()
                },
            );
            let model = resolver.resolve_instance(&instance).unwrap();
            assert_eq!(model.provider(), format!("{provider}.chat"));
            assert_eq!(model.model_id(), model_id);
            assert!(
                !model.supports_strict_token_budget(),
                "Unknown gateway counting must remain unqualified"
            );
        }
    }

    #[test]
    fn router_qualified_models_do_not_relax_other_provider_identifiers() {
        for id in [
            "google/gemini-4-argon",
            "anthropic/claude-sonnet-5",
            "ticker-1",
        ] {
            for provider in ["openrouter", "tuara"] {
                assert_eq!(
                    ExecutionConfig::parse("local", provider, Some(id))
                        .unwrap()
                        .model_id,
                    id
                );
            }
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
            for provider in ["openrouter", "tuara"] {
                assert!(
                    ExecutionConfig::parse("studio", provider, Some(id)).is_err(),
                    "{provider}: {id:?}"
                );
            }
        }
        assert!(ExecutionConfig::parse("studio", "openai", Some("google/gemini-4-argon")).is_err());
    }

    #[test]
    fn conversations_have_no_expiry() {
        for profile in ["studio", "local"] {
            let config = ExecutionConfig::parse(profile, "chatgpt", None).unwrap();
            let definition = config.definition("agent");
            assert!(definition.validate().is_ok());
            let limits = definition.limits.unwrap();
            assert_eq!(
                serde_json::to_value(limits.session_timeout_ms).unwrap(),
                serde_json::json!(false)
            );
            assert_usage_budget(&limits, 1_000_000, 100_000);
        }
    }

    #[test]
    fn chief_and_the_delivery_agent_carry_a_tool_loops_session_budget() {
        let config = ExecutionConfig::parse("studio", "chatgpt", None).unwrap();
        let chief = with_loop_limits(crate::model_selection::definition(
            config.clone(),
            "chief",
            Some(chief_model_options()),
        ));
        let delivery =
            with_loop_limits(crate::model_selection::definition(config, "delivery", None));
        assert!(delivery.validate().is_ok() && chief.validate().is_ok());
        assert_usage_budget(chief.limits.as_ref().unwrap(), 10_000_000, 1_000_000);
        let limits = delivery.limits.unwrap();
        assert_usage_budget(&limits, 10_000_000, 1_000_000);
        assert_eq!(
            serde_json::to_value(limits.session_timeout_ms).unwrap(),
            serde_json::json!(false)
        );
    }

    fn assert_usage_budget(limits: &Limits, input_tokens: u64, output_tokens: u64) {
        let Some(SessionUsageLimit::Predicate(policy)) = &limits.session_usage else {
            panic!("the agent must retain its token budget");
        };
        for (input, output, reached) in [
            (input_tokens - 1, output_tokens - 1, false),
            (input_tokens, 0, true),
            (0, output_tokens, true),
            (0, 0, false),
        ] {
            assert_eq!(
                policy(adam::SessionUsage {
                    total: adam_protocol::TokenUsage {
                        input_tokens: input_tokens * 2,
                        output_tokens: output_tokens * 2,
                        ..Default::default()
                    },
                    window: adam_protocol::TokenUsage {
                        input_tokens: input,
                        output_tokens: output,
                        cache_read_tokens: input,
                        ..Default::default()
                    },
                })
                .unwrap(),
                reached,
                "budget must count all window input and reset after approved continuation"
            );
        }
    }

    #[test]
    fn chief_sessions_end_after_a_week_idle_and_delivery_sessions_do_not_expire() {
        let config = ExecutionConfig::parse("studio", "chatgpt", None).unwrap();
        let chief =
            with_idle_session_timeout(with_loop_limits(crate::model_selection::definition(
                config.clone(),
                "chief",
                Some(chief_model_options()),
            )));
        assert!(chief.validate().is_ok());
        assert_eq!(
            chief.limits.unwrap().session_timeout_ms,
            Some(Limit::Value(CHIEF_IDLE_SESSION_TIMEOUT_MS))
        );
        let delivery =
            with_loop_limits(crate::model_selection::definition(config, "delivery", None));
        assert_eq!(
            serde_json::to_value(delivery.limits.unwrap().session_timeout_ms).unwrap(),
            serde_json::json!(false)
        );
    }

    #[test]
    fn only_chief_asks_for_a_one_hour_prompt_cache() {
        let config = ExecutionConfig::parse("local", "anthropic", None).unwrap();
        let ttl = |definition: AgentDefinition| {
            definition
                .model_options
                .and_then(|options| options.prompt_cache_ttl)
        };
        assert_eq!(ttl(config.definition("minion")), None);
        let chief =
            crate::model_selection::definition(config, "chief", Some(chief_model_options()));
        assert!(chief.validate().is_ok());
        assert_eq!(
            chief_model_options().prompt_cache_ttl,
            Some(PromptCacheTtl::OneHour)
        );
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
            config.definition("root").model_context_window_tokens,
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
    fn all_profiles_remove_ambient_tools_and_expose_no_agent_as_a_tool() {
        for profile in ["studio", "local"] {
            for provider in ["anthropic", "openai", "chatgpt", "openrouter", "tuara"] {
                let config = ExecutionConfig::parse(profile, provider, None).unwrap();
                let root = config.definition("root");
                assert_eq!(root.default_tools, Some(false));
                assert_eq!(root.tool, Some(false));
                assert!(root.validate().is_ok());
            }
        }
    }
}

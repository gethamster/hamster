//! Deployment configuration shared by the root and declared specialists.
//! This module selects models; credential ownership remains with the runtime.
use std::sync::Arc;

use adam::{AgentDefinition, Export, Limit, Limits};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionProfile {
    Foundry,
    Local,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelProvider {
    Anthropic,
    OpenAi,
    ChatGpt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionConfig {
    pub profile: ExecutionProfile,
    pub provider: ModelProvider,
    pub model_id: String,
    pub context_window_tokens: u64,
}

impl ExecutionConfig {
    pub fn parse(profile: &str, provider: &str, model_id: Option<&str>) -> anyhow::Result<Self> {
        let profile = match profile {
            "foundry" => ExecutionProfile::Foundry,
            "local" => ExecutionProfile::Local,
            _ => anyhow::bail!("SYSTEM_AGENT_PROFILE must be foundry or local"),
        };
        let (provider, default_model) = match provider {
            "anthropic" => (ModelProvider::Anthropic, "claude-sonnet-5"),
            "openai" => (ModelProvider::OpenAi, "gpt-6.1-sol"),
            "chatgpt" => (ModelProvider::ChatGpt, "gpt-6.1-sol"),
            _ => anyhow::bail!("SYSTEM_AGENT_MODEL_PROVIDER must be anthropic, openai, or chatgpt"),
        };
        let model_id = model_id.unwrap_or(default_model);
        anyhow::ensure!(
            !model_id.is_empty()
                && model_id.len() <= 128
                && model_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')),
            "SYSTEM_AGENT_MODEL_ID must be a bare model identifier"
        );
        Ok(Self {
            profile,
            provider,
            model_id: model_id.into(),
            context_window_tokens: 32_000,
        })
    }

    pub fn from_env() -> anyhow::Result<Self> {
        anyhow::ensure!(
            read_env("SYSTEM_AGENT_SANDBOX_BACKEND")?
                .as_deref()
                .is_none_or(|backend| matches!(backend, "docker" | "process" | "ax")),
            "SYSTEM_AGENT_SANDBOX_BACKEND must be docker, process or ax"
        );
        let profile = read_env("SYSTEM_AGENT_PROFILE")?.unwrap_or_else(|| "foundry".into());
        let provider =
            read_env("SYSTEM_AGENT_MODEL_PROVIDER")?.unwrap_or_else(|| "anthropic".into());
        let model = read_env("SYSTEM_AGENT_MODEL_ID")?;
        let config = Self::parse(&profile, &provider, model.as_deref())?;
        let window = read_env("SYSTEM_AGENT_CONTEXT_WINDOW_TOKENS")?;
        Ok(Self {
            context_window_tokens: context_window(window.as_deref())?,
            ..config
        })
    }

    pub fn definition(&self, description: &str, specialist: bool) -> AgentDefinition {
        let model = match self.provider {
            ModelProvider::Anthropic => adam::models::anthropic(&self.model_id),
            ModelProvider::OpenAi => adam::models::openai(&self.model_id),
            ModelProvider::ChatGpt => adam::models::chatgpt(&self.model_id),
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
            Some("ax") => Some(adam::SandboxBackendSource::Factory(Arc::new(|| {
                Arc::new(crate::ax::AxBackend)
            }))),
            Some(backend @ ("docker" | "process")) => Some(adam::SandboxBackendSource::Value(
                adam_sandbox::find_backend(backend)
                    .expect("Configured SDK sandbox backend must be linked"),
            )),
            None => None,
            Some(_) => panic!("SYSTEM_AGENT_SANDBOX_BACKEND must be docker, process or ax"),
        },
        description: Some(
            "Isolated skill resources; System actions use authorized Foundry tools.".into(),
        ),
        on_session: Some(Arc::new(|ctx: adam::SandboxSessionContext| {
            Box::pin(async move {
                (ctx.use_session)(Some(serde_json::json!({"networkPolicy": "deny-all"}))).await?;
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
    fn conversations_have_no_expiry_and_specialists_keep_bounded_lifetimes() {
        for profile in ["foundry", "local"] {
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
            assert!(ExecutionConfig::parse("foundry", "openai", Some(invalid)).is_err());
        }
    }

    #[test]
    fn all_profiles_remove_ambient_tools_and_only_expose_declared_specialists() {
        for profile in ["foundry", "local"] {
            for provider in ["anthropic", "openai", "chatgpt"] {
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

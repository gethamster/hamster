//! Bind reviewed host workload federation to Adam's per-request auth source.
use adam::model::model_auth::protocol::{CredentialKind, DevelopmentModelCredential};
use adam::model::model_auth::transport::ModelCredentialSource;
use adam::model::{ModelError, ModelResult};
use adam::{BoxFuture, CancelToken};
use std::{collections::BTreeMap, sync::Arc};
use system_model_federation::{Config, Federation, GoogleMetadata, Provider};

struct Source(Arc<Federation>);
impl ModelCredentialSource for Source {
    fn resolve<'a>(
        &'a self,
        rejected: Option<&'a str>,
        abort: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, ModelResult<DevelopmentModelCredential>> {
        Box::pin(async move {
            if abort.is_some_and(CancelToken::is_cancelled) {
                return Err(ModelError::Aborted);
            }
            let cancellation = tokio_util::sync::CancellationToken::new();
            let response = match abort {
                Some(abort) => tokio::select! {
                    biased;
                    _=abort.cancelled()=>return Err(ModelError::Aborted),
                    response=self.0.resolve(rejected,&cancellation)=>response,
                },
                None => self.0.resolve(rejected, &cancellation).await,
            }
            .map_err(|_| ModelError::config("Workload model credential unavailable."))?;
            Ok(DevelopmentModelCredential::new(
                CredentialKind::Oidc,
                response.bearer(),
            ))
        })
    }
    fn retry_unauthorized(&self, _: &DevelopmentModelCredential) -> bool {
        true
    }
}

/// Missing configuration preserves standalone provider authentication. Present but invalid fails closed.
#[allow(clippy::disallowed_methods)] // Startup before Adam creates request-processing threads.
pub fn install() -> Result<(), String> {
    let raw = match std::env::var("SYSTEM_AGENT_MODEL_FEDERATION_JSON") {
        Ok(raw) => raw,
        Err(std::env::VarError::NotPresent) => return Ok(()),
        Err(_) => return Err("Invalid model federation configuration.".into()),
    };
    if std::env::var("EVE_DEV").as_deref() == Ok("1")
        || std::env::var("EVE_MOCK_AUTHORED_MODELS").as_deref() == Ok("1")
    {
        return Err("Model federation requires the deployed runtime.".into());
    }
    let tenant = std::env::var("SYSTEM_AGENT_OPENSHELL_WORKSPACE")
        .map_err(|_| "Model federation requires the trusted runtime tenant.".to_owned())?;
    let selected = crate::execution::ExecutionConfig::from_env()
        .map_err(|_| "Invalid execution configuration.".to_owned())?;
    let configs = parse(&raw, &tenant)?;
    let selected = match selected.provider {
        crate::execution::ModelProvider::OpenAi => "openai",
        crate::execution::ModelProvider::Anthropic => "anthropic",
        _ => return Err("Model federation requires an API model provider.".into()),
    };
    if !configs.contains_key(selected) {
        return Err("The selected model has no assigned federation connection.".into());
    }
    let source = Arc::new(
        GoogleMetadata::new().map_err(|_| "Model identity source unavailable.".to_owned())?,
    );
    let mut sources: BTreeMap<String, Arc<dyn ModelCredentialSource>> = BTreeMap::new();
    for (name, config) in configs {
        let federation = Federation::new(config, &tenant, source.clone())
            .map_err(|_| "Invalid model federation connection.".to_owned())?;
        sources.insert(name, Arc::new(Source(Arc::new(federation))));
    }
    adam::model::model_auth::host_source::install_host_credential_factory(Some(Arc::new(
        move |name| sources.get(name).cloned(),
    )));
    Ok(())
}
fn parse(raw: &str, tenant: &str) -> Result<BTreeMap<String, Config>, String> {
    let invalid = || "Invalid model federation connection.".to_owned();
    if raw.len() > 32_768 {
        return Err(invalid());
    }
    let configs: Vec<Config> = serde_json::from_str(raw).map_err(|_| invalid())?;
    if configs.is_empty() || configs.len() > 2 {
        return Err(invalid());
    }
    let mut result = BTreeMap::new();
    for config in configs {
        config.validate_for(tenant).map_err(|_| invalid())?;
        let name = match config.provider {
            Provider::OpenAi { .. } => "openai",
            Provider::Anthropic { .. } => "anthropic",
        };
        if result.insert(name.into(), config).is_some() {
            return Err(invalid());
        }
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn connection_assignment_is_tenant_bound_and_unambiguous() {
        let config = serde_json::json!({"tenant":"one","owner":{"kind":"tenant","tenant":"one"},"google_subject":"123456789012345678901","google_email":"model@project.iam.gserviceaccount.com","provider":{"kind":"openai","identity_provider_id":"idp_test","service_account_id":"sa_test"}});
        assert!(parse(&serde_json::json!([config.clone()]).to_string(), "one").is_ok());
        assert!(parse(&serde_json::json!([config.clone()]).to_string(), "two").is_err());
        assert!(
            parse(
                &serde_json::json!([config.clone(), config]).to_string(),
                "one"
            )
            .is_err()
        );
        assert!(parse("[]", "one").is_err());
        assert!(parse("{}", "one").is_err());
    }
}

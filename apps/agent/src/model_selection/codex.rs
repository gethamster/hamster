//! The connected Codex subscription uses OpenShell's per-request credential replacement.
use adam::model::{
    ModelError, ModelResult, SharedModel,
    model_auth::{
        chatgpt::CodexModel,
        protocol::{CredentialKind, DevelopmentModelCredential},
        transport::{ModelAuth, ModelCredentialSource},
    },
};
use adam::{BoxFuture, CancelToken, ModelApi, ModelInstance};
use std::sync::Arc;

struct GatewaySource;
impl ModelCredentialSource for GatewaySource {
    fn resolve<'a>(
        &'a self,
        _: Option<&'a str>,
        abort: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, ModelResult<DevelopmentModelCredential>> {
        Box::pin(async move {
            if abort.is_some_and(CancelToken::is_cancelled) {
                return Err(ModelError::Aborted);
            }
            // The credential trait returns the upstream structured provider error.
            #[allow(clippy::result_large_err)]
            let read = |key| {
                crate::provider_environment::var(key)
                    .map_err(|_| {
                        ModelError::config("Current provider environment is unavailable.")
                    })?
                    .filter(|value| {
                        !value.is_empty()
                            && value.len() <= 65_536
                            && value.bytes().all(|byte| byte.is_ascii_graphic())
                    })
                    .ok_or_else(|| {
                        ModelError::config(
                            "The connected Codex provider is not attached to this environment.",
                        )
                    })
            };
            let token = read("SYSTEM_CODEX_ACCESS_TOKEN")?;
            let account = read("CODEX_ACCOUNT_ID")?;
            Ok(DevelopmentModelCredential {
                account_id: Some(account),
                ..DevelopmentModelCredential::new(CredentialKind::Oauth, token)
            })
        })
    }
    fn retry_unauthorized(&self, _: &DevelopmentModelCredential) -> bool {
        // OpenShell owns refresh; this process never stores or exchanges a token.
        false
    }
}

// Preserve the upstream structured ModelError at the provider boundary.
#[allow(clippy::result_large_err)]
pub(super) fn attached_model(instance: &ModelInstance) -> ModelResult<SharedModel> {
    if instance.provider != "codex"
        || instance.api != Some(ModelApi::Responses)
        || instance.api_key_env.as_deref() != Some("SYSTEM_CODEX_ACCESS_TOKEN")
        || instance.base_url.is_some()
        || instance.provider_options.is_some()
    {
        return Err(ModelError::config(
            "Invalid connected Codex model descriptor.",
        ));
    }
    Ok(Arc::new(
        CodexModel::new(&instance.model_id)?.with_auth(ModelAuth::Source(Arc::new(GatewaySource))),
    ))
}

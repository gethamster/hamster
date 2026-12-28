//! Explicit model access supplied by the installation's credential owner.
//! This process never refreshes, stores, or replaces provider credentials.
use adam::BoxFuture;
use adam::model::model_auth::chatgpt::app_server::CodexAppServer;
use adam::model::model_auth::chatgpt::auth::{
    extract_codex_account_id_from_token, read_codex_jwt_expiration_ms,
};
use adam::model::model_auth::chatgpt::credential_store::{
    ChatGptCredentialStore, ChatGptStoredCredentials,
};
use adam::model::model_auth::chatgpt::oauth::ChatGptCredentials;
use adam::model::model_auth::chatgpt::token::{ChatGptToken, system_now};
use adam::model::model_auth::chatgpt::{CodexTokenBroker, install_default_codex_token_broker};
use adam::model::model_auth::{ModelAuthError, ModelAuthResult, host_source};
use serde::Deserialize;
use std::{fs::File, io::Read, path::PathBuf, sync::Arc};
const MAX_AUTH_BYTES: u64 = 64 * 1024;

fn validate_router_key(key: Option<&str>, name: &str) -> ModelAuthResult<()> {
    if key.is_none_or(|key| {
        !key.is_empty() && key.len() <= 48 * 1024 && key.bytes().all(|byte| byte.is_ascii_graphic())
    }) {
        return Ok(());
    }
    Err(ModelAuthError::message(format!(
        "The attached provider must supply {name}."
    )))
}

/// Install before Adam's normal entry point. The deployment retains an installed broker.
/// Names every provider, so a new one states here how its calls get their credential.
pub fn install_from_env() -> ModelAuthResult<()> {
    use crate::execution::ModelProvider;
    let config = crate::execution::ExecutionConfig::from_env()
        .map_err(|_| ModelAuthError::message("Invalid System model configuration."))?;
    crate::model_broker::configure().map_err(ModelAuthError::message)?;
    // Adam builds a model before its first call, from the environment this process started
    // with. The broker and an attached host resolve their models themselves.
    if !crate::model_broker::enabled() {
        host_source::install_host_key_lookup(Some(Arc::new(
            crate::provider_environment::connected_key,
        )));
    }
    let federation = || crate::model_access_federation::install().map_err(ModelAuthError::message);
    match config.provider {
        ModelProvider::Bedrock => {
            crate::model_broker::install_bedrock().map_err(ModelAuthError::message)
        }
        ModelProvider::Vertex => crate::vertex::install().map_err(|_| ModelAuthError::message(
            "Native Vertex requires its attached service account and bounded model configuration."
        )),
        // Without a federation Adam reads the provider's own key.
        ModelProvider::Anthropic | ModelProvider::OpenAi => federation(),
        ModelProvider::OpenRouter => {
            federation()?;
            if crate::model_broker::enabled() && config.model_id == "particle-ai/particle-1" {
                adam::model::resolve::install_host_model_factory(Some(Arc::new(
                    crate::model_selection::attached_model,
                )));
                return Ok(());
            }
            check_router_access(crate::execution::OPENROUTER_KEY_ENV)
        }
        ModelProvider::Tuara => {
            federation()?;
            check_router_access(crate::execution::TUARA_KEY_ENV)
        }
        ModelProvider::ChatGpt => {
            federation()?;
            install_borrowed_chatgpt()
        }
    }
}

fn check_router_access(key_name: &str) -> ModelAuthResult<()> {
    if crate::model_broker::enabled() {
        return Err(ModelAuthError::message(
            "This router model requires an attached provider outside hosted broker mode.",
        ));
    }
    // Absent access must not prevent Settings from selecting another provider.
    // Explicit malformed access still fails closed before serving requests.
    let key = match crate::integration_config::var(key_name) {
        Ok(key) => Some(key),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(ModelAuthError::message(format!("Invalid {key_name}.")));
        }
    };
    validate_router_key(key.as_deref(), key_name)
}

#[allow(clippy::disallowed_methods)] // Process bootstrap, before the runtime starts.
fn install_borrowed_chatgpt() -> ModelAuthResult<()> {
    // A development broker precedes the installed source; do not accidentally change owners.
    if std::env::var("EVE_DEV").ok().as_deref() == Some("1") {
        return Err(ModelAuthError::message(
            "Borrowed ChatGPT access requires the deployment runtime.",
        ));
    }
    let source =
        borrowed_access(std::env::var_os("SYSTEM_AGENT_CHATGPT_ACCESS_FILE").map(PathBuf::from))?;
    install_default_codex_token_broker(CodexTokenBroker::new(
        source,
        Arc::new(NoCredentialStore),
        system_now(),
    ));
    Ok(())
}

fn borrowed_access(path: Option<PathBuf>) -> ModelAuthResult<Arc<dyn CodexAppServer>> {
    let Some(path) = path else {
        return Ok(Arc::new(UnconfiguredAccess));
    };
    if !path.is_absolute() {
        return Err(ModelAuthError::message(
            "Configured ChatGPT access file must be absolute.",
        ));
    }
    let source = BorrowedAccess { path };
    // Explicit access still fails startup when malformed, mismatched or expired.
    source.read((system_now())())?;
    Ok(Arc::new(source))
}

struct UnconfiguredAccess;

impl CodexAppServer for UnconfiguredAccess {
    fn resolve_token(&self, _: bool, _: u64) -> BoxFuture<'_, ModelAuthResult<ChatGptToken>> {
        Box::pin(async {
            Err(ModelAuthError::message(
                "ChatGPT access is not configured. Select and connect an inference provider in Settings.",
            ))
        })
    }
}

struct BorrowedAccess {
    path: PathBuf,
}

impl BorrowedAccess {
    fn read(&self, now_ms: u64) -> ModelAuthResult<ChatGptToken> {
        let file = File::open(&self.path).map_err(|_| {
            ModelAuthError::message("Borrowed ChatGPT credential file is unavailable.")
        })?;
        let metadata = file.metadata().map_err(|_| {
            ModelAuthError::message("Borrowed ChatGPT credential metadata is unavailable.")
        })?;
        if !metadata.is_file() || metadata.len() > MAX_AUTH_BYTES {
            return Err(ModelAuthError::message(
                "Borrowed ChatGPT credential file is invalid or too large.",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(ModelAuthError::message(
                    "Borrowed ChatGPT credential file must be private.",
                ));
            }
        }
        let mut bytes = Vec::new();
        file.take(MAX_AUTH_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| {
                ModelAuthError::message("Borrowed ChatGPT credential file cannot be read.")
            })?;
        parse_owner_access(&bytes, now_ms)
    }
}

impl CodexAppServer for BorrowedAccess {
    fn resolve_token(
        &self,
        force_refresh: bool,
        now_ms: u64,
    ) -> BoxFuture<'_, ModelAuthResult<ChatGptToken>> {
        Box::pin(async move {
            if force_refresh {
                return Err(ModelAuthError::message(
                    "Borrowed ChatGPT access was rejected; the credential owner must update it.",
                ));
            }
            self.read(now_ms)
        })
    }
}

#[derive(Deserialize)]
struct OwnerAuth {
    auth_mode: String,
    tokens: OwnerTokens,
}
#[derive(Deserialize)]
struct OwnerTokens {
    access_token: String,
    account_id: String,
}

fn parse_owner_access(bytes: &[u8], now_ms: u64) -> ModelAuthResult<ChatGptToken> {
    let invalid = || ModelAuthError::message("Borrowed ChatGPT access metadata is invalid.");
    if bytes.len() as u64 > MAX_AUTH_BYTES {
        return Err(invalid());
    }
    // Deserialize only access fields; no refresh or identity token enters the broker.
    let record: OwnerAuth = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if record.auth_mode != "chatgpt" || record.tokens.account_id.trim().is_empty() {
        return Err(invalid());
    }
    let token = record.tokens.access_token;
    let expires_at = read_codex_jwt_expiration_ms(Some(&token)).ok_or_else(invalid)?;
    if expires_at <= now_ms {
        return Err(ModelAuthError::message(
            "Borrowed ChatGPT access expired; the credential owner must update it.",
        ));
    }
    let account = extract_codex_account_id_from_token(Some(&token)).ok_or_else(invalid)?;
    if account != record.tokens.account_id {
        return Err(invalid());
    }
    Ok(ChatGptToken {
        token,
        account_id: Some(account),
        account_label: None,
        expires_at: Some(expires_at),
    })
}

/// No Adam-owned fallback, login write, or refresh is permitted for borrowed credentials.
struct NoCredentialStore;
impl ChatGptCredentialStore for NoCredentialStore {
    fn read(&self) -> BoxFuture<'_, ModelAuthResult<Option<ChatGptStoredCredentials>>> {
        Box::pin(async { Ok(None) })
    }
    fn resolve_token(&self, _: bool, _: u64) -> BoxFuture<'_, ModelAuthResult<ChatGptToken>> {
        Box::pin(async {
            Err(ModelAuthError::message(
                "Borrowed ChatGPT access has no credential fallback.",
            ))
        })
    }
    fn replace<'a>(&'a self, _: &'a ChatGptCredentials) -> BoxFuture<'a, ModelAuthResult<()>> {
        Box::pin(async {
            Err(ModelAuthError::message(
                "Borrowed ChatGPT credentials cannot be replaced by Adam.",
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adam::model::model_auth::chatgpt::auth::create_unsigned_jwt;
    use serde_json::json;

    #[test]
    fn router_access_is_explicit_and_never_echoes_invalid_secrets() {
        validate_router_key(Some("synthetic-gateway-placeholder"), "TUARA_API_KEY").unwrap();
        validate_router_key(None, "OPENROUTER_API_KEY").unwrap();
        for key in [
            Some(""),
            Some(" "),
            Some("leading key"),
            Some("secret\nvalue"),
            Some("bad\u{7f}key"),
        ] {
            let error = validate_router_key(key, "OPENROUTER_API_KEY")
                .unwrap_err()
                .to_string();
            assert!(error.contains("OPENROUTER_API_KEY"));
            assert!(!error.contains("secret\nvalue"));
        }
        assert!(
            validate_router_key(
                Some(&"x".repeat(MAX_AUTH_BYTES as usize + 1)),
                "TUARA_API_KEY"
            )
            .is_err()
        );
    }

    fn fixture(exp: u64, account: &str) -> Vec<u8> {
        let token = create_unsigned_jwt(
            &json!({"exp":exp,"https://api.openai.com/auth":{"chatgpt_account_id":"owner"}}),
        );
        serde_json::to_vec(&json!({"auth_mode":"chatgpt","tokens":{"access_token":token,"account_id":account,"refresh_token":"ignored-owner-only"}})).unwrap()
    }

    #[test]
    fn borrowed_access_parser_rejects_invalid_expired_and_mismatched_owner() {
        assert!(parse_owner_access(b"{}", 1000).is_err());
        assert!(parse_owner_access(&fixture(1, "owner"), 1000).is_err());
        assert!(parse_owner_access(&fixture(100, "another-account"), 1000).is_err());
        assert!(parse_owner_access(&vec![b' '; MAX_AUTH_BYTES as usize + 1], 1000).is_err());
        let token = parse_owner_access(&fixture(100, "owner"), 1000).unwrap();
        assert_eq!(token.account_id.as_deref(), Some("owner"));
        assert_eq!(token.expires_at, Some(100000));
        assert!(!format!("{token:?}").contains(&token.token));
    }

    /// 28 December 2026: on an installation that started without a key, the first message
    /// after a connection was added in Settings failed until the sandbox started again. The
    /// child stands for the running agent. Its resolver knows an empty start environment, and
    /// the key is where the agent finds the current one.
    #[test]
    fn a_key_connected_after_the_start_serves_a_model_without_a_restart() {
        const CHILD: &str = "SYSTEM_TEST_CONNECTED_KEY";
        const REFERENCE: &str = "openshell:resolve:env:v1_OPENAI_API_KEY";
        if std::env::var_os(CHILD).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "model_access::tests::a_key_connected_after_the_start_serves_a_model_without_a_restart",
                    "--nocapture",
                ])
                .env_clear()
                .env(CHILD, "1")
                .env("SYSTEM_AGENT_MODEL_PROVIDER", "openai")
                .env("OPENAI_API_KEY", REFERENCE)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        use adam::model::resolve::{DefaultModelResolver, EnvCredentials};
        let resolver = DefaultModelResolver::new(EnvCredentials::default());
        let instance = |provider: &str, key: &str, url: Option<&str>| adam::ModelInstance {
            provider: provider.into(),
            model_id: "test".into(),
            base_url: url.map(Into::into),
            api_key_env: Some(key.into()),
            api: None,
            provider_options: None,
        };
        let selected = [
            instance("openai", "OPENAI_API_KEY", None),
            instance(
                "openai",
                "OPENAI_API_KEY",
                Some("https://models.example.com/v1"),
            ),
        ];
        for instance in &selected {
            assert!(resolver.resolve_instance(instance).is_err(), "{instance:?}");
        }
        install_from_env().unwrap();
        for instance in &selected {
            assert!(resolver.resolve_instance(instance).is_ok(), "{instance:?}");
        }
        // A provider nobody connected is still refused, and the refusal names no key's value.
        let Err(error) =
            resolver.resolve_instance(&instance("anthropic", "ANTHROPIC_API_KEY", None))
        else {
            panic!("a model without a key must be refused");
        };
        assert!(error.to_string().contains("ANTHROPIC_API_KEY"));
        assert!(!error.to_string().contains("resolve:env"));
    }

    #[tokio::test]
    async fn missing_chatgpt_access_allows_startup_but_never_borrows_a_login() {
        let source = borrowed_access(None).expect("provider setup is optional at startup");
        for refresh in [false, true] {
            let error = source.resolve_token(refresh, 1000).await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("Select and connect an inference provider")
            );
        }
        assert!(borrowed_access(Some(PathBuf::from("relative.json"))).is_err());
    }

    #[tokio::test]
    async fn borrowed_access_never_refreshes_or_writes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let original = fixture(100, "owner");
        std::fs::write(file.path(), &original).unwrap();
        let source = BorrowedAccess {
            path: file.path().to_path_buf(),
        };
        assert!(source.resolve_token(false, 1000).await.is_ok());
        assert!(source.resolve_token(false, 100000).await.is_err());
        assert!(source.resolve_token(true, 1000).await.is_err());
        assert!(NoCredentialStore.resolve_token(true, 1000).await.is_err());
        assert_eq!(std::fs::read(file.path()).unwrap(), original);
    }
}

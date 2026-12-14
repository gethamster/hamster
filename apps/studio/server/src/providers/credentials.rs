use super::*;
use base64::Engine;
use std::collections::BTreeMap;

pub(super) struct Prepared {
    pub public: system_provider_library::Configuration,
    pub credentials: BTreeMap<String, String>,
    pub material: BTreeMap<String, String>,
    pub expires_at: Option<i64>,
}
fn input(values: &BTreeMap<String, String>, key: &str) -> AppResult<String> {
    values
        .get(key)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty() && value.len() <= 65_536)
        .ok_or_else(|| AppError::Invalid(format!("Enter {key}.")))
}
fn field(value: &Value, key: &str) -> AppResult<String> {
    value[key]
        .as_str()
        .filter(|value| !value.is_empty() && value.len() <= 65_536)
        .map(str::to_owned)
        .ok_or_else(|| {
            AppError::Invalid(
                "The credential is missing a value. Paste the complete credential file.".into(),
            )
        })
}
fn document(value: &str) -> AppResult<Value> {
    serde_json::from_str(value)
        .map_err(|_| AppError::Invalid("Enter a valid credential JSON document.".into()))
}
/// Whether a saved public configuration is the one the form now sends. A compatible
/// connection saved before the API and Models fields existed holds only its endpoint, and
/// reads as Chat Completions with no listed models, as model selection already treats it.
pub(super) fn same_public(library: &str, saved: &Value, public: &BTreeMap<String, String>) -> bool {
    let mut saved = saved.clone();
    if let (true, Some(saved)) = (library == "openai-compatible", saved.as_object_mut()) {
        saved.entry("transport").or_insert_with(|| "chat".into());
        saved.entry("models").or_insert_with(|| "".into());
    }
    saved == json!(public)
}
pub(super) fn prepare(
    library: &str,
    method: &str,
    values: &BTreeMap<String, String>,
) -> AppResult<Prepared> {
    let entry = system_provider_library::entry(library).ok_or(AppError::NotFound)?;
    let method = entry
        .methods
        .iter()
        .find(|candidate| candidate.id == method)
        .ok_or(AppError::Forbidden)?;
    if values
        .keys()
        .any(|key| !method.fields.iter().any(|field| field.id == key))
    {
        return Err(AppError::Forbidden);
    }
    let mut result = Prepared {
        public: BTreeMap::new(),
        credentials: BTreeMap::new(),
        material: BTreeMap::new(),
        expires_at: None,
    };
    for field in &method.fields {
        let value = values
            .get(field.id)
            .map(String::as_str)
            .unwrap_or(field.default_value)
            .trim();
        if field.required && value.is_empty() {
            return Err(AppError::Invalid(format!("Enter {}.", field.label)));
        }
        if value.len() > 65_536 {
            return Err(AppError::Invalid(
                "Credential exceeds the size limit.".into(),
            ));
        }
        if !field.secret {
            result.public.insert(field.id.into(), value.into());
        }
    }
    if library == "openai-compatible" {
        let config = serde_json::to_value(&result.public).map_err(|_| AppError::Forbidden)?;
        let transport = crate::provider_models::endpoints::transport(&config)?;
        if transport == "responses" && !crate::provider_models::endpoints::enabled() {
            return Err(AppError::Invalid("This instance cannot use compatible Responses endpoints yet. Choose Chat Completions.".into()));
        }
        crate::provider_models::endpoints::configured_models(&config)?;
    }
    match library {
        "claude-code" => {
            let token = input(values, "token")?;
            if !token.starts_with("sk-ant-oat01-") || token.bytes().any(|b| b.is_ascii_whitespace())
            {
                return Err(AppError::Invalid(
                    "Enter the token from claude setup-token.".into(),
                ));
            }
            result
                .credentials
                .insert("CLAUDE_CODE_OAUTH_TOKEN".into(), token);
        }
        "codex" => {
            let auth = document(&input(values, "authJson")?)?;
            let tokens = &auth["tokens"];
            let access = field(tokens, "access_token")?;
            let refresh = field(tokens, "refresh_token")?;
            let payload = access
                .split('.')
                .nth(1)
                .ok_or_else(|| AppError::Invalid(concat!(studio_core::product_name!(), " cannot use this Codex token. Sign in with Codex again and paste the new token.").into()))?;
            let claims: Value = serde_json::from_slice(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(payload)
                    .map_err(|_| AppError::Invalid(concat!(studio_core::product_name!(), " cannot use this Codex token. Sign in with Codex again and paste the new token.").into()))?,
            )
            .map_err(|_| AppError::Invalid(concat!(studio_core::product_name!(), " cannot use this Codex token. Sign in with Codex again and paste the new token.").into()))?;
            let account = tokens["account_id"]
                .as_str()
                .or_else(|| claims["https://api.openai.com/auth"]["chatgpt_account_id"].as_str())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| AppError::Invalid("Codex sign-in has no ChatGPT account.".into()))?;
            result.public.insert("accountId".into(), account.into());
            result.expires_at = claims["exp"].as_i64();
            result
                .credentials
                .insert("SYSTEM_CODEX_ACCESS_TOKEN".into(), access);
            result.material.insert("refresh_token".into(), refresh);
            result.material.insert(
                "client_id".into(),
                super::provider_identities::codex().client_id.clone(),
            );
        }
        "cursor" => {
            result
                .material
                .insert("api_key".into(), input(values, "apiKey")?);
        }
        "gcp" => {
            let credentials = document(&input(values, "credentialsJson")?)?;
            if method.id == "service-account" {
                if credentials["type"] != "service_account" {
                    return Err(AppError::Invalid(
                        "Choose a service account JSON key.".into(),
                    ));
                }
                result
                    .public
                    .insert("project".into(), field(&credentials, "project_id")?);
                for key in ["client_email", "private_key"] {
                    result
                        .material
                        .insert(key.into(), field(&credentials, key)?);
                }
            } else {
                if credentials["type"] != "authorized_user" {
                    return Err(AppError::Invalid(
                        "Choose application default credentials for a user account.".into(),
                    ));
                }
                for key in ["client_id", "client_secret", "refresh_token"] {
                    result
                        .material
                        .insert(key.into(), field(&credentials, key)?);
                }
            }
        }
        "bedrock" if method.id == "aws-credentials" => {
            for (field, key) in [
                ("accessKeyId", "AWS_ACCESS_KEY_ID"),
                ("secretAccessKey", "AWS_SECRET_ACCESS_KEY"),
                ("sessionToken", "AWS_SESSION_TOKEN"),
            ] {
                if let Some(value) = values.get(field).filter(|value| !value.trim().is_empty()) {
                    result.credentials.insert(key.into(), value.trim().into());
                }
            }
        }
        _ => {
            let key = match library {
                "openrouter" => "OPENROUTER_API_KEY",
                "tuara" => "TUARA_API_KEY",
                "openai" | "openai-compatible" => "OPENAI_API_KEY",
                "anthropic" => "ANTHROPIC_API_KEY",
                "azure" => "AZURE_API_KEY",
                "bedrock" => "AWS_BEARER_TOKEN_BEDROCK",
                _ => return Err(AppError::NotFound),
            };
            let token = input(values, "apiKey")?;
            if !token.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(AppError::Invalid(
                    "Enter an API key without whitespace.".into(),
                ));
            }
            result.credentials.insert(key.into(), token);
        }
    }
    Ok(result)
}

/// Accept only credentials produced by a server-owned sign-in flow.
pub(super) fn prepare_oauth(
    library: &str,
    method: &str,
    values: &BTreeMap<String, String>,
) -> AppResult<Prepared> {
    if library != "cursor" {
        let mut prepared = prepare(library, method, values)?;
        if library == "claude-code" {
            prepared.expires_at = Some(chrono::Utc::now().timestamp() + 31_536_000);
        }
        return Ok(prepared);
    }
    if method != "subscription" || values.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let token = input(values, "oauthAccessToken")?;
    let payload = token.split('.').nth(1).ok_or_else(|| {
        AppError::Invalid(
            concat!(
                "Cursor sent a token ",
                studio_core::product_name!(),
                " cannot use. Start sign-in again."
            )
            .into(),
        )
    })?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| {
            AppError::Invalid(
                concat!(
                    "Cursor sent a token ",
                    studio_core::product_name!(),
                    " cannot use. Start sign-in again."
                )
                .into(),
            )
        })?;
    let claims: Value = serde_json::from_slice(&bytes).map_err(|_| {
        AppError::Invalid(
            concat!(
                "Cursor sent a token ",
                studio_core::product_name!(),
                " cannot use. Start sign-in again."
            )
            .into(),
        )
    })?;
    let expiry = claims["exp"]
        .as_i64()
        .filter(|expiry| *expiry > chrono::Utc::now().timestamp())
        .ok_or_else(|| {
            AppError::Invalid("Cursor returned an expired access token. Sign in again.".into())
        })?;
    Ok(Prepared {
        public: BTreeMap::new(),
        credentials: BTreeMap::from([("CURSOR_AUTH_TOKEN".into(), token)]),
        material: BTreeMap::new(),
        expires_at: Some(expiry),
    })
}

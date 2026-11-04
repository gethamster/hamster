//! Enroll only explicitly supplied model credentials through Delivery's own API.
use super::{PreparedInstall, provision};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::fs;

#[path = "accounts_selection.rs"]
mod selection;
#[cfg(test)]
#[path = "accounts_tests.rs"]
mod tests;

pub(crate) trait Backend {
    fn call(&self, method: &str, payload: &Value) -> Result<Value>;
    fn private_file(&self, arguments: &[&str], content: &[u8]) -> Result<()>;
    fn configuration(&self, project: &str) -> Result<Option<String>>;
}
struct DockerBackend<'a>(&'a PreparedInstall);
impl Backend for DockerBackend<'_> {
    fn call(&self, method: &str, payload: &Value) -> Result<Value> {
        provision::call(self.0, method, payload)
    }
    fn private_file(&self, arguments: &[&str], content: &[u8]) -> Result<()> {
        provision::private_file_operation(self.0, arguments, content)
    }
    fn configuration(&self, project: &str) -> Result<Option<String>> {
        let path = format!("/data/horde/projects/{project}/config.toml");
        let text = super::core::compose(
            self.0,
            &[
                "exec",
                "-T",
                "deliver",
                "sh",
                "-c",
                "if [ -f \"$1\" ]; then cat \"$1\"; fi",
                "--",
                &path,
            ],
        )?;
        Ok((!text.is_empty()).then_some(text))
    }
}
pub fn configure(p: &PreparedInstall, projects: &[(String, String)]) -> Result<()> {
    configure_with(p, projects, &DockerBackend(p))
}
pub(crate) fn configure_with(
    p: &PreparedInstall,
    projects: &[(String, String)],
    backend: &impl Backend,
) -> Result<()> {
    let input = super::apps::input(p)?;
    let execution = &p.manifest["applications"]["agent"][&p.options.scope]["execution"];
    let mut recipe = ProviderRecipe::select(execution, &input)?;
    let owner = &projects
        .first()
        .ok_or_else(|| anyhow::anyhow!("missing owner project"))?
        .1;
    let selected = selection::resolve(p, &input, &mut recipe, owner)?;
    let runtime: Value =
        serde_json::from_slice(&fs::read(p.options.state.join("apps/runtime.json"))?)?;
    if selected.is_none() && runtime["native_env"][recipe.credential_env].is_null() {
        eprintln!("Model access is not configured; skipping Delivery account setup.");
        return Ok(());
    }
    let accounts = backend.call("account_list", &json!({"project":owner}))?;
    let accounts = accounts["accounts"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("Delivery account inventory is unavailable"))?;
    if let Some(id) = selected {
        selection::preserve(backend, projects, &recipe, accounts, &id)?;
        return selection::retain(p, &recipe, owner, &id);
    }
    let account_name = format!("system-install-{}", recipe.kind);
    let matching: Vec<_> = accounts
        .iter()
        .filter(|account| account["name"] == account_name)
        .collect();
    ensure!(
        matching.len() <= 1,
        "Delivery account identity is ambiguous"
    );
    let account = if let Some(account) = matching.first() {
        (*account).clone()
    } else {
        backend.call("account_create", &json!({"project":owner,"name":account_name,"provider":recipe.kind,"auth_mode":recipe.mode,"base_url":recipe.base_url,"concurrency":1}))?
    };
    ensure!(
        account["owner_project"] == owner.as_str()
            && account["name"] == account_name
            && account["provider"] == recipe.kind
            && account["auth_mode"] == recipe.mode
            && account["base_url"] == recipe.base_url,
        "Delivery account identity differs from the selected provider and endpoint"
    );
    let id = account["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Delivery account response has no identity"))?;
    let previous_model = execution["modelId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing qualified execution model"))?;
    let config = provider_configuration(id, &recipe, &recipe.model);
    let previous = provider_configuration(id, &recipe, previous_model);
    // Inspect every saved profile before sending credentials or changing execution routes.
    let mut updates = Vec::new();
    for (_, project) in projects {
        let existing = backend.configuration(project)?;
        let update = configuration_update_from(existing.as_deref(), &config, &previous);
        ensure!(
            recipe.kind != "tuara"
                || update.is_some()
                || existing
                    .as_deref()
                    .is_some_and(|value| value.trim_end() == config.trim_end()),
            "Existing Delivery profile requires explicit Tuara adoption; no Codex fallback is permitted"
        );
        updates.push((project, update.is_some()));
    }
    if account["credential_version"].as_u64().unwrap_or(0) == 0
        || account["expires_at"]
            .as_i64()
            .is_some_and(|expiry| expiry <= chrono::Utc::now().timestamp())
    {
        let runtime: Value =
            serde_json::from_slice(&fs::read(p.options.state.join("apps/runtime.json"))?)?;
        let environment = &runtime["native_env"];
        let material = if recipe.mode == "login" {
            let path = environment[recipe.credential_env].as_str().ok_or_else(|| {
                anyhow::anyhow!("missing explicitly configured ChatGPT owner file")
            })?;
            credential(&serde_json::from_slice(&fs::read(path)?)?)?
        } else {
            let key = environment[recipe.credential_env]
                .as_str()
                .filter(|key| {
                    !key.is_empty()
                        && key.len() <= 48 * 1024
                        && key.bytes().all(|byte| byte.is_ascii_graphic())
                })
                .ok_or_else(|| {
                    anyhow::anyhow!("missing or invalid explicitly configured model credential")
                })?;
            json!({"kind":"api_key","secret":key,"metadata":{}})
        };
        backend.private_file(
            &["--project", owner, "account", "credential-set", id],
            &serde_json::to_vec(&material)?,
        )?;
    }
    for (_, project) in projects.iter().skip(1) {
        backend.call("account_grant", &json!({"account":id,"project":project}))?;
    }
    for (project, changed) in updates {
        if changed {
            backend.private_file(
                &["project", "configure", project, "--file"],
                config.as_bytes(),
            )?;
        }
    }
    Ok(())
}
struct ProviderRecipe {
    kind: &'static str,
    mode: &'static str,
    base_url: &'static str,
    credential_env: &'static str,
    model: String,
}
impl ProviderRecipe {
    fn select(
        execution: &Value,
        input: &std::collections::BTreeMap<String, String>,
    ) -> Result<Self> {
        let (kind, mode, base_url, credential_env, default_model) =
            match execution["modelProvider"].as_str() {
                Some("tuara") => (
                    "tuara",
                    "api",
                    "https://tuara.com/router/v1",
                    "TUARA_API_KEY",
                    execution["modelId"]
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("missing Tuara execution model"))?,
                ),
                Some("chatgpt") => (
                    "codex",
                    "login",
                    "https://api.openai.com/v1",
                    "SYSTEM_AGENT_CHATGPT_ACCESS_FILE",
                    "gpt-5.6-sol",
                ),
                Some("openai") => (
                    "codex",
                    "api",
                    "https://api.openai.com/v1",
                    "OPENAI_API_KEY",
                    "gpt-5.6-sol",
                ),
                _ => anyhow::bail!("unsupported packaged delivery provider"),
            };
        let model = input
            .get("SYSTEM_DELIVERY_MODEL")
            .map(String::as_str)
            .or_else(|| {
                (kind == "codex")
                    .then(|| input.get("SYSTEM_DELIVERY_CODEX_MODEL").map(String::as_str))
                    .flatten()
            })
            .unwrap_or(default_model);
        let model = if kind == "tuara" {
            ensure!(
                model.len() <= 128
                    && model.split('/').count() <= 2
                    && model.split('/').all(|part| !part.is_empty()
                        && !matches!(part, "." | "..")
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))),
                "SYSTEM_DELIVERY_MODEL must name an exact Tuara model"
            );
            model
        } else {
            coding_model(Some(model))?
        };
        Ok(Self {
            kind,
            mode,
            base_url,
            credential_env,
            model: model.into(),
        })
    }
}
pub(super) fn coding_model(explicit: Option<&str>) -> Result<&str> {
    let model = explicit.unwrap_or("gpt-5.6-sol");
    ensure!(
        !model.is_empty()
            && model.len() <= 128
            && model != "latest"
            && model.as_bytes()[0].is_ascii_alphabetic()
            && model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte)),
        "SYSTEM_DELIVERY_CODEX_MODEL must be an exact model identifier"
    );
    Ok(model)
}
#[cfg(test)]
pub(super) fn project_configuration(id: &str, mode: &str, model: &str) -> String {
    let recipe = ProviderRecipe {
        kind: "codex",
        mode: "",
        base_url: "https://api.openai.com/v1",
        credential_env: "",
        model: model.into(),
    };
    provider_configuration(
        id,
        &ProviderRecipe {
            mode: if mode == "login" { "login" } else { "api" },
            ..recipe
        },
        model,
    )
}
fn provider_configuration(id: &str, recipe: &ProviderRecipe, model: &str) -> String {
    let kind = recipe.kind;
    let mode = recipe.mode;
    let base = recipe.base_url;
    let mut config = format!(
        "concurrency = 1\nautonomy = true\nallow_commands = true\ndefault_template = \"local-implementation\"\n[providers.{kind}]\nkind = {kind:?}\nnetwork = true\nauth_mode = {mode:?}\nbase_url = {base:?}\nmodel = {model:?}\naccount = {id:?}\n"
    );
    if kind == "tuara" {
        // Managed credentials remain owned by Horde; its provider contract still requires
        // the exact environment name. Nonstreaming preserves Google tool-call signatures.
        config.push_str(&format!(
            "api_key_env = {:?}\nstream = false\n",
            recipe.credential_env
        ));
    }
    for role in ["planner", "worker", "reviewer", "native", "codex"] {
        config.push_str(&format!(
            "[executors.{role}]\nprovider = {kind:?}\naccount = {id:?}\n"
        ));
    }
    config
}
pub(super) fn configuration_update_from<'a>(
    existing: Option<&str>,
    configured: &'a str,
    previous: &str,
) -> Option<&'a str> {
    if let Some(updated) = configuration_update(existing, configured) {
        return Some(updated);
    }
    let legacy_tuara = previous.replace(
        "api_key_env = \"TUARA_API_KEY\"",
        "api_key_env = \"STUDIO_TUARA_API_KEY\"",
    );
    match existing {
        Some(prior)
            if prior.trim_end() != configured.trim_end()
                && (prior.trim_end() == previous.trim_end()
                    || prior.trim_end() == legacy_tuara.trim_end()
                    || prior.trim_end()
                        == previous.replacen("network = true\n", "", 1).trim_end()
                    || prior.trim_end()
                        == legacy_tuara.replacen("network = true\n", "", 1).trim_end()) =>
        {
            Some(configured)
        }
        _ => None,
    }
}
pub(super) fn configuration_update<'a>(
    existing: Option<&str>,
    configured: &'a str,
) -> Option<&'a str> {
    // Correct only our exact prior generated profile; operator configuration stays untouched.
    match existing {
        None => Some(configured),
        Some(prior)
            if prior.trim_end() == configured.replacen("network = true\n", "", 1).trim_end() =>
        {
            Some(configured)
        }
        _ => None,
    }
}
pub(super) fn credential(access: &Value) -> Result<Value> {
    let token = access["tokens"]["access_token"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("explicit ChatGPT credential has no access token"))?;
    let account = access["tokens"]["account_id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("explicit ChatGPT credential has no account identity"))?;
    let claims = URL_SAFE_NO_PAD.decode(
        token
            .split('.')
            .nth(1)
            .ok_or_else(|| anyhow::anyhow!("access token is not a JWT"))?,
    )?;
    let claims: Value = serde_json::from_slice(&claims)?;
    let expires = claims["exp"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("access token has no expiry"))?;
    ensure!(
        expires > chrono::Utc::now().timestamp(),
        "explicit ChatGPT access token has expired"
    );
    Ok(
        json!({"kind":"codex_access_token","secret":token,"expires_at":expires,"metadata":{"account_id":account}}),
    )
}

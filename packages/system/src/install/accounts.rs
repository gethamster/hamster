//! Enroll only explicitly supplied model credentials through Delivery's own API.
use super::{PreparedInstall, provision};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::fs;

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
    let owner = &projects[0].1;
    let accounts = backend.call("account_list", &json!({"project":owner}))?;
    let existing = accounts["accounts"].as_array().and_then(|accounts| {
        accounts
            .iter()
            .find(|account| account["name"] == "system-install-codex")
    });
    let account = if let Some(account) = existing {
        account.clone()
    } else {
        let mode = if p.manifest["applications"]["agent"][&p.options.scope]["execution"]["modelProvider"]
            == "chatgpt"
        {
            "login"
        } else {
            "api"
        };
        backend.call(
            "account_create",
            &json!({"project":owner,"name":"system-install-codex","provider":"codex","auth_mode":mode,"base_url":"https://api.openai.com/v1","concurrency":1}),
        )?
    };
    let id = account["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Delivery account response has no identity"))?;
    if account["credential_version"].as_u64().unwrap_or(0) == 0
        || account["expires_at"]
            .as_i64()
            .is_some_and(|expiry| expiry <= chrono::Utc::now().timestamp())
    {
        let runtime: Value =
            serde_json::from_slice(&fs::read(p.options.state.join("apps/runtime.json"))?)?;
        let environment = &runtime["native_env"];
        let credential =
            if let Some(path) = environment["SYSTEM_AGENT_CHATGPT_ACCESS_FILE"].as_str() {
                credential(&serde_json::from_slice(&fs::read(path)?)?)?
            } else {
                let key = environment["OPENAI_API_KEY"].as_str().ok_or_else(|| {
                    anyhow::anyhow!("missing explicitly configured model credential")
                })?;
                json!({"kind":"api_key","secret":key,"metadata":{}})
            };
        backend.private_file(
            &["--project", owner, "account", "credential-set", id],
            &serde_json::to_vec(&credential)?,
        )?;
    }
    for (_, project) in projects.iter().skip(1) {
        backend.call("account_grant", &json!({"account":id,"project":project}))?;
    }
    let model = p.manifest["applications"]["agent"][&p.options.scope]["execution"]["modelId"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing qualified execution model"))?;
    for (_, project) in projects {
        let existing = backend.configuration(project)?;
        let mode = if p.manifest["applications"]["agent"][&p.options.scope]["execution"]["modelProvider"]
            == "chatgpt"
        {
            "login"
        } else {
            "api"
        };
        let mut config = format!(
            "concurrency = 1\nautonomy = true\nallow_commands = true\ndefault_template = \"local-implementation\"\n[providers.codex]\nkind = \"codex\"\nnetwork = true\nauth_mode = {mode:?}\nbase_url = \"https://api.openai.com/v1\"\nmodel = {model:?}\naccount = {id:?}\n"
        );
        for role in ["planner", "worker", "reviewer", "native", "codex"] {
            config.push_str(&format!(
                "[executors.{role}]\nprovider = \"codex\"\naccount = {id:?}\n"
            ));
        }
        if let Some(updated) = configuration_update(existing.as_deref(), &config) {
            backend.private_file(
                &["project", "configure", project, "--file"],
                updated.as_bytes(),
            )?;
        }
    }
    Ok(())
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

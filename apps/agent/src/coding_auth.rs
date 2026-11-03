//! Frame gateway references for subscription clients without exporting credentials.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::json;
use std::os::unix::{fs::PermissionsExt, process::CommandExt};

fn alias(reference: &str, claims: &serde_json::Value) -> Result<String> {
    let identity = reference
        .strip_prefix("openshell:resolve:env:")
        .or_else(|| reference.strip_prefix("sk-OPENSHELL-RESOLVE-ENV-"))
        .context("The subscription needs an attached OpenShell provider")?;
    ensure!(
        !identity.is_empty()
            && identity.len() < 2048
            && identity
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte)),
        "Invalid gateway credential reference"
    );
    Ok(format!(
        "{}.{}.OPENSHELL-RESOLVE-ENV-{identity}",
        URL_SAFE_NO_PAD.encode(b"{\"alg\":\"none\"}"),
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims)?)
    ))
}
pub fn main(args: &[String]) -> Result<()> {
    let harness = args.first().context("Missing coding provider")?;
    let mut command = match harness.as_str() {
        "codex" => {
            let reference = std::env::var("SYSTEM_CODEX_ACCESS_TOKEN")
                .context("Connect a Codex provider in Settings")?;
            let account =
                std::env::var("CODEX_ACCOUNT_ID").context("The Codex provider has no account")?;
            // This expiry is client framing only. OpenShell enforces real token
            // expiry, refresh, endpoint binding and revocation on every request.
            let claims = json!({"exp":4102444800_i64,"https://api.openai.com/auth":{"chatgpt_account_id":account}});
            let token = alias(&reference, &claims)?;
            let home = std::path::PathBuf::from(
                std::env::var_os("CODEX_HOME").context("CODEX_HOME is required")?,
            );
            std::fs::create_dir_all(&home)?;
            let value = json!({"auth_mode":"chatgptAuthTokens","OPENAI_API_KEY":null,"tokens":{"id_token":token,"access_token":token,"refresh_token":"","account_id":account},"last_refresh":chrono::Utc::now().to_rfc3339()});
            let path = home.join("auth.json");
            std::fs::write(&path, serde_json::to_vec(&value)?)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            let mut command = std::process::Command::new("/usr/local/bin/codex");
            // Codex reserves CODEX_ACCESS_TOKEN for agent-identity login, which
            // takes precedence over auth.json. The reference now lives in that file.
            command.env_remove("CODEX_ACCESS_TOKEN");
            command
        }
        "cursor" => {
            let reference = std::env::var("CURSOR_AUTH_TOKEN")
                .context("Connect a Cursor provider in Settings")?;
            let token = alias(&reference, &json!({"exp":4102444800_i64}))?;
            let mut command = std::process::Command::new("/usr/local/bin/cursor-agent");
            command.env("CURSOR_AUTH_TOKEN", token);
            command
        }
        _ => anyhow::bail!("Unsupported coding provider"),
    };
    command.args(&args[1..]);
    Err(command.exec()).context("Start coding provider")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jwt_envelope_contains_only_public_claims_and_gateway_reference() {
        let token = alias(
            "openshell:resolve:env:s123_CODEX_ACCESS_TOKEN",
            &json!({"exp":4102444800_i64}),
        )
        .unwrap();
        assert!(token.ends_with(".OPENSHELL-RESOLVE-ENV-s123_CODEX_ACCESS_TOKEN"));
        assert!(alias("real-secret-value", &json!({})).is_err());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &URL_SAFE_NO_PAD
                    .decode(token.split('.').nth(1).unwrap())
                    .unwrap()
            )
            .unwrap()["exp"],
            4102444800_i64
        );
    }
}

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
/// Cursor's agent backend offers only HTTP/2, and the thread proxy that substitutes the
/// credential placeholder speaks HTTP/1.1: the TLS handshake fails with "no application
/// protocol". Cursor's own proxy setting moves the agent stream to HTTP/1.1. The file is
/// merged, never replaced, because Cursor writes its sign-in and privacy cache there.
fn cursor_http1(home: &std::path::Path) -> Result<()> {
    let dir = home.join(".cursor");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("cli-config.json");
    let mut config = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| {
            // Cursor's defaults (cursor-agent 2026.11): a partial file fails its schema.
            json!({"version":1,"editor":{"vimMode":false},"hasChangedDefaultModel":false,
                "permissions":{"allow":["Shell(ls)"],"deny":[]},"approvalMode":"allowlist",
                "sandbox":{"mode":"disabled","networkAccess":"user_config_with_defaults"},
                "attribution":{"attributeCommitsToAgent":true,"attributePRsToAgent":true}})
        });
    config["network"] = json!({"useHttp1ForAgent": true});
    std::fs::write(&path, serde_json::to_vec(&config)?)?;
    let mcp_path = dir.join("mcp.json");
    let mut mcp = std::fs::read(&mcp_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| json!({"mcpServers":{}}));
    if !mcp["mcpServers"].is_object() {
        mcp["mcpServers"] = json!({});
    }
    mcp["mcpServers"]["hamster-web"] =
        json!({"command":"/usr/local/bin/system-agent","args":["web-tools"]});
    std::fs::write(&mcp_path, serde_json::to_vec(&mcp)?)?;
    Ok(())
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
            cursor_http1(&std::path::PathBuf::from(
                std::env::var_os("HOME").context("HOME is required")?,
            ))?;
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
    fn cursor_config_moves_the_agent_to_http1_and_keeps_cursor_keys() {
        let home = tempfile::tempdir().unwrap();
        cursor_http1(home.path()).unwrap();
        let path = home.path().join(".cursor/cli-config.json");
        let read =
            || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(read()["network"]["useHttp1ForAgent"], true);
        assert_eq!(read()["version"], 1);
        std::fs::write(
            &path,
            br#"{"version":1,"authInfo":{"email":"a@b"},"network":{"useHttp1ForAgent":false}}"#,
        )
        .unwrap();
        cursor_http1(home.path()).unwrap();
        assert_eq!(read()["authInfo"]["email"], "a@b");
        assert_eq!(read()["network"]["useHttp1ForAgent"], true);
    }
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

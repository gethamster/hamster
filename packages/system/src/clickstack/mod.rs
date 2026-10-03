//! Private read-only MCP canary. Bootstrap is an explicit, separate option.
use anyhow::{Result, anyhow, ensure};
use reqwest::{Method, blocking::Client};
use serde_json::{Value, json};
use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};
mod transport;
use transport::Session;
const TOOLS: [&str; 2] = ["clickstack_list_sources", "clickstack_search"];
fn load(path: &Path) -> Result<Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| anyhow!("cannot open private canary config"))?;
    let info = file.metadata()?;
    ensure!(
        info.is_file() && info.permissions().mode() & 0o777 == 0o600,
        "canary config must be a regular mode-0600 file"
    );
    let mut bytes = Vec::new();
    file.take(16385).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16384, "canary config too large");
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid canary config"))?;
    let fields = [
        "email",
        "password",
        "observation_id",
        "other_tenant_marker",
        "source_name",
        "start_time",
        "end_time",
    ];
    ensure!(
        value.as_object().is_some_and(|v| v.len() == fields.len())
            && fields.iter().all(|f| value[*f]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 1024)),
        "invalid canary config fields"
    );
    let marker = regex::Regex::new(r"^[A-Za-z0-9_.:-]{1,256}$")?;
    ensure!(
        ["observation_id", "other_tenant_marker"]
            .iter()
            .all(|f| marker.is_match(value[*f].as_str().unwrap())),
        "invalid observation marker"
    );
    ensure!(
        regex::Regex::new(r"^[^\s@]+@[^\s@]+\.[^\s@]+$")?
            .is_match(value["email"].as_str().unwrap()),
        "invalid operator email"
    );
    let start = chrono::DateTime::parse_from_rfc3339(value["start_time"].as_str().unwrap())
        .map_err(|_| anyhow!("invalid canary time range"))?;
    let end = chrono::DateTime::parse_from_rfc3339(value["end_time"].as_str().unwrap())
        .map_err(|_| anyhow!("invalid canary time range"))?;
    ensure!(start < end, "invalid canary time range");
    Ok(value)
}
pub fn run(origin: &str, config: &Path, bootstrap: bool) -> Result<Value> {
    let config = load(config)?;
    run_with(origin, &config, bootstrap)
}
fn tool_json(value: Value) -> Result<Value> {
    ensure!(
        value.get("isError").is_none_or(|flag| flag == false),
        "read-only tool failed"
    );
    let content = value["content"]
        .as_array()
        .ok_or_else(|| anyhow!("invalid tool response"))?;
    ensure!(
        content.len() == 1 && content[0]["type"] == "text",
        "invalid tool content"
    );
    let parsed: Value = serde_json::from_str(
        content[0]["text"]
            .as_str()
            .ok_or_else(|| anyhow!("invalid tool content"))?,
    )
    .map_err(|_| anyhow!("invalid tool JSON"))?;
    ensure!(parsed.is_object(), "invalid tool result");
    Ok(parsed)
}
fn key(value: &Value, field: &str) -> Result<String> {
    Ok(value[field]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("operator personal key unavailable"))?
        .into())
}
fn run_with(origin: &str, c: &Value, bootstrap: bool) -> Result<Value> {
    let mut client = Session::new(origin)?;
    match client.json(Method::GET, "/installation", None)?["isTeamExisting"].as_bool() {
        Some(false) => {
            ensure!(bootstrap, "empty installation requires explicit bootstrap");
            client.json(Method::POST,"/register/password",Some(json!({"email":c["email"],"password":c["password"],"confirmPassword":c["password"]})))?;
        }
        Some(true) => {
            let (status, _, _) = client.request(
                Method::POST,
                "/login/password",
                Some(json!({"email":c["email"],"password":c["password"]})),
                None,
            )?;
            ensure!(status == 303, "operator login failed");
        }
        None => return Err(anyhow!("invalid installation state")),
    }
    let original = key(&client.json(Method::GET, "/me", None)?, "accessKey")?;
    client.mcp(None, "tools/list", json!({}), 401)?;
    client.mcp(
        Some("invalid-canary-access-key"),
        "tools/list",
        json!({}),
        401,
    )?;
    client.mcp(Some(&original),"initialize",json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"system-private-canary","version":"1"}}),200)?;
    let listed = client.mcp(Some(&original), "tools/list", json!({}), 200)?;
    ensure!(
        TOOLS.iter().all(|name| listed["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["name"] == *name))),
        "required read-only tools unavailable"
    );
    let catalog = tool_json(client.tool(&original, TOOLS[0], json!({}))?)?;
    let sources: Vec<_> = catalog["sources"]
        .as_array()
        .ok_or_else(|| anyhow!("invalid source catalog"))?
        .iter()
        .filter(|s| s["name"] == c["source_name"])
        .collect();
    ensure!(
        sources.len() == 1 && sources[0]["kind"] == "log",
        "exactly one authorized log source required"
    );
    let args = json!({"sourceId":sources[0]["id"],"whereLanguage":"sql","where":format!("id = '{}'",c["observation_id"].as_str().unwrap()),"columns":"id,tenant_id","maxResults":10,"startTime":c["start_time"],"endTime":c["end_time"]});
    let result = tool_json(client.tool(&original, TOOLS[1], args.clone())?)?;
    let rows = result["result"]["data"]
        .as_array()
        .ok_or_else(|| anyhow!("invalid search result"))?;
    ensure!(
        rows.iter().any(|r| r["id"] == c["observation_id"]),
        "expected observation not visible"
    );
    ensure!(
        !result
            .to_string()
            .contains(c["other_tenant_marker"].as_str().unwrap()),
        "tenant boundary verification failed"
    );
    let mut other = args.clone();
    other["where"] = json!(format!(
        "id = '{}'",
        c["other_tenant_marker"].as_str().unwrap()
    ));
    ensure!(
        tool_json(client.tool(&original, TOOLS[1], other)?)?["result"]["data"] == json!([]),
        "other tenant observation visible"
    );
    let mut denied = args;
    denied["sourceId"] = json!("000000000000000000000000");
    ensure!(
        client.tool(&original, TOOLS[1], denied)?["isError"] == true,
        "unknown source not denied"
    );
    if bootstrap {
        let new = key(
            &client.json(Method::PATCH, "/me/accessKey", None)?,
            "newAccessKey",
        )?;
        ensure!(new != original, "personal key rotation failed");
        client.mcp(Some(&original), "tools/list", json!({}), 401)?;
        tool_json(client.tool(&new, TOOLS[0], json!({}))?)?;
    }
    Ok(
        json!({"status":"passed","tools":TOOLS,"source_name":c["source_name"],"matching_rows":rows.len(),"missing_key_denied":true,"invalid_key_denied":true,"unknown_source_denied":true,"other_tenant_observation_denied":true,"key_rotation_verified":bootstrap}),
    )
}
#[cfg(test)]
mod tests;

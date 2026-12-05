//! Server-generated MCP connect commands, deep links, and config entries for supported coding
//! clients (Cursor, Claude Code, Codex, Antigravity).
//!
//! Shared between the agent-kit instructions (`agent_kit/steps.rs`) and `GET /api/v1/agent-connections`
//! so every client uses the same `hamster-<instance>` server name and flags.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;

/// One client's server-generated connect entry, returned alongside `mcpUrl` by
/// `GET /api/v1/agent-connections`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientConnect {
    pub id: &'static str,
    pub name: &'static str,
    /// `deeplink` (navigate to `value`), `command` (copy shell command), or `config` (copy JSON entry).
    pub kind: &'static str,
    pub action_label: &'static str,
    pub value: String,
    pub detail: String,
}

/// The instance name derived from `<origin>/mcp`: the host's first label.
pub fn instance_name(mcp_url: &str) -> String {
    let trimmed = mcp_url.trim_end_matches('/');
    let origin = trimmed.strip_suffix("/mcp").unwrap_or(trimmed);
    let host = origin.split("://").nth(1).unwrap_or(origin);
    host.split(['.', ':', '/'])
        .next()
        .filter(|label| !label.is_empty())
        .unwrap_or("hamster")
        .to_owned()
}

/// The MCP server name a client adds for this instance: `hamster-<instance>`.
pub fn server_name(instance: &str) -> String {
    if instance.starts_with("hamster-") {
        instance.to_owned()
    } else {
        format!("hamster-{instance}")
    }
}

/// Claude Code user-scope HTTP MCP connect command.
pub fn claude_code_command(server: &str, mcp_url: &str) -> String {
    format!("claude mcp add --scope user --transport http {server} {mcp_url}")
}

/// Codex HTTP MCP connect command.
pub fn codex_command(server: &str, mcp_url: &str) -> String {
    format!("codex mcp add {server} --url {mcp_url}")
}

/// Cursor one-click MCP install deep link (`cursor://anysphere.cursor-deeplink/mcp/install?...`).
pub fn cursor_deeplink(server: &str, mcp_url: &str) -> String {
    let config = serde_json::json!({ "url": mcp_url }).to_string();
    let encoded_config = STANDARD.encode(config.as_bytes());
    format!(
        "cursor://anysphere.cursor-deeplink/mcp/install?name={}&config={}",
        percent_encode_query_component(server),
        percent_encode_query_component(&encoded_config),
    )
}

/// Antigravity `mcpServers` JSON entry (`~/.gemini/config/mcp_config.json`).
pub fn antigravity_config_entry(server: &str, mcp_url: &str) -> String {
    serde_json::json!({ server: { "url": mcp_url } }).to_string()
}

/// Public unauthenticated markdown connect guide URL (`<origin>/connect.md`) derived from
/// `mcp_url` (`<origin>/mcp`).
pub fn connect_guide_url(mcp_url: &str) -> String {
    let trimmed = mcp_url.trim_end_matches('/');
    let origin = trimmed.strip_suffix("/mcp").unwrap_or(trimmed);
    format!("{origin}/connect.md")
}

/// Public unauthenticated markdown connect guide served at `GET /connect.md`.
///
/// Built from the instance's actual `mcp_url` and the same server-generated commands used by
/// `agent_kit/steps.rs` (`hamster-<instance>` server name, Claude Code `--scope user`, Codex,
/// Cursor, Antigravity), plus concise instructions for web chat clients (Claude, ChatGPT, Grok).
/// Contains zero secrets.
pub fn connect_guide_markdown(mcp_url: &str) -> String {
    let mcp_url = mcp_url.trim_end_matches('/');
    let server = server_name(&instance_name(mcp_url));
    let claude_cmd = claude_code_command(&server, mcp_url);
    let codex_cmd = codex_command(&server, mcp_url);
    let config_entry = antigravity_config_entry(&server, mcp_url);
    format!(
        "# Connect to Hamster\n\
         \n\
         Connect your AI agent to this Hamster instance using MCP server `{server}` at `{mcp_url}`.\n\
         \n\
         If a server for `{mcp_url}` is already configured under another name, keep it as is.\n\
         \n\
         ## Coding agents\n\
         \n\
         ### Claude Code\n\
         ```bash\n\
         {claude_cmd}\n\
         ```\n\
         Then sign in from `/mcp` in Claude Code.\n\
         \n\
         ### Codex\n\
         ```bash\n\
         {codex_cmd}\n\
         codex mcp login {server}\n\
         ```\n\
         \n\
         ### Cursor\n\
         Add this entry under `mcpServers` in `~/.cursor/mcp.json`, then sign in from Cursor's MCP settings:\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         \n\
         ### Antigravity\n\
         Add this entry under `mcpServers` in `~/.gemini/config/mcp_config.json`, then sign in from Antigravity's MCP settings:\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         \n\
         ## Web chat clients (Claude, ChatGPT, Grok)\n\
         \n\
         Open **Settings → Connectors → Add custom connector** (or custom MCP server) and enter:\n\
         - **URL:** `{mcp_url}`\n\
         - **Name:** `{server}`\n\
         \n\
         Complete the sign-in prompt in your browser.\n\
         \n\
         Once connected, call `read /` on `{server}` to finish setup.\n"
    )
}

/// The four supported coding clients in display order: Cursor, Claude Code, Codex, Antigravity.
pub fn client_connects(mcp_url: &str) -> Vec<ClientConnect> {
    let mcp_url = mcp_url.trim_end_matches('/');
    let server = server_name(&instance_name(mcp_url));
    vec![
        ClientConnect {
            id: "cursor",
            name: "Cursor",
            kind: "deeplink",
            action_label: "Open in Cursor",
            value: cursor_deeplink(&server, mcp_url),
            detail: "One-click MCP install".to_owned(),
        },
        ClientConnect {
            id: "claude-code",
            name: "Claude Code",
            kind: "command",
            action_label: "Copy command",
            value: claude_code_command(&server, mcp_url),
            detail: "Run in terminal, then /mcp".to_owned(),
        },
        ClientConnect {
            id: "codex",
            name: "Codex",
            kind: "command",
            action_label: "Copy command",
            value: codex_command(&server, mcp_url),
            detail: format!("Run in terminal, then codex mcp login {server}"),
        },
        ClientConnect {
            id: "antigravity",
            name: "Antigravity",
            kind: "config",
            action_label: "Copy config",
            value: antigravity_config_entry(&server, mcp_url),
            detail: "Add under mcpServers in ~/.gemini/config/mcp_config.json".to_owned(),
        },
    ]
}

fn percent_encode_query_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_all_four_clients_with_consistent_server_name() {
        let clients = client_connects("https://acme.tryhamster.dev/mcp/");
        let ids: Vec<&str> = clients.iter().map(|c| c.id).collect();
        assert_eq!(ids, ["cursor", "claude-code", "codex", "antigravity"]);

        let cursor = &clients[0];
        assert_eq!(cursor.kind, "deeplink");
        assert!(cursor.value.starts_with(
            "cursor://anysphere.cursor-deeplink/mcp/install?name=hamster-acme&config="
        ));
        let encoded_config = cursor.value.split("config=").nth(1).unwrap();
        let decoded_query = encoded_config
            .replace("%2B", "+")
            .replace("%2F", "/")
            .replace("%3D", "=");
        let decoded_json = String::from_utf8(STANDARD.decode(decoded_query).unwrap()).unwrap();
        assert_eq!(decoded_json, r#"{"url":"https://acme.tryhamster.dev/mcp"}"#);

        let claude = &clients[1];
        assert_eq!(claude.kind, "command");
        assert_eq!(
            claude.value,
            "claude mcp add --scope user --transport http hamster-acme https://acme.tryhamster.dev/mcp"
        );

        let codex = &clients[2];
        assert_eq!(codex.kind, "command");
        assert_eq!(
            codex.value,
            "codex mcp add hamster-acme --url https://acme.tryhamster.dev/mcp"
        );

        let agy = &clients[3];
        assert_eq!(agy.kind, "config");
        assert_eq!(
            agy.value,
            r#"{"hamster-acme":{"url":"https://acme.tryhamster.dev/mcp"}}"#
        );
    }

    #[test]
    fn server_name_does_not_double_prefix_hamster() {
        assert_eq!(server_name("hamster-dev"), "hamster-dev");
        assert_eq!(server_name("foundry"), "hamster-foundry");
    }

    #[test]
    fn connect_guide_url_and_markdown_include_all_clients_and_no_secrets() {
        assert_eq!(
            connect_guide_url("https://acme.tryhamster.dev/mcp/"),
            "https://acme.tryhamster.dev/connect.md"
        );
        let md = connect_guide_markdown("https://acme.tryhamster.dev/mcp/");
        assert!(md.contains("https://acme.tryhamster.dev/mcp"), "{md}");
        assert!(md.contains("hamster-acme"), "{md}");
        assert!(
            md.contains("claude mcp add --scope user --transport http hamster-acme https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(
            md.contains("codex mcp add hamster-acme --url https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(md.contains("codex mcp login hamster-acme"), "{md}");
        assert!(md.contains("~/.cursor/mcp.json"), "{md}");
        assert!(md.contains("~/.gemini/config/mcp_config.json"), "{md}");
        assert!(
            md.contains(r#"{"hamster-acme":{"url":"https://acme.tryhamster.dev/mcp"}}"#),
            "{md}"
        );
        assert!(md.contains("Claude, ChatGPT, Grok"), "{md}");
        assert!(md.contains("Settings → Connectors → Add custom connector"), "{md}");
        assert!(
            md.trim_end().ends_with("Once connected, call `read /` on `hamster-acme` to finish setup."),
            "{md}"
        );
        let lower = md.to_lowercase();
        assert!(!lower.contains("bearer "), "{md}");
        assert!(!lower.contains("supabuild"), "{md}");
        assert!(!lower.contains("studio"), "{md}");
    }
}

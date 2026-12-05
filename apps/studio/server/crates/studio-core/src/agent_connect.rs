//! Server-generated MCP connect commands, config entries, and public `/connect.md` guide for
//! supported coding clients (Claude Code, Codex, Cursor, Antigravity) and web chat clients.
//!
//! Shared between the agent-kit instructions (`agent_kit/steps.rs`), `GET /connect.md`, and
//! `GET /api/v1/agent-connections` so every client uses the same `hamster-<instance>` server name
//! and flags.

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

/// Antigravity / Cursor `mcpServers` JSON entry.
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
/// Contains zero secrets, organization names, or member data.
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
         Sign in from `/mcp` in Claude Code, then start a new session before calling `read /`.\n\
         \n\
         ### Codex\n\
         ```bash\n\
         {codex_cmd}\n\
         codex mcp login {server}\n\
         ```\n\
         Sign in in the browser, then start a new Codex session before calling `read /`.\n\
         \n\
         ### Cursor\n\
         Merge this entry into the existing `mcpServers` object in `~/.cursor/mcp.json` (do not overwrite the file):\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         Sign in from Cursor's MCP settings, then restart Cursor before calling `read /`.\n\
         \n\
         ### Antigravity\n\
         Merge this entry into the existing `mcpServers` object in `~/.gemini/config/mcp_config.json` (do not overwrite the file):\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         Sign in from Antigravity's MCP settings, then restart Antigravity before calling `read /`.\n\
         \n\
         ## Web chat clients (Claude, ChatGPT, Grok, Grok Bot)\n\
         \n\
         Add a custom MCP connector in the client's settings and enter:\n\
         - **URL:** `{mcp_url}`\n\
         - **Name:** `{server}`\n\
         \n\
         Complete the sign-in prompt in your browser, then start a new chat before calling `read /`.\n\
         For Grok Bot desktop, call `read agent-kit?client=grok-bot` after connecting to install the coordinator skill.\n\
         \n\
         ## Next session (Session 2)\n\
         \n\
         After adding `{server}` and completing sign-in, tell the person clearly to start a new session (or restart their client) and ask that new session to finish setting up Hamster.\n\
         In Session 2, call `read /` on `{server}`: for coding agents, `read /` automatically checks whether the Hamster agent kit is installed for their local repositories and guides installation or instance registration if needed.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_name_does_not_double_prefix_hamster() {
        assert_eq!(server_name("hamster-dev"), "hamster-dev");
        assert_eq!(server_name("foundry"), "hamster-foundry");
    }

    #[test]
    fn connect_guide_url_and_markdown_include_all_clients_reload_steps_and_no_secrets() {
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
            md.contains("Sign in from `/mcp` in Claude Code, then start a new session before calling `read /`."),
            "{md}"
        );
        assert!(
            md.contains("codex mcp add hamster-acme --url https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(md.contains("codex mcp login hamster-acme"), "{md}");
        assert!(
            md.contains("Sign in in the browser, then start a new Codex session before calling `read /`."),
            "{md}"
        );
        assert!(
            md.contains("Merge this entry into the existing `mcpServers` object in `~/.cursor/mcp.json` (do not overwrite the file):"),
            "{md}"
        );
        assert!(
            md.contains("Sign in from Cursor's MCP settings, then restart Cursor before calling `read /`."),
            "{md}"
        );
        assert!(
            md.contains("Merge this entry into the existing `mcpServers` object in `~/.gemini/config/mcp_config.json` (do not overwrite the file):"),
            "{md}"
        );
        assert!(
            md.contains("Sign in from Antigravity's MCP settings, then restart Antigravity before calling `read /`."),
            "{md}"
        );
        assert!(
            md.contains(r#"{"hamster-acme":{"url":"https://acme.tryhamster.dev/mcp"}}"#),
            "{md}"
        );
        assert!(md.contains("Claude, ChatGPT, Grok, Grok Bot"), "{md}");
        assert!(md.contains("agent-kit?client=grok-bot"), "{md}");
        assert!(
            md.contains("Add a custom MCP connector in the client's settings and enter:"),
            "{md}"
        );
        assert!(
            md.contains("tell the person clearly to start a new session"),
            "{md}"
        );
        assert!(
            md.contains("In Session 2, call `read /` on `hamster-acme`: for coding agents, `read /` automatically checks whether the Hamster agent kit is installed for their local repositories"),
            "{md}"
        );
        let lower = md.to_lowercase();
        assert!(!lower.contains("bearer "), "{md}");
        assert!(!lower.contains("supabuild"), "{md}");
        assert!(!lower.contains("studio"), "{md}");
    }
}

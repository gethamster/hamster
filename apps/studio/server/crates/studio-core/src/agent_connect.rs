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

/// Dynamic agent-kit metadata embedded into `GET /connect.md` so coding agents can install the
/// exact kit served by this instance during Session 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentKitGuide<'a> {
    pub version: &'a str,
    pub bundle_url: &'a str,
    pub sha256: &'a str,
    pub min_claude_code: &'a str,
    pub min_codex: &'a str,
    pub min_cursor: &'a str,
    pub min_antigravity: &'a str,
}

/// Standard-library Python command that downloads the agent-kit tarball, verifies its exact
/// SHA-256 checksum (stopping on mismatch), and unpacks it to `folder`.
///
/// Uses `User-Agent: hamster-oss-agent-kit` (Cloudflare rejects Python's default User-Agent with
/// error 1010) and avoids `curl`, `shasum`, or `rm -rf`, which some clients' approval checks block.
pub fn kit_fetch_command(bundle_url: &str, sha256: &str, folder: &str) -> String {
    format!(
        "python3 -c \"import hashlib,io,os,sys,tarfile,urllib.request as r; d=r.urlopen(r.Request(sys.argv[1],headers={{'User-Agent':'hamster-oss-agent-kit'}})).read(); sys.exit('The download does not match the kit this instance serves.') if hashlib.sha256(d).hexdigest()!=sys.argv[2] else 0; t=os.path.expanduser(sys.argv[3]); os.makedirs(t,exist_ok=True); k={{'filter':'data'}} if hasattr(tarfile,'data_filter') else {{}}; tarfile.open(fileobj=io.BytesIO(d)).extractall(t,**k)\" '{bundle_url}' {sha256} '{folder}'"
    )
}

/// Public unauthenticated markdown connect guide served at `GET /connect.md`.
///
/// Built from the instance's actual `mcp_url` and live agent-kit metadata (`version`,
/// `bundle_url`, `sha256`, minimum client versions) plus the same server-generated commands used by
/// `agent_kit/steps.rs` (`hamster-<instance>` server name, Claude Code `--scope user`, Codex,
/// Cursor, Antigravity), and concise instructions for web chat clients (Claude, ChatGPT, Grok).
/// Contains zero secrets, organization names, or member data.
pub fn connect_guide_markdown(mcp_url: &str, kit: &AgentKitGuide<'_>) -> String {
    let mcp_url = mcp_url.trim_end_matches('/');
    let origin = mcp_url.strip_suffix("/mcp").unwrap_or(mcp_url);
    let server = server_name(&instance_name(mcp_url));
    let claude_cmd = claude_code_command(&server, mcp_url);
    let codex_cmd = codex_command(&server, mcp_url);
    let config_entry = antigravity_config_entry(&server, mcp_url);
    let version = kit.version;
    let folder = format!("~/.hamster-oss/agent-kit/{version}");
    let fetch_cmd = kit_fetch_command(kit.bundle_url, kit.sha256, &folder);
    let min_claude = kit.min_claude_code;
    let min_codex = kit.min_codex;
    let min_cursor = kit.min_cursor;
    let min_antigravity = kit.min_antigravity;
    format!(
        "# Connect to Hamster\n\
         \n\
         Connect your AI agent to this Hamster instance using MCP server `{server}` at `{mcp_url}`.\n\
         \n\
         If a server for `{mcp_url}` is already configured under another name, keep it as is.\n\
         \n\
         ## Coding agents\n\
         \n\
         Ask the person **once** in plain English before writing anything: confirm that setup will add the `{server}` MCP server (`{mcp_url}`), unpack the Hamster OSS agent kit (`{version}`) into `{folder}`, install the client's Hamster OSS plugin, hooks, and skill, and configure the global Git credential helper scoped to `{origin}/git` only. Write nothing before a yes; once they agree, run the steps for their client without asking to confirm again.\n\
         \n\
         Never show internal check names, raw JSON fields, or script flags (`doctor`, `ok: false`, `hooks.py` flags) to the person; explain any remaining action in plain English.\n\
         \n\
         ### Download and verify the agent kit\n\
         - **Version:** `{version}`\n\
         - **Bundle URL (no sign-in required):** `{bundle_url}`\n\
         - **SHA-256:** `{sha256}`\n\
         \n\
         Download the tarball, verify its exact SHA-256 checksum (stop immediately on mismatch), and unpack it to `{folder}`:\n\
         ```bash\n\
         {fetch_cmd}\n\
         ```\n\
         \n\
         ### Claude Code\n\
         Check `claude --version` (requires `{min_claude}` or newer; if missing or older, say so and stop). Then add the MCP server (skip if `{mcp_url}` is already configured under another name) and install the agent kit:\n\
         ```bash\n\
         {claude_cmd}\n\
         python3 {folder}/scripts/hooks.py install --client claude\n\
         ```\n\
         Sign in from `/mcp` in Claude Code, then start a new Claude Code session once — both the MCP tools and the `hamster-oss` plugin load together.\n\
         \n\
         ### Codex\n\
         Check `codex --version` (requires `{min_codex}` or newer; if missing or older, say so and stop). Then add the MCP server (skip `codex mcp add` if `{mcp_url}` is already configured under another name), sign in, and install the agent kit:\n\
         ```bash\n\
         {codex_cmd}\n\
         codex mcp login {server}\n\
         python3 {folder}/scripts/hooks.py install --client codex\n\
         ```\n\
         Finish sign-in in the browser, then start a new Codex session once and approve the four Hamster OSS hooks in `/hooks` — both the MCP tools and the skill and hooks load together.\n\
         \n\
         ### Cursor\n\
         Check `cursor --version` (requires `{min_cursor}` or newer; if missing or older, say so and stop). Merge this entry into the existing `mcpServers` object in `~/.cursor/mcp.json` (do not overwrite the file; skip if `{mcp_url}` is already configured under another name):\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         Then install the agent kit:\n\
         ```bash\n\
         python3 {folder}/scripts/hooks.py install --client cursor\n\
         ```\n\
         Sign in from Cursor's MCP settings, then restart Cursor once — both the MCP tools and the skill and hooks load together.\n\
         \n\
         ### Antigravity\n\
         Check `agy --version` (requires `{min_antigravity}` or newer; if missing or older, say so and stop). Merge this entry into the existing `mcpServers` object in `~/.gemini/config/mcp_config.json` (do not overwrite the file; skip if `{mcp_url}` is already configured under another name):\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         Then install the agent kit:\n\
         ```bash\n\
         python3 {folder}/scripts/hooks.py install --client antigravity\n\
         ```\n\
         Sign in from Antigravity's MCP settings, then restart Antigravity once — both the MCP tools and the skill and hooks load together.\n\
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
         After adding `{server}`, installing the agent kit (for coding agents), and completing sign-in, tell the person clearly to start a new session (or restart their client) once and ask that new session to finish setting up Hamster.\n\
         In Session 2, call `read /` on `{server}`: for coding agents that already installed kit `{version}` in Session 1, Session 2 finishes only the authenticated steps (saving the project's repository list, recording the sign-in, approving Our Git access when a repository uses it, and offering updates) without reinstalling the kit or asking for another restart.\n",
        bundle_url = kit.bundle_url,
        sha256 = kit.sha256,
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
        let kit = AgentKitGuide {
            version: "dev+deadbeef",
            bundle_url: "https://acme.tryhamster.dev/agent-kit/dev+deadbeef/agent-kit.tar.gz",
            sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            min_claude_code: "2.1.0",
            min_codex: "0.163.0",
            min_cursor: "2.0.0",
            min_antigravity: "1.0.0",
        };
        let md = connect_guide_markdown("https://acme.tryhamster.dev/mcp/", &kit);
        assert!(md.contains("https://acme.tryhamster.dev/mcp"), "{md}");
        assert!(md.contains("hamster-acme"), "{md}");
        assert!(md.contains("dev+deadbeef"), "{md}");
        assert!(md.contains(kit.bundle_url), "{md}");
        assert!(md.contains(kit.sha256), "{md}");
        assert!(md.contains("'User-Agent':'hamster-oss-agent-kit'"), "{md}");
        assert!(md.contains("`https://acme.tryhamster.dev/git` only"), "{md}");
        assert!(
            md.contains("Ask the person **once** in plain English before writing anything"),
            "{md}"
        );
        assert!(
            md.contains("claude mcp add --scope user --transport http hamster-acme https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client claude"),
            "{md}"
        );
        assert!(
            md.contains("Sign in from `/mcp` in Claude Code, then start a new Claude Code session once"),
            "{md}"
        );
        assert!(
            md.contains("codex mcp add hamster-acme --url https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(md.contains("codex mcp login hamster-acme"), "{md}");
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client codex"),
            "{md}"
        );
        assert!(
            md.contains("Finish sign-in in the browser, then start a new Codex session once"),
            "{md}"
        );
        assert!(
            md.contains("Merge this entry into the existing `mcpServers` object in `~/.cursor/mcp.json`"),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client cursor"),
            "{md}"
        );
        assert!(
            md.contains("Sign in from Cursor's MCP settings, then restart Cursor once"),
            "{md}"
        );
        assert!(
            md.contains("Merge this entry into the existing `mcpServers` object in `~/.gemini/config/mcp_config.json`"),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client antigravity"),
            "{md}"
        );
        assert!(
            md.contains("Sign in from Antigravity's MCP settings, then restart Antigravity once"),
            "{md}"
        );
        assert!(
            md.contains(r#"{"hamster-acme":{"url":"https://acme.tryhamster.dev/mcp"}}"#),
            "{md}"
        );
        assert!(md.contains("claude --version"), "{md}");
        assert!(md.contains("codex --version"), "{md}");
        assert!(md.contains("cursor --version"), "{md}");
        assert!(md.contains("agy --version"), "{md}");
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
            md.contains("without reinstalling the kit or asking for another restart"),
            "{md}"
        );
        let lower = md.to_lowercase();
        assert!(!lower.contains("bearer "), "{md}");
        assert!(!lower.contains("supabuild"), "{md}");
        assert!(!lower.contains("studio"), "{md}");
    }
}

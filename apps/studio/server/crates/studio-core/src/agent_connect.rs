//! Server-generated MCP connect commands, config entries, and public `/connect.md` guide for
//! supported coding clients (Claude Code, Codex, Cursor, Antigravity, Capy) and web chat clients.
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
    pub min_capy: &'a str,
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
    let min_capy = kit.min_capy;
    format!(
        "# Connect to Hamster\n\
         \n\
         Connect your AI agent to this Hamster instance: MCP server `{server}` at `{mcp_url}`.\n\
         \n\
         ## Coding agents (Claude Code, Codex, Cursor, Antigravity, Capy)\n\
         \n\
         The person asked for this setup by pasting the connect prompt, so do not ask for permission: do these steps in order and tell the person afterward what was set up. Never show the person internal check names, raw JSON fields or script flags (such as `doctor`, `ok: false` or `hooks.py` flags).\n\
         \n\
         1. **Check the client.** Run its version command. When the version is older than the minimum, say so and stop. When `claude` or `codex` is not found, say the client must be installed first and stop; Cursor, Antigravity and Capy can run without their shell command, so go on when `cursor`, `agy` or `capy` is not found.\n\
         \x20\x20\x20- Claude Code: `claude --version`, `{min_claude}` or newer\n\
         \x20\x20\x20- Codex: `codex --version`, `{min_codex}` or newer\n\
         \x20\x20\x20- Cursor: `cursor --version`, `{min_cursor}` or newer\n\
         \x20\x20\x20- Antigravity: `agy --version`, `{min_antigravity}` or newer\n\
         \x20\x20\x20- Capy: `capy dock version`, `{min_capy}` or newer\n\
         2. **Download and verify the kit.** The command below checks the SHA-256 `{sha256}` and stops when the download does not match. Bundle (no sign-in): `{bundle_url}`.\n\
         ```bash\n\
         {fetch_cmd}\n\
         ```\n\
         3. **Add the MCP server and install the kit** with your client's commands below. When a server for `{mcp_url}` is already set up under any name, skip adding it and keep it as it is. The install prints JSON: when a step in it failed, tell the person what failed and the one thing they can do, then stop.\n\
         4. **Report and restart once.** Tell the person in plain words what was set up: the `{server}` MCP server, the Hamster OSS agent kit `{version}` with its plugin or skill and session hooks, and a Git sign-in helper scoped only to `{origin}/git` (GitHub and other Git remotes are untouched). Then give the restart step for their client below, and tell them to ask the new session to finish setting up Hamster. Do not ask for any other restart.\n\
         \n\
         ### Claude Code\n\
         ```bash\n\
         {claude_cmd}\n\
         python3 {folder}/scripts/hooks.py install --client claude\n\
         ```\n\
         Restart: start a new Claude Code session and sign in to `{server}` from `/mcp` there. The MCP tools and the `hamster-oss` plugin load together.\n\
         \n\
         ### Codex\n\
         ```bash\n\
         {codex_cmd}\n\
         python3 {folder}/scripts/hooks.py install --client codex\n\
         ```\n\
         `codex mcp add` starts the sign-in itself and waits: give the person its link to approve in the browser. Run `codex mcp login {server}` only when the add did not start a sign-in. Restart: start a new Codex session and approve the four Hamster OSS hooks in `/hooks` once.\n\
         \n\
         ### Cursor\n\
         Merge this entry into the `mcpServers` object in `~/.cursor/mcp.json` (keep the other servers; do not overwrite the file):\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         ```bash\n\
         python3 {folder}/scripts/hooks.py install --client cursor\n\
         ```\n\
         Restart: restart Cursor, then sign in to `{server}` from Cursor's MCP settings.\n\
         \n\
         ### Antigravity\n\
         Merge this entry into the `mcpServers` object in `~/.gemini/config/mcp_config.json` (keep the other servers; do not overwrite the file):\n\
         ```json\n\
         {config_entry}\n\
         ```\n\
         ```bash\n\
         python3 {folder}/scripts/hooks.py install --client antigravity\n\
         ```\n\
         Restart: restart Antigravity, then sign in to `{server}` from Antigravity's MCP settings.\n\
         \n\
         ### Capy\n\
         ```bash\n\
         python3 {folder}/scripts/hooks.py install --client capy\n\
         ```\n\
         Save `~/.capy/plugins/hamster-oss` in a Capy thread (with `plugin_save`) and click **Add plugin** on the review link, or add `{mcp_url}` in Capy **Settings → MCP & plugins** (paste `{config_entry}` under **Advanced**). Sign in to `{server}` with OAuth (per-member) and approve the plugin's hooks for this device in **Settings → Devices → Plugin hooks**.\n\
         Restart: start a new Capy thread after approving the plugin and signing in to `{server}`.\n\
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
         In the new session, call `read /` on `{server}`. When kit `{version}` is already installed from step 3, finish only the signed-in steps: save the project's repository list, record the sign-in, approve Our Git access when a repository uses it, and offer updates. Do not reinstall the kit or ask for another restart.\n",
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
            min_capy: "1.0.0",
        };
        let md = connect_guide_markdown("https://acme.tryhamster.dev/mcp/", &kit);
        assert!(md.contains("https://acme.tryhamster.dev/mcp"), "{md}");
        assert!(md.contains("hamster-acme"), "{md}");
        assert!(md.contains("dev+deadbeef"), "{md}");
        assert!(md.contains(kit.bundle_url), "{md}");
        assert!(md.contains(kit.sha256), "{md}");
        assert!(md.contains("'User-Agent':'hamster-oss-agent-kit'"), "{md}");
        assert!(
            md.contains("a Git sign-in helper scoped only to `https://acme.tryhamster.dev/git` (GitHub and other Git remotes are untouched)"),
            "{md}"
        );
        // The person pasted the connect prompt: the guide never asks for permission again.
        assert!(md.contains("so do not ask for permission"), "{md}");
        assert!(
            !md.contains("Ask once") && !md.contains("before a yes"),
            "{md}"
        );
        assert!(!md.contains("global Git settings"), "{md}");
        assert!(
            md.contains("claude mcp add --scope user --transport http hamster-acme https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client claude"),
            "{md}"
        );
        assert!(
            md.contains("Restart: start a new Claude Code session and sign in to `hamster-acme` from `/mcp` there."),
            "{md}"
        );
        assert!(
            md.contains("codex mcp add hamster-acme --url https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(
            md.contains(
                "Run `codex mcp login hamster-acme` only when the add did not start a sign-in."
            ),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client codex"),
            "{md}"
        );
        assert!(
            md.contains(
                "Restart: start a new Codex session and approve the four Hamster OSS hooks"
            ),
            "{md}"
        );
        assert!(
            md.contains("Merge this entry into the `mcpServers` object in `~/.cursor/mcp.json`"),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client cursor"),
            "{md}"
        );
        assert!(
            md.contains("Restart: restart Cursor, then sign in to `hamster-acme` from Cursor's MCP settings."),
            "{md}"
        );
        assert!(
            md.contains("Merge this entry into the `mcpServers` object in `~/.gemini/config/mcp_config.json`"),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client antigravity"),
            "{md}"
        );
        assert!(
            md.contains("Restart: restart Antigravity, then sign in to `hamster-acme` from Antigravity's MCP settings."),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client capy"),
            "{md}"
        );
        assert!(
            md.contains("Restart: start a new Capy thread after approving the plugin and signing in to `hamster-acme`."),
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
        assert!(md.contains("capy dock version"), "{md}");
        assert!(
            md.contains("When a server for `https://acme.tryhamster.dev/mcp` is already set up under any name, skip adding it"),
            "{md}"
        );
        assert!(
            md.contains("when a step in it failed, tell the person what failed"),
            "{md}"
        );
        assert_eq!(
            md.matches("Restart:").count(),
            5,
            "one restart per client: {md}"
        );
        assert!(
            !md.contains("start a new session (or restart"),
            "Session 2 asks for no second restart: {md}"
        );
        assert!(md.contains("Claude, ChatGPT, Grok, Grok Bot"), "{md}");
        assert!(md.contains("agent-kit?client=grok-bot"), "{md}");
        assert!(
            md.contains("Add a custom MCP connector in the client's settings and enter:"),
            "{md}"
        );
        assert!(
            md.contains("ask the new session to finish setting up Hamster"),
            "{md}"
        );
        assert!(
            md.contains("Do not reinstall the kit or ask for another restart."),
            "{md}"
        );
        let lower = md.to_lowercase();
        assert!(!lower.contains("bearer "), "{md}");
        assert!(!lower.contains("supabuild"), "{md}");
        assert!(!lower.contains("studio"), "{md}");
    }
}

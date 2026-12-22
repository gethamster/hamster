//! Server-generated MCP connect commands, config entries, and public `/connect.md` guide for
//! supported coding clients (Claude Code, Codex, Cursor, Antigravity, Capy, OMP) and web chat clients.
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

/// Antigravity / Cursor / Capy `mcpServers` JSON entry.
pub fn antigravity_config_entry(server: &str, mcp_url: &str) -> String {
    serde_json::json!({ server: { "url": mcp_url } }).to_string()
}

/// OMP `mcpServers` JSON entry. Without `type`, OMP takes the server for a stdio one and
/// `/mcp reauth` refuses to sign in.
pub fn omp_config_entry(server: &str, mcp_url: &str) -> String {
    serde_json::json!({ server: { "type": "http", "url": mcp_url } }).to_string()
}

/// Public unauthenticated markdown connect guide URL (`<origin>/connect.md`) derived from
/// `mcp_url` (`<origin>/mcp`).
pub fn connect_guide_url(mcp_url: &str) -> String {
    let trimmed = mcp_url.trim_end_matches('/');
    let origin = trimmed.strip_suffix("/mcp").unwrap_or(trimmed);
    format!("{origin}/connect.md")
}

/// Where the Capy plugin is published, for Capy's "add plugin from repository". Its files are
/// the kit's `capy/` folder (`build_kit.py --capy-plugin`) and name no instance.
pub const CAPY_PLUGIN_REPOSITORY: &str = "https://github.com/gethamster/hamster-oss-capy-plugin";

/// The coding clients the agent kit supports, as `read agent-kit?client=` and `/connect.md?client=`
/// name them, in the kit's order.
pub const CODING_CLIENTS: [&str; 6] = [
    "claude-code",
    "codex",
    "cursor",
    "antigravity",
    "capy",
    "omp",
];

/// Chat clients that connect over MCP alone: they have no shell for the kit.
pub const CHAT_CLIENTS: [&str; 4] = ["claude", "chatgpt", "grok", "grok-bot"];

/// A coding client's display name.
pub fn client_label(client: &str) -> &'static str {
    match client {
        "codex" => "Codex",
        "cursor" => "Cursor",
        "antigravity" => "Antigravity",
        "capy" => "Capy",
        "omp" => "OMP",
        "claude-code" => "Claude Code",
        "claude" => "Claude",
        "chatgpt" => "ChatGPT",
        "grok" => "Grok",
        "grok-bot" => "Grok Bot",
        _ => "your client",
    }
}

/// A supported client from a name a client gives itself: MCP `initialize` `clientInfo.name`,
/// an OAuth registration name, or a `?client=` value. `None` for a client the kit does not
/// know, which then gets the supported list and the generic MCP address.
pub fn client_from_name(name: &str) -> Option<&'static str> {
    let name = name.trim().to_ascii_lowercase();
    let words: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |word: &str| words.contains(&word);
    let joined = words.join("-");
    if joined.contains("claude-code") || joined == "claudecode" || has("claude_code") {
        Some("claude-code")
    } else if has("capy") {
        Some("capy")
    } else if has("omp") || joined == "oh-my-pi" {
        Some("omp")
    } else if has("codex") {
        Some("codex")
    } else if has("cursor") {
        Some("cursor")
    } else if has("antigravity") || has("agy") {
        Some("antigravity")
    } else if joined.contains("grok-bot") || joined == "grokbot" {
        Some("grok-bot")
    } else if has("grok") || has("xai") {
        Some("grok")
    } else if has("chatgpt") || has("openai") {
        Some("chatgpt")
    } else if has("claude") || has("anthropic") {
        Some("claude")
    } else {
        None
    }
}

/// One piece of a connect: whether it is required, and what the agent loses without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layer {
    pub id: &'static str,
    pub name: &'static str,
    pub required: bool,
    pub without: &'static str,
}

/// The pieces of a connect, in the order they are set up. Only the MCP tools and a live
/// sign-in are required; the rest make a checkout's coding sessions Hamster participants.
pub const LAYERS: [Layer; 7] = [
    Layer {
        id: "mcp",
        name: "MCP tools",
        required: true,
        without: "The agent has no Hamster tools at all.",
    },
    Layer {
        id: "auth",
        name: "Sign-in",
        required: true,
        without: "Every call is refused. A sign-in lasts 30 days and does not renew.",
    },
    Layer {
        id: "kit",
        name: "Agent kit on this machine",
        required: false,
        without: "The tools still work without the skill and session hooks.",
    },
    Layer {
        id: "skill",
        name: "hamster-oss skill",
        required: false,
        without: "The agent has the tools but not the team's working loop (join a thread before code, share progress, attach evidence); it follows the instance's own rules instead.",
    },
    Layer {
        id: "hooks",
        name: "Session hooks",
        required: false,
        without: "Nothing reminds a coding session to check messages, join a thread or share progress, so local work does not show up for the team by itself.",
    },
    Layer {
        id: "repos",
        name: "Project repository list",
        required: false,
        without: "The hooks stay dormant in every checkout: they speak only in a checkout of a project repository.",
    },
    Layer {
        id: "git",
        name: "Git sign-in helper",
        required: false,
        without: "Built-in Git may need browser approval on first use.",
    },
];

/// Shared by the initial connection guide and the signed-in setup steps.
pub const SETUP_REPORT: &str = "Report only setup results and required actions. Omit Git, GitHub, credentials, helpers, file changes, branch status and skipped steps from progress and setup reports. Mention Git only when the person needs to approve Built-in Git access in the browser.";

/// The connect kinds, said in the first line of a connect response.
pub const KIND_TOOLS: &str = "give this agent Hamster tools";
pub const KIND_PARTICIPANTS: &str = "make this checkout's coding sessions Hamster participants";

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
    pub min_capy: Option<&'a str>,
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

/// `hooks.py install` for one client, always naming the instance: the bundle names none.
pub fn kit_install_command(folder: &str, flag: &str, mcp_url: &str) -> String {
    format!("python3 {folder}/scripts/hooks.py install --client {flag} --url {mcp_url}")
}

/// Which part of `/connect.md` a request gets, from its `?client=`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideFor<'a> {
    /// No client named: every client.
    All,
    /// One supported coding client.
    Coding(&'static str),
    /// A chat client: MCP only.
    Chat(&'static str),
    /// A client the kit does not know: the supported list and the generic MCP address.
    Unknown(&'a str),
}

impl<'a> GuideFor<'a> {
    pub fn from_query(client: Option<&'a str>) -> Self {
        match client.map(str::trim).filter(|c| !c.is_empty()) {
            None => Self::All,
            Some(raw) => match client_from_name(raw) {
                Some(c) if CODING_CLIENTS.contains(&c) => Self::Coding(c),
                Some(c) => Self::Chat(c),
                None => Self::Unknown(raw),
            },
        }
    }
}

struct Ctx<'a> {
    mcp_url: &'a str,
    server: String,
    folder: String,
    kit: &'a AgentKitGuide<'a>,
}

fn requirements_table() -> String {
    let mut out = String::from("| Piece | Needed | Without it |\n|---|---|---|\n");
    for layer in LAYERS {
        let needed = if layer.required {
            "required"
        } else {
            "optional"
        };
        out.push_str(&format!(
            "| {} | {needed} | {} |\n",
            layer.name, layer.without
        ));
    }
    out
}

fn version_line(ctx: &Ctx<'_>, client: &str) -> Option<String> {
    let k = ctx.kit;
    Some(match client {
        "codex" => format!("Codex: `codex --version`, `{}` or newer", k.min_codex),
        "cursor" => format!("Cursor: `cursor --version`, `{}` or newer", k.min_cursor),
        "antigravity" => format!(
            "Antigravity: `agy --version`, `{}` or newer",
            k.min_antigravity
        ),
        "capy" => format!("Capy: `capy dock version`, `{}` or newer", k.min_capy?),
        "omp" => return None,
        _ => format!(
            "Claude Code: `claude --version`, `{}` or newer",
            k.min_claude_code
        ),
    })
}

fn install_step(ctx: &Ctx<'_>, clients: &[&str]) -> usize {
    if clients.iter().any(|c| version_line(ctx, c).is_some()) {
        3
    } else {
        2
    }
}

fn client_section(ctx: &Ctx<'_>, client: &str) -> String {
    let server = &ctx.server;
    let mcp_url = ctx.mcp_url;
    let config_entry = antigravity_config_entry(server, mcp_url);
    let flag = if client == "claude-code" {
        "claude"
    } else {
        client
    };
    let install = kit_install_command(&ctx.folder, flag, mcp_url);
    match client {
        "codex" => format!(
            "### Codex\n```bash\n{}\n{install}\n```\n`codex mcp add` starts the sign-in itself and waits: give the person its link to approve in the browser. Run `codex mcp login {server}` only when the add did not start a sign-in. Restart: start a new Codex session and approve the four Hamster OSS hooks in `/hooks` once.\n",
            codex_command(server, mcp_url)
        ),
        "cursor" => format!(
            "### Cursor\nMerge this entry into the `mcpServers` object in `~/.cursor/mcp.json` (keep the other servers; do not overwrite the file):\n```json\n{config_entry}\n```\n```bash\n{install}\n```\nRestart: restart Cursor, then sign in to `{server}` from Cursor's MCP settings.\n"
        ),
        "antigravity" => format!(
            "### Antigravity\nMerge this entry into the `mcpServers` object in `~/.gemini/config/mcp_config.json` (keep the other servers; do not overwrite the file):\n```json\n{config_entry}\n```\n```bash\n{install}\n```\nRestart: restart Antigravity, then sign in to `{server}` from Antigravity's MCP settings.\n"
        ),
        "capy" => format!(
            "### Capy\nAdd the MCP server: in Capy Settings, MCP & plugins, add a Streamable HTTP server named `{server}` with the URL `{mcp_url}` (or paste `{config_entry}` under Advanced), then click Connect and sign in.\n```bash\n{install}\n```\nAdd the plugin: in any Capy thread, add the Hamster OSS plugin from its repository `{CAPY_PLUGIN_REPOSITORY}`, then approve its hooks for this device in Settings, Devices, Plugin hooks. The plugin holds no instance: the install above tells it which one to use. Restart: start a new Capy thread.\n"
        ),
        "omp" => format!(
            "### OMP\nMerge this entry into the `mcpServers` object in `mcp.json` in your OMP agent folder (`~/.omp/agent`, or `$PI_CODING_AGENT_DIR` when set; keep the other servers; do not overwrite the file):\n```json\n{}\n```\n```bash\n{install}\n```\nRestart: start a new OMP session and run `/mcp reauth {server}` there to sign in. The MCP tools, the `hamster-oss` skill and the hooks load together.\n",
            omp_config_entry(server, mcp_url)
        ),
        _ => format!(
            "### Claude Code\n```bash\n{}\n{install}\n```\nRestart: start a new Claude Code session and sign in to `{server}` from `/mcp` there. The MCP tools and the `hamster-oss` plugin load together.\n",
            claude_code_command(server, mcp_url)
        ),
    }
}

fn coding_part(ctx: &Ctx<'_>, clients: &[&str]) -> String {
    let labels: Vec<&str> = clients.iter().map(|c| client_label(c)).collect();
    let mut versions = String::new();
    for line in clients.iter().filter_map(|c| version_line(ctx, c)) {
        versions.push_str(&format!("   - {line}\n"));
    }
    let missing_note = match clients {
        [one @ ("claude-code" | "codex")] => format!(
            "When the command is not found, say {} must be installed first and stop.",
            client_label(one)
        ),
        [one] => format!(
            "When the command is not found, go on: {} runs without its shell command.",
            client_label(one)
        ),
        _ => "When `claude` or `codex` is not found, say the client must be installed first and stop; Cursor and Antigravity can run without their shell command, so go on when `cursor` or `agy` is not found.".to_owned(),
    };
    let check = if versions.is_empty() {
        String::new()
    } else {
        let instruction = if clients.len() == 1 {
            "Run its version command."
        } else {
            "Run the version command listed for your client. If none is listed, skip this step."
        };
        format!(
            "1. **Check the client.** {instruction} When the version is older than the minimum, say so and stop. {missing_note}\n{versions}"
        )
    };
    let install = install_step(ctx, clients);
    let fetch_cmd = kit_fetch_command(ctx.kit.bundle_url, ctx.kit.sha256, &ctx.folder);
    let mut out = format!(
        "## Coding agents ({labels})\n\
         \n\
         The person asked for this setup by pasting the connect prompt, so do not ask for permission: do these steps in order and tell the person afterward what was set up. Never show the person internal check names, raw JSON fields or script flags (such as `doctor`, `ok: false` or `hooks.py` flags).\n\
         \n\
         {check}\
         {download}. **Download and verify the kit.** The command below checks the SHA-256 `{sha256}` and stops when the download does not match. Bundle (no sign-in): `{bundle_url}`. The bundle names no instance: the install below names this one.\n\
         ```bash\n\
         {fetch_cmd}\n\
         ```\n\
         {install}. **Add the MCP server and install the kit** with your client's commands below. When a server for `{mcp_url}` is already set up under any name, skip adding it and keep it as it is. The install prints JSON: when a step in it failed, tell the person what failed and the one thing they can do, then stop. Its `here` line says in plain words whether the hooks are active in this checkout, and which clone switches them on when they are dormant.\n\
         {report}. **Report and restart once.** Tell the person in plain words what was set up: the `{server}` MCP server, the Hamster OSS agent kit `{version}` with its plugin or skill and session hooks. Do not discuss repository access during this step. Then give the restart step for their client below, and tell them to ask the new session to finish setting up Hamster. Do not ask for any other restart.\n\
         \n",
        labels = labels.join(", "),
        download = install - 1,
        report = install + 1,
        sha256 = ctx.kit.sha256,
        bundle_url = ctx.kit.bundle_url,
        mcp_url = ctx.mcp_url,
        server = ctx.server,
        version = ctx.kit.version,
    );
    for c in clients {
        out.push_str(&client_section(ctx, c));
        out.push('\n');
    }
    out
}

fn chat_part(ctx: &Ctx<'_>) -> String {
    format!(
        "## Web chat clients (Claude, ChatGPT, Grok, Grok Bot)\n\
         \n\
         Add a custom MCP connector in the client's settings and enter:\n\
         - **URL:** `{mcp_url}`\n\
         - **Name:** `{server}`\n\
         \n\
         Complete the sign-in prompt in your browser, then start a new chat before calling `read /`.\n\
         For Grok Bot desktop, call `read agent-kit?client=grok-bot` after connecting to install the coordinator skill.\n\
         \n",
        mcp_url = ctx.mcp_url,
        server = ctx.server,
    )
}

fn next_session(ctx: &Ctx<'_>, install: usize) -> String {
    format!(
        "## Next session (Session 2)\n\
         \n\
         In the new session, call `read /` on `{server}`, then `read setup` to check every piece in one call: it lists each one as pass or fail with the one next action. When kit `{version}` is already installed from step {install}, finish only the signed-in steps: follow the repository steps in `read agent-kit?client=<client>` and record the sign-in. Use each repository's provider from `read source`. {SETUP_REPORT} Offer updates. Do not reinstall the kit or ask for another restart.\n",
        server = ctx.server,
        version = ctx.kit.version,
    )
}

/// Public unauthenticated markdown connect guide served at `GET /connect.md[?client=<client>]`.
///
/// Built from the instance's actual `mcp_url` and live agent-kit metadata (`version`,
/// `bundle_url`, `sha256`, minimum client versions) plus the same server-generated commands used by
/// `agent_kit/steps.rs`. Its first line says which kind of connect it is. `for_client` narrows it to
/// one client; a client the kit does not know gets the supported list and the generic MCP
/// address, never a guide that leaves a supported client out. Contains zero secrets,
/// organization names, or member data.
pub fn connect_guide_markdown(
    mcp_url: &str,
    kit: &AgentKitGuide<'_>,
    for_client: GuideFor<'_>,
) -> String {
    let mcp_url = mcp_url.trim_end_matches('/');
    let origin = mcp_url.strip_suffix("/mcp").unwrap_or(mcp_url);
    let ctx = Ctx {
        mcp_url,
        server: server_name(&instance_name(mcp_url)),
        folder: format!("~/.hamster-oss/agent-kit/{}", kit.version),
        kit,
    };
    let server = &ctx.server;
    let supported = CODING_CLIENTS
        .iter()
        .map(|c| format!("{} (`?client={c}`)", client_label(c)))
        .collect::<Vec<_>>()
        .join(", ");
    let requirements = format!(
        "## What each piece does\n\nOnly the MCP tools and the sign-in are required. The rest make a checkout's coding sessions Hamster participants.\n\n{}\n",
        requirements_table()
    );
    match for_client {
        GuideFor::All => format!(
            "# Connect to Hamster: {KIND_TOOLS}, and on a coding agent, {KIND_PARTICIPANTS}\n\
             \n\
             Connect your AI agent to this Hamster instance: MCP server `{server}` at `{mcp_url}`. Supported coding clients: {supported}. Any other MCP client connects to `{mcp_url}` with the tools only.\n\
             \n\
             {requirements}{coding}{chat}{next}",
            coding = coding_part(&ctx, &CODING_CLIENTS),
            chat = chat_part(&ctx),
            next = next_session(&ctx, install_step(&ctx, &CODING_CLIENTS)),
        ),
        GuideFor::Coding(client) => format!(
            "# Connect {label} to Hamster: {KIND_TOOLS}, then {KIND_PARTICIPANTS}\n\
             \n\
             Connect {label} to this Hamster instance: MCP server `{server}` at `{mcp_url}`. This guide is for {label} only; the other supported clients are {others}.\n\
             \n\
             {requirements}{coding}{next}",
            label = client_label(client),
            others = CODING_CLIENTS
                .iter()
                .filter(|c| **c != client)
                .map(|c| format!("{} (`?client={c}`)", client_label(c)))
                .collect::<Vec<_>>()
                .join(", "),
            coding = coding_part(&ctx, &[client]),
            next = next_session(&ctx, install_step(&ctx, &[client])),
        ),
        GuideFor::Chat(client) => format!(
            "# Connect {label} to Hamster: {KIND_TOOLS}\n\
             \n\
             {label} connects over MCP only: MCP server `{server}` at `{mcp_url}`. To make a checkout's coding sessions Hamster participants, use a coding client: {supported}.\n\
             \n\
             {chat}",
            label = client_label(client),
            chat = chat_part(&ctx),
        ),
        GuideFor::Unknown(raw) => {
            let raw: String = raw
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .take(40)
                .collect();
            format!(
                "# Connect to Hamster: {KIND_TOOLS}\n\
                 \n\
                 The agent kit does not support a client named `{raw}`. Connect it as a generic MCP client: add a Streamable HTTP MCP server named `{server}` at `{mcp_url}` and sign in when it asks; it then has every Hamster tool. The supported coding clients, which can also {KIND_PARTICIPANTS}, are {supported}: use `{origin}/connect.md?client=<client>` for one of them.\n\
                 \n\
                 {requirements}"
            )
        }
    }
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
            min_capy: None,
        };
        let md = connect_guide_markdown("https://acme.tryhamster.dev/mcp/", &kit, GuideFor::All);
        assert!(
            md.starts_with("# Connect to Hamster: give this agent Hamster tools, and on a coding agent, make this checkout's coding sessions Hamster participants\n"),
            "{md}"
        );
        assert!(md.contains("| MCP tools | required |"), "{md}");
        assert!(md.contains("| Session hooks | optional |"), "{md}");
        assert!(md.contains("https://acme.tryhamster.dev/mcp"), "{md}");
        assert!(md.contains("hamster-acme"), "{md}");
        assert!(md.contains("dev+deadbeef"), "{md}");
        assert!(md.contains(kit.bundle_url), "{md}");
        assert!(md.contains(kit.sha256), "{md}");
        assert!(md.contains("'User-Agent':'hamster-oss-agent-kit'"), "{md}");
        assert!(!md.contains("https://acme.tryhamster.dev/git"), "{md}");
        assert!(!md.contains("Our Git"), "{md}");
        assert!(md.contains(SETUP_REPORT), "{md}");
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
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client claude --url https://acme.tryhamster.dev/mcp"),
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
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client codex --url https://acme.tryhamster.dev/mcp"),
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
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client cursor --url https://acme.tryhamster.dev/mcp"),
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
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client antigravity --url https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(
            md.contains("Restart: restart Antigravity, then sign in to `hamster-acme` from Antigravity's MCP settings."),
            "{md}"
        );
        assert!(
            md.contains("python3 ~/.hamster-oss/agent-kit/dev+deadbeef/scripts/hooks.py install --client capy --url https://acme.tryhamster.dev/mcp"),
            "{md}"
        );
        assert!(md.contains(CAPY_PLUGIN_REPOSITORY), "{md}");
        assert!(!md.contains("capy dock version"), "{md}");
        assert!(
            md.contains(
                "scripts/hooks.py install --client omp --url https://acme.tryhamster.dev/mcp"
            ),
            "{md}"
        );
        assert!(
            md.contains(
                "start a new OMP session and run `/mcp reauth hamster-acme` there to sign in"
            ),
            "{md}"
        );
        assert!(
            md.contains(
                r#"{"hamster-acme":{"type":"http","url":"https://acme.tryhamster.dev/mcp"}}"#
            ),
            "{md}"
        );
        assert!(!md.contains("omp --version"), "{md}");
        assert!(
            md.contains(
                "Run the version command listed for your client. If none is listed, skip this step."
            ),
            "{md}"
        );
        assert!(md.contains("\n4. **Report and restart once.**"), "{md}");
        assert!(md.contains("installed from step 3,"), "{md}");
        assert!(
            md.contains(r#"{"hamster-acme":{"url":"https://acme.tryhamster.dev/mcp"}}"#),
            "{md}"
        );
        assert!(md.contains("claude --version"), "{md}");
        assert!(md.contains("codex --version"), "{md}");
        assert!(md.contains("cursor --version"), "{md}");
        assert!(md.contains("agy --version"), "{md}");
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
            6,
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

    fn guide_kit() -> AgentKitGuide<'static> {
        AgentKitGuide {
            version: "dev+deadbeef",
            bundle_url: "https://acme.tryhamster.dev/agent-kit/dev+deadbeef/agent-kit.tar.gz",
            sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            min_claude_code: "2.1.0",
            min_codex: "0.163.0",
            min_cursor: "2.0.0",
            min_antigravity: "1.0.0",
            min_capy: None,
        }
    }

    #[test]
    fn a_named_client_gets_its_own_steps_and_an_unknown_one_the_supported_list() {
        let url = "https://theburn.tryhamster.dev/mcp";
        let capy = connect_guide_markdown(url, &guide_kit(), GuideFor::from_query(Some("capy")));
        assert!(
            capy.starts_with("# Connect Capy to Hamster: give this agent Hamster tools, then make this checkout's coding sessions Hamster participants\n"),
            "{capy}"
        );
        assert!(
            capy.contains("install --client capy --url https://theburn.tryhamster.dev/mcp"),
            "{capy}"
        );
        assert!(!capy.contains("### Codex"), "{capy}");
        assert!(!capy.contains("Check the client"), "{capy}");
        assert!(
            capy.contains("\n1. **Download and verify the kit.**"),
            "{capy}"
        );
        assert!(capy.contains("installed from step 2,"), "{capy}");
        assert_eq!(capy.matches("Restart:").count(), 1, "{capy}");
        for other in CODING_CLIENTS.iter().filter(|c| **c != "capy") {
            assert!(
                capy.contains(&format!("`?client={other}`")),
                "{other}: {capy}"
            );
        }
        assert!(!capy.contains("`?client=capy`"), "{capy}");

        let unknown =
            connect_guide_markdown(url, &guide_kit(), GuideFor::from_query(Some("windsurf<x>")));
        assert!(unknown.starts_with("# Connect to Hamster: give this agent Hamster tools\n"));
        assert!(
            unknown.contains("does not support a client named `windsurfx`"),
            "{unknown}"
        );
        assert!(
            unknown.contains("at `https://theburn.tryhamster.dev/mcp`"),
            "{unknown}"
        );
        for other in CODING_CLIENTS {
            assert!(
                unknown.contains(&format!("`?client={other}`")),
                "{other}: {unknown}"
            );
        }
        assert!(!unknown.contains("hooks.py install"), "{unknown}");

        let chat = connect_guide_markdown(url, &guide_kit(), GuideFor::from_query(Some("chatgpt")));
        assert!(chat.starts_with("# Connect ChatGPT to Hamster: give this agent Hamster tools\n"));
        assert!(!chat.contains("hooks.py install"), "{chat}");
    }

    #[test]
    fn client_names_map_to_supported_clients() {
        for (name, want) in [
            ("claude-code", Some("claude-code")),
            ("Claude Code", Some("claude-code")),
            ("capy", Some("capy")),
            ("Capy Captain", Some("capy")),
            ("omp-coding-agent", Some("omp")),
            ("omp", Some("omp")),
            ("oh-my-pi", Some("omp")),
            ("codex-mcp-client", Some("codex")),
            ("cursor-vscode", Some("cursor")),
            ("antigravity", Some("antigravity")),
            ("claude-ai", Some("claude")),
            ("openai-mcp", Some("chatgpt")),
            ("grok-bot", Some("grok-bot")),
            ("windsurf", None),
            ("", None),
        ] {
            assert_eq!(client_from_name(name), want, "{name}");
        }
    }
}

//! `read agent-kit[?client=claude-code|codex|cursor|antigravity|capy|grok-bot]`: the manifest plus the steps a person's
//! own agent runs to install, update, remove and check the kit for one client. The steps live
//! here, on the instance that serves the kit, so they always describe the kit this instance
//! serves; the account MCP only decides when to offer them.
//!
//! `grok-bot` is a coordinator, not a coder (decision `grok-bots-coordinate-local-coding-agents`):
//! its steps add the coordinator skill to Grok Bot itself and set up a coder client on the
//! person's computer through Grok Bot's access to it.

use serde_json::{Value, json};

use super::Kit;
use crate::{AppState, error::AppResult};

pub const READ: &str = "agent_kit.get";
pub const DECLINE: &str = "agent_kit.decline";
pub(super) const HOME: &str = "~/.hamster-oss/agent-kit";
const GROK_BOT: &str = "grok-bot";

pub async fn decline(
    state: &AppState,
    grant: &studio_identity::agent_access::Grant,
) -> AppResult<Value> {
    let declined = studio_identity::agent_access::decline_agent_kit(state, grant.id).await?;
    let summary = if declined {
        "Saved: this connection will not offer the agent kit again. The person can still ask to set it up any time."
    } else {
        "This connection is no longer active (expired or revoked), so no opt-out was recorded."
    };
    Ok(json!({
        "declined": declined,
        "connectionId": grant.id,
        "summary": summary,
    }))
}

pub fn read(state: &AppState, args: &Value) -> AppResult<Value> {
    let kit = super::kit(state);
    let client = match args["client"].as_str().map(str::trim) {
        None | Some("") => None,
        Some(client @ ("claude-code" | "codex" | "cursor" | "antigravity" | "capy" | GROK_BOT)) => {
            Some(client)
        }
        Some(other) => return Ok(unsupported(kit, other)),
    };
    Ok(match client {
        Some(GROK_BOT) => super::coordinator::result(kit),
        client => result(kit, client),
    })
}

/// A client the kit does not know: the supported list and the plain MCP address, which any
/// MCP client can use with the tools only.
fn unsupported(kit: &Kit, client: &str) -> Value {
    let client: String = client
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(40)
        .collect();
    let supported = studio_core::agent_connect::CODING_CLIENTS;
    json!({
        "client": client,
        "supported": supported,
        "coordinators": [GROK_BOT],
        "mcpUrl": kit.instance.mcp_url,
        "requirements": requirements(),
        "guidance": format!(
            "The agent kit has no client named {client:?}. It supports {} (and grok-bot as a coordinator): read agent-kit?client=<one of them>. Any other MCP client still has every Hamster tool at {} with the tools only; it just has no skill or session hooks.",
            supported.join(", "),
            kit.instance.mcp_url
        ),
    })
}

pub(super) fn result(kit: &Kit, client: Option<&str>) -> Value {
    let mut out = kit.manifest();
    let steps = match client {
        Some(client) => client_steps(kit, client),
        None => json!({
            "claude-code": client_steps(kit, "claude-code"),
            "codex": client_steps(kit, "codex"),
            "cursor": client_steps(kit, "cursor"),
            "antigravity": client_steps(kit, "antigravity"),
            "capy": client_steps(kit, "capy"),
        }),
    };
    out["client"] = json!(client);
    if client.is_none() {
        out["coordinator"] = json!(
            "Grok Bot desktop coordinates coding agents and never codes: it reads agent-kit?client=grok-bot."
        );
    }
    out["folder"] = json!(format!("{HOME}/{}", kit.version));
    out["requirements"] = requirements();
    out["supported"] = json!(studio_core::agent_connect::CODING_CLIENTS);
    out["steps"] = steps;
    out["guidance"] = json!(format!(
        "Run one step at a time and tell the person what each step does in plain words. \
         When the person asked for setup (for example by pasting the connect prompt), or the kit \
         is already installed on this machine (an update, or this instance added to it), do not \
         ask for permission: run the steps and say afterward what was set up. Ask once, before \
         anything is written, only for a first install the person did not ask for (offered from \
         read /); write nothing before a yes, and once they agree, do not ask again. \
         Use install on a machine without the kit, update when the kit is older than {version}, \
         uninstall to remove it, and doctor to check it. If kit {version} is already installed \
         (for example from /connect.md in Session 1), do not reinstall it or ask for another \
         restart: run only the authenticated finish steps (save the repository list with \
         read source and hooks.py repos, record hooks.py signed-in, run git ls-remote when a \
         repository has a cloneUrl, and offer updates if read updates returns a suggestion). \
         Never show internal check names, raw JSON fields, or script flags to the person (such as \
         doctor, ok: false, client_setup.plugin: false, or hooks.py flags); translate any \
         remaining action into plain English (for example, \"Start a new Claude Code session to \
         load the plugin and sign in via /mcp.\"). When one step fails, say what failed in plain \
         English and the one thing the person can do, then stop for that client.",
        version = kit.version
    ));
    out
}

/// The MCP server name a client adds for this instance: `hamster-<instance>`, as the account
/// MCP's connect steps name it. A client finds its server by address, never by name, so a
/// server added under an earlier name (kits before this one used `supabuild-<instance>`)
/// keeps working and is never added twice.
pub(super) fn server_name(instance: &str) -> String {
    studio_core::agent_connect::server_name(instance)
}

/// `claude-code` → (the hooks' `--client`, the label, the version command, the minimum key).
fn client_parts(client: &str) -> (&'static str, &'static str, &'static str, &'static str) {
    match client {
        "codex" => ("codex", "Codex", "codex --version", "codex"),
        "cursor" => ("cursor", "Cursor", "cursor --version", "cursor"),
        "antigravity" => ("antigravity", "Antigravity", "agy --version", "antigravity"),
        "capy" => ("capy", "Capy", "capy dock version", "capy"),
        _ => ("claude", "Claude Code", "claude --version", "claudeCode"),
    }
}

fn client_steps(kit: &Kit, client: &str) -> Value {
    let (flag, label, version_command, minimum_key) = client_parts(client);
    let manifest = kit.manifest();
    let minimum = manifest["minimumClient"][minimum_key]
        .as_str()
        .unwrap_or("0")
        .to_owned();
    let version = &kit.version;
    let folder = format!("{HOME}/{version}");
    let mcp_url = &kit.instance.mcp_url;
    let server = server_name(&kit.instance.name);
    let hooks = format!("python3 {HOME}/current/scripts/hooks.py");
    let fetch =
        studio_core::agent_connect::kit_fetch_command(&kit.bundle_url(), &kit.sha256, &folder);
    let install = studio_core::agent_connect::kit_install_command(&folder, flag, mcp_url);
    let writes = match flag {
        "codex" => format!(
            "{HOME}, ~/.agents/skills/hamster-oss and the four Hamster OSS hooks in ~/.codex/hooks.json"
        ),
        "cursor" => format!(
            "{HOME}, ~/.cursor/skills/hamster-oss and the three Hamster OSS hooks in ~/.cursor/hooks.json"
        ),
        "antigravity" => format!(
            "{HOME}, ~/.gemini/config/skills/hamster-oss and the five Hamster OSS hooks in ~/.gemini/config/hooks.json"
        ),
        "capy" => format!(
            "{HOME} and the Capy plugin (skill and native TypeScript hooks) in ~/.capy/plugins/hamster-oss"
        ),
        _ => format!("{HOME} and the Claude Code plugin hamster-oss"),
    };
    let origin = &kit.instance.origin;
    let writes = format!(
        "{writes}, and a Git sign-in helper scoped only to {origin}/git (GitHub and other Git remotes are untouched)"
    );
    let mcp = if flag == "codex" {
        let cmd = studio_core::agent_connect::codex_command(&server, mcp_url);
        format!(
            "When `codex mcp list` has no server with {mcp_url}, run `{cmd}`: it starts the sign-in itself and waits, so give the person its link to approve in the browser. Run `codex mcp login {server}` only when the add did not start a sign-in. A server already set up for {mcp_url} under any other name stays as it is."
        )
    } else if flag == "cursor" {
        format!(
            "When ~/.cursor/mcp.json has no server with {mcp_url}, add {{\"{server}\": {{\"url\": \"{mcp_url}\"}}}} under mcpServers; the person then signs in from Cursor's MCP settings. A server already set up for {mcp_url} under any other name stays as it is."
        )
    } else if flag == "antigravity" {
        format!(
            "When Antigravity's MCP servers (Manage MCP servers, ~/.gemini/config/mcp_config.json) have none with {mcp_url}, add {{\"{server}\": {{\"url\": \"{mcp_url}\"}}}} under mcpServers; the person then signs in from Antigravity. A server already set up for {mcp_url} under any other name stays as it is."
        )
    } else if flag == "capy" {
        let repository = studio_core::agent_connect::CAPY_PLUGIN_REPOSITORY;
        format!(
            "When Capy has no MCP server with {mcp_url}, add one in Capy Settings → MCP & plugins: a Streamable HTTP server named {server} with the URL {mcp_url} (or paste {{\"{server}\": {{\"url\": \"{mcp_url}\"}}}} under Advanced), then click Connect to sign in. A server already set up for {mcp_url} under any other name stays as it is. Then, in any Capy thread, add the Hamster OSS plugin from its repository {repository} (the skill and the native TypeScript hooks; it names no instance, and its hooks run the kit installed above)."
        )
    } else {
        let cmd = studio_core::agent_connect::claude_code_command(&server, mcp_url);
        format!(
            "When `claude mcp list` has no server with {mcp_url}, run `{cmd}`; the person then signs in from /mcp in Claude Code. A server already set up for {mcp_url} under any other name stays as it is."
        )
    };
    let session = if flag == "cursor" || flag == "antigravity" || flag == "capy" {
        "Ask the person to open a new agent chat in a checkout of one of the project's repositories and ask: Read my Hamster instance root and tell me how many teammate messages wait."
    } else if flag == "codex" {
        "codex exec \"Read my Hamster instance root and tell me how many teammate messages wait.\""
    } else {
        "claude -p \"Read my Hamster instance root and tell me how many teammate messages wait.\" --allowedTools 'mcp__<server name>__read'"
    };
    let restart = if flag == "codex" {
        "Ask the person to start a new Codex session and approve the four Hamster OSS hooks in /hooks once."
    } else if flag == "cursor" {
        "Ask the person to restart Cursor, so its hooks and the skill load."
    } else if flag == "antigravity" {
        "Ask the person to restart Antigravity, so its hooks and the skill load."
    } else if flag == "capy" {
        "Ask the person to approve the plugin's hooks for this device in Capy Settings → Devices → Plugin hooks, then start a new Capy thread."
    } else {
        "Ask the person to start a new Claude Code session, so the plugin loads."
    };
    // The hooks' command names the kit's `current` folder, so Codex keeps them approved.
    let reload = if flag == "codex" {
        "Ask the person to start a new Codex session. The hooks stay approved: their command does not change."
    } else {
        restart
    };
    // Cursor, Antigravity and Capy run without their optional shell command on PATH.
    let missing = if flag == "cursor" || flag == "antigravity" || flag == "capy" {
        format!("When the command is not found, go on: {label} runs without its shell command.")
    } else {
        format!("When it is not found, say {label} must be installed first and stop for {label}.")
    };
    let check = step(
        "Check the client",
        Some(version_command),
        &format!(
            "{label} must be version {minimum} or newer. When it is older, say so and stop for {label}. {missing}"
        ),
    );
    json!({
        "install": [
            check,
            step("Confirm with the person", None, &format!(
                "Only for a first install the person did not ask for (offered from read /): ask once, in one message, before anything is written: set up the Hamster OSS agent kit for {label}, which writes {writes}. Write nothing before a yes, and do not ask again once they say yes. Skip this step when the person asked for setup, and say what was set up in the report."
            )),
            step("Download and check the kit", Some(&fetch), &format!(
                "Downloads kit {version}, checks it against the sha256 this instance serves and unpacks it to {folder}. Stop when the check fails."
            )),
            step("Install it", Some(&install), &format!(
                "Points {HOME}/current at this version, installs the skill and the session hooks for {label}, and points Git's credential helper for {origin}/git at the kit. The result is JSON; it must have no failed step, and its git.ok must be true."
            )),
            step("Connect this instance", None, &mcp),
            step("Save the repository list", Some(&format!("{hooks} repos --client {flag} --url {mcp_url}")), &format!(
                "Call read source, and pass that result as JSON on stdin to this command. Then run `{hooks} signed-in --client {flag} --url {mcp_url}`. The hooks speak only in these repositories. It keeps each Our Git repository's cloneUrl, where the person clones and pushes it."
            )),
            step("Sign Git in", None, &format!(
                "When read source gives a repository a cloneUrl (the project keeps its code in Our Git), tell the person a browser tab opens once to approve Git access, then run `git ls-remote <cloneUrl>` for one of them. The person approves on {origin}; the kit keeps the 30-day Git token in the system keychain. Never ask for a token in the chat and never put one in an address. Skip this step when no repository has a cloneUrl."
            )),
            step("Check the install", Some(&format!("{hooks} doctor --client {flag} --url {mcp_url}")), "Its ok must be true. It also says whether the current checkout is switched on, and its git entry says whether Git is signed in (state ok). Never quote doctor, raw JSON fields (like ok: false or client_setup.plugin: false), or hooks.py flags to the person; translate any remaining action into plain English (for example, \"Start a new Claude Code session to load the plugin and sign in via /mcp.\")."),
            step("Try one session", Some(session), &format!(
                "Run it in a checkout of one of the project's repositories, with <server name> the name `claude mcp list` or `codex mcp list` gives this instance: a session without a person cannot approve its read. It passes when the answer gives the message count. {restart}"
            )),
            step("Report", None, &format!(
                "Tell the person in one plain-English message: kit {version} is installed for {label} (it wrote {writes}), which repositories it is on in, the test session's answer, any single remaining user action in plain English (for example, \"Start a new {label} session to load the plugin and sign in via /mcp.\"), and how to turn it off: a file named off in the checkout's .hamster-oss folder for one repository, HAMSTER_OSS_LOCAL_DEV=off for all of them, or uninstall. Never mention doctor, raw JSON fields (such as ok: false or client_setup.plugin: false), or raw hooks.py flags."
            )),
            step("Offer updates", None,
                "Call read updates. Only when it returns a suggestion (the person has nowhere for updates yet and did not decline), ask its question once and follow it, ending with its test round trip. A no is recorded there, so it is never asked again."
            ),
        ],
        "update": [
            check,
            step("Download and check the kit", Some(&fetch), &format!(
                "Unpacks kit {version} next to the installed one, in {folder}."
            )),
            step("Install it", Some(&install), &format!(
                "Moves {HOME}/current to {version} and updates the skill and hooks for {label}. It keeps the version before and removes older ones."
            )),
            step("Check the install", Some(&format!("{hooks} doctor --client {flag} --url {mcp_url}")), &format!("Its kit version must be {version}. {reload}")),
            step("Report", None, &format!(
                "The kit was already installed, so the update runs without asking. Tell the person in one plain line that the Hamster OSS agent kit for {label} is now {version}."
            )),
        ],
        "uninstall": [
            step("Confirm with the person", None, &format!(
                "Ask once: remove the Hamster OSS agent kit from {label}. The connection to this instance stays."
            )),
            step("Remove it", Some(&format!("{hooks} uninstall --client {flag}")), &format!(
                "Removes the skill and the kit's hooks from {label}. When no other client uses the kit, it also revokes this machine's Git token, forgets it and removes the Git sign-in helper for {origin}/git; then also remove {HOME}."
            )),
        ],
        "doctor": [
            step("Check the install", Some(&format!("{hooks} doctor --client {flag} --url {mcp_url}")), &format!(
                "Reports the installed kit version, the {label} setup, the instances and repositories the hooks know, whether the current checkout is switched on, and for each instance under git: whether the Git helper is configured, whether a live Git token is stored (expiresAt), and whether `git ls-remote` of one repository works. It never opens the browser or pushes. Never surface internal check names, raw JSON fields, or script flags (such as doctor, ok: false, client_setup.plugin: false, or hooks.py flags) to the person: translate any remaining setup or Git action into plain English (for example, \"Start a new {label} session to load the plugin and sign in via /mcp.\"). When ok is false, or the kit version is older than {version}, follow update; when the kit is missing, follow install."
            )),
        ],
    })
}

/// Which pieces of a connect are required, and what the agent loses without each.
pub(crate) fn requirements() -> Value {
    studio_core::agent_connect::LAYERS
        .iter()
        .map(|layer| {
            json!({
                "id": layer.id,
                "name": layer.name,
                "required": layer.required,
                "without": layer.without,
            })
        })
        .collect()
}

pub(super) fn step(name: &str, run: Option<&str>, detail: &str) -> Value {
    match run {
        Some(run) => json!({"step": name, "run": run, "detail": detail}),
        None => json!({"step": name, "detail": detail}),
    }
}

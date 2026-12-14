//! `read setup[?client=<client>][&kit=<installed version>|none][&remote=<url>,<url>]`: the whole
//! connect, layer by layer, as the server sees it, with the one next action. It is also the
//! verify call: one line per layer, pass or fail. The server cannot see the person's machine,
//! so the agent passes what only the machine knows: the kit version `hooks.py check` reports
//! and the checkout's Git remotes. Without them those layers read `unknown` and say how to
//! find out.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use studio_core::agent_connect::{
    self, CHAT_CLIENTS, CODING_CLIENTS, KIND_PARTICIPANTS, KIND_TOOLS, LAYERS, Layer,
};

use super::{Kit, steps::HOME};

pub const READ: &str = "agent_kit.setup";

/// How the client was told apart, most specific first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientFrom {
    /// `?client=` on the call.
    Query,
    /// This request's MCP `clientInfo.name`.
    ClientInfo,
    /// `clientInfo.name` from this connection's `initialize`.
    Initialize,
    /// The OAuth client this connection signed in with.
    OAuth,
    Unknown,
}

impl ClientFrom {
    fn as_str(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::ClientInfo => "clientInfo",
            Self::Initialize => "initialize",
            Self::OAuth => "oauth",
            Self::Unknown => "unknown",
        }
    }
}

/// What the server knows about the caller, gathered by the MCP server.
pub struct Inputs<'a> {
    /// The raw client name, and how it was found.
    pub client: Option<(String, ClientFrom)>,
    /// `kit=`: the installed kit version, or `none`.
    pub kit: Option<&'a str>,
    /// `remote=`: the checkout's Git remote URLs.
    pub remotes: Vec<String>,
    pub expires_at: Option<DateTime<Utc>>,
    /// Whether the sign-in ends soon enough that `read /` warns about it.
    pub ends_soon: bool,
    /// `read source`'s repositories, each with `fullName`, `provider` and `cloneUrl`.
    pub repositories: Option<Vec<Value>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Pass,
    Fail,
    Unknown,
    Skip,
}

impl State {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Unknown => "unknown",
            Self::Skip => "skip",
        }
    }
}

struct Row {
    layer: Layer,
    state: State,
    detail: String,
    next: String,
}

fn layer(id: &str) -> Layer {
    *LAYERS
        .iter()
        .find(|layer| layer.id == id)
        .expect("a known setup layer")
}

fn row(id: &str, state: State, detail: impl Into<String>, next: impl Into<String>) -> Row {
    Row {
        layer: layer(id),
        state,
        detail: detail.into(),
        next: next.into(),
    }
}

/// `(host, owner/name)` of a Git remote, lowercase and without `.git`, as `hooks.py`'s
/// `remote_key` reads it: an HTTP(S) remote keeps a port that is not the default.
fn remote_key(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
        let (authority, path) = rest.split_once('/')?;
        let host = match authority.rsplit_once(':') {
            Some((h, port))
                if (scheme.eq_ignore_ascii_case("https") && port == "443")
                    || (scheme.eq_ignore_ascii_case("http") && port == "80") =>
            {
                h.to_owned()
            }
            _ => authority.to_owned(),
        };
        (host, path.to_owned())
    } else {
        let rest = url.split_once('@').map_or(url, |(_, r)| r);
        let (host, path) = rest.split_once(':')?;
        (host.to_owned(), path.to_owned())
    };
    let path = path.trim_matches('/').to_ascii_lowercase();
    let path = path.strip_suffix(".git").unwrap_or(&path).to_owned();
    (!host.is_empty() && !path.is_empty()).then(|| (host.to_ascii_lowercase(), path))
}

/// The remotes a project repository is reached at, and the clone URL to give a person.
fn repository_remotes(repository: &Value) -> (Vec<(String, String)>, Option<String>) {
    let full = repository["fullName"].as_str().unwrap_or_default();
    let clone = repository["cloneUrl"].as_str().map(str::to_owned);
    let mut keys: Vec<_> = clone.as_deref().and_then(remote_key).into_iter().collect();
    if repository["provider"] == "github" && !full.is_empty() {
        keys.push(("github.com".to_owned(), full.to_ascii_lowercase()));
    }
    let clone = clone.or_else(|| {
        (repository["provider"] == "github" && !full.is_empty())
            .then(|| format!("https://github.com/{full}"))
    });
    (keys, clone)
}

/// Whether the hooks would speak in a checkout with these remotes, and why, in plain words.
fn checkout(remotes: &[String], repositories: Option<&[Value]>, mcp_url: &str) -> Value {
    if remotes.is_empty() {
        return json!({
            "hooks": "unknown",
            "summary": "Check silently whether the hooks are active here: read setup?remote=<the output of git remote get-url origin>.",
        });
    }
    let Some(repositories) = repositories else {
        return json!({
            "remotes": remotes,
            "hooks": "unknown",
            "summary": "The project's repositories could not be read just now. Call again shortly.",
        });
    };
    let found: Vec<(String, String)> = remotes.iter().filter_map(|r| remote_key(r)).collect();
    let mut activate = Vec::new();
    for repository in repositories {
        let (keys, clone) = repository_remotes(repository);
        if keys.iter().any(|key| found.contains(key)) {
            let name = repository["fullName"]
                .as_str()
                .unwrap_or("a project repository");
            return json!({
                "remotes": remotes,
                "hooks": "active",
                "repository": name,
                "summary": format!(
                    "The hooks are active in this checkout: its remote is the project repository {name}, once the kit's repository list is saved (hooks.py repos --url {mcp_url})."
                ),
            });
        }
        activate.extend(clone);
    }
    let summary = match activate.first() {
        Some(first) => format!(
            "The hooks are dormant in this checkout: none of its remotes is one of the project's repositories. Work in a clone of {first}{} to make its coding sessions Hamster participants, or add a .hamster-oss/on file here.",
            if activate.len() > 1 {
                format!(" (or one of {} more)", activate.len() - 1)
            } else {
                String::new()
            }
        ),
        None => "The hooks are dormant in this checkout: the project has no repository yet. Connect one first (read source).".to_owned(),
    };
    json!({
        "remotes": remotes,
        "hooks": "dormant",
        "why": "no remote of this checkout is a project repository",
        "activateWith": activate,
        "summary": summary,
    })
}

/// All setup paths use the same local access states to decide whether to prompt.
pub(crate) fn approval_step(clone: &str) -> String {
    format!(
        "Only for not_signed_in, expired or revoked, tell the person to approve Git access in the browser. Then run `git ls-remote {clone}`. Otherwise say nothing about Git."
    )
}

/// The setup result. Pure: the MCP server gathers [`Inputs`].
pub fn result(kit: &Kit, inputs: &Inputs<'_>) -> Value {
    let mcp_url = &kit.instance.mcp_url;
    let server = agent_connect::server_name(&kit.instance.name);
    let version = &kit.version;
    let detected = inputs
        .client
        .as_ref()
        .and_then(|(name, _)| agent_connect::client_from_name(name));
    let coding = detected.filter(|c| CODING_CLIENTS.contains(c));
    let chat = detected.filter(|c| CHAT_CLIENTS.contains(c));
    let flag = coding.map(|c| if c == "claude-code" { "claude" } else { c });
    let hooks = format!("python3 {HOME}/current/scripts/hooks.py");
    let client_arg = coding.unwrap_or("<client>");
    let kit_steps = format!("read agent-kit?client={client_arg}");
    let mut rows = vec![row(
        "mcp",
        State::Pass,
        format!("This call reached {server} at {mcp_url}."),
        "",
    )];
    rows.push(match inputs.expires_at {
        Some(at) if inputs.ends_soon => row(
            "auth",
            State::Pass,
            format!(
                "Signed in until {}: that is soon, and a sign-in does not renew.",
                at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
            "Offer to sign in again before it ends.",
        ),
        Some(at) => row(
            "auth",
            State::Pass,
            format!(
                "Signed in until {}.",
                at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
            "",
        ),
        None => row("auth", State::Pass, "Signed in.", ""),
    });
    let local = |id: &str, state: State, detail: String, next: String| row(id, state, detail, next);
    if let Some(chat) = chat {
        let label = agent_connect::client_label(chat);
        for id in ["kit", "skill", "hooks"] {
            rows.push(local(
                id,
                State::Skip,
                format!("{label} is a chat client with no shell: it uses the tools only."),
                String::new(),
            ));
        }
    } else {
        let check = format!(
            "Run `{hooks} check --client {client_arg} --url {mcp_url} --version {version}` and call read setup again with kit=<its installedVersion, or none>."
        );
        let kit_row = match (coding, inputs.kit.map(str::trim)) {
            (None, _) => local(
                "kit",
                State::Unknown,
                format!(
                    "This client is not one the kit supports, or it did not say which it is. Supported: {}.",
                    CODING_CLIENTS.join(", ")
                ),
                "Call read setup?client=<your client> with one of the supported clients; any other client keeps the tools only.".to_owned(),
            ),
            (Some(_), None | Some("")) => local(
                "kit",
                State::Unknown,
                format!("The instance serves kit {version}; this call did not say which one is installed."),
                check.clone(),
            ),
            (Some(_), Some("none")) => local(
                "kit",
                State::Fail,
                "The kit is not installed on this machine.".to_owned(),
                format!("Follow the install steps of {kit_steps}."),
            ),
            (Some(_), Some(have)) if have == version => local(
                "kit",
                State::Pass,
                format!("Kit {version} is installed, the version this instance serves."),
                String::new(),
            ),
            (Some(_), Some(have)) => local(
                "kit",
                State::Fail,
                format!("Kit {have} is installed; this instance serves {version}."),
                format!("Follow the update steps of {kit_steps}; it runs without asking."),
            ),
        };
        let kit_state = kit_row.state;
        rows.push(kit_row);
        let (skill, hook) = match (flag, kit_state) {
            (Some("capy"), State::Pass) => {
                let next = format!(
                    "If the session hook already ran, this step is complete. Otherwise check `{hooks} doctor --client capy --url {mcp_url}` silently. Only if the plugin is missing, follow the Capy plugin steps in {kit_steps}. To approve hooks, use Settings → Devices → Plugin hooks."
                );
                (
                    local("skill", State::Unknown, "Capy loads the skill from the Hamster OSS plugin.".to_owned(), next.clone()),
                    local("hooks", State::Unknown, "Capy runs the hooks from the Hamster OSS plugin once approved on this device.".to_owned(), next),
                )
            }
            (Some(_), State::Pass) => (
                local(
                    "skill",
                    State::Pass,
                    "Installed with the kit.".to_owned(),
                    String::new(),
                ),
                local(
                    "hooks",
                    State::Pass,
                    "Installed with the kit; a new session loads them.".to_owned(),
                    String::new(),
                ),
            ),
            _ => (
                local(
                    "skill",
                    State::Unknown,
                    "Comes with the kit.".to_owned(),
                    "Set up the kit first.".to_owned(),
                ),
                local(
                    "hooks",
                    State::Unknown,
                    "Come with the kit.".to_owned(),
                    "Set up the kit first.".to_owned(),
                ),
            ),
        };
        rows.push(skill);
        rows.push(hook);
    }
    let repositories = inputs.repositories.as_deref();
    rows.push(match repositories {
        None => row("repos", State::Unknown, "The project's repositories could not be read just now.", "Call again shortly."),
        Some([]) => row("repos", State::Fail, "The project has no repository yet, so the hooks have nowhere to speak.", "Connect a repository: read source and follow it."),
        Some(list) => {
            let names: Vec<&str> = list.iter().filter_map(|r| r["fullName"].as_str()).collect();
            let next = if chat.is_some() {
                String::new()
            } else {
                format!("Save the list on this machine: read source, and pass that result as JSON on stdin to `{hooks} repos --client {client_arg} --url {mcp_url}`.")
            };
            row("repos", State::Pass, format!("The project's repositories: {}.", names.join(", ")), next)
        }
    });
    // The instance knows the provider. Only the local kit knows if approval is due.
    let builtin = repositories
        .unwrap_or_default()
        .iter()
        .filter(|r| r["provider"] == "our_git")
        .find_map(|r| r["cloneUrl"].as_str());
    if let (Some(clone), Some(flag)) = (builtin, flag) {
        rows.push(row(
            "git",
            State::Unknown,
            "Check Built-in Git access silently on this machine.",
            format!(
                "Run `{hooks} doctor --client {flag} --url {mcp_url}`. {}",
                approval_step(clone)
            ),
        ));
    }
    let here = if chat.is_some() {
        json!({"hooks": "none", "summary": "A chat client has no checkout."})
    } else {
        checkout(&inputs.remotes, repositories, mcp_url)
    };
    // Failures first, then pieces of the setup itself, then the checkout, and the Git
    // sign-in last: only the local kit knows its state on a Built-in Git project,
    // so it must not hide a dormant checkout or a missing remote.
    let unknown = |git: bool| {
        rows.iter()
            .find(|r| {
                r.state == State::Unknown && !r.next.is_empty() && (r.layer.id == "git") == git
            })
            .map(|r| r.next.clone())
    };
    let checkout_next = (here["hooks"] == "dormant" || here["hooks"] == "unknown")
        .then(|| here["summary"].as_str().unwrap_or_default().to_owned());
    let next_action = rows
        .iter()
        .find(|r| r.state == State::Fail && r.layer.required)
        .or_else(|| rows.iter().find(|r| r.state == State::Fail))
        .map(|r| r.next.clone())
        .or_else(|| unknown(false))
        .or(checkout_next)
        .or_else(|| unknown(true))
        .unwrap_or_else(|| "Nothing: every piece is set up.".to_owned());
    // A participant: the kit, skill and hooks are in place and the checkout is a project
    // repository. The local kit checks the sign-in.
    let participants = coding.is_some()
        && rows
            .iter()
            .filter(|r| matches!(r.layer.id, "kit" | "skill" | "hooks" | "repos"))
            .all(|r| r.state == State::Pass)
        && here["hooks"] == "active";
    let kind = if chat.is_some() || coding.is_none() {
        format!("This connect is to {KIND_TOOLS}: it has them.")
    } else if participants {
        format!("This connect is to {KIND_TOOLS} and to {KIND_PARTICIPANTS}: both are set up.")
    } else {
        format!(
            "This connect is to {KIND_TOOLS}, which it has; the optional part, to {KIND_PARTICIPANTS}, is not finished."
        )
    };
    let lines: Vec<String> = rows
        .iter()
        .map(|r| {
            let needed = if r.layer.required {
                "required"
            } else {
                "optional"
            };
            let then = if r.next.is_empty() || r.state == State::Pass {
                String::new()
            } else {
                format!(" Next: {}", r.next)
            };
            format!(
                "{} ({needed}): {}. {}{then}",
                r.layer.name,
                r.state.as_str(),
                r.detail
            )
        })
        .collect();
    let (client_name, from) = match &inputs.client {
        Some((name, from)) => (Some(name.as_str()), *from),
        None => (None, ClientFrom::Unknown),
    };
    json!({
        "kind": kind,
        "client": detected,
        "clientName": client_name,
        "clientFrom": from.as_str(),
        "supported": CODING_CLIENTS,
        "mcpUrl": mcp_url,
        "kitVersion": version,
        "steps": rows.iter().map(|r| json!({
            "id": r.layer.id,
            "name": r.layer.name,
            "required": r.layer.required,
            "state": r.state.as_str(),
            "detail": r.detail,
            "nextAction": r.next,
            "without": r.layer.without,
        })).collect::<Vec<_>>(),
        "checkout": here,
        "nextAction": next_action,
        "lines": lines,
        "guidance": "Report the connection and only the action the person needs to take. Run local checks silently. Use the local access check as the final result for browser approval. For other changes, call read setup again to verify. Never show them field names, states or script flags.",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_kit::Instance;

    fn kit() -> Kit {
        Kit::build(
            "dev",
            Instance::from_mcp_url("https://theburn.tryhamster.dev/mcp"),
        )
    }

    fn repos() -> Vec<Value> {
        vec![json!({
            "fullName": "burn/app",
            "provider": "our_git",
            "cloneUrl": "https://theburn.tryhamster.dev/git/burn/app.git",
        })]
    }

    fn inputs<'a>(client: &str, kit: Option<&'a str>, remotes: &[&str]) -> Inputs<'a> {
        Inputs {
            client: Some((client.to_owned(), ClientFrom::ClientInfo)),
            kit,
            remotes: remotes.iter().map(|r| (*r).to_owned()).collect(),
            expires_at: Some("2026-12-30T00:00:00Z".parse().expect("time")),
            ends_soon: false,
            repositories: Some(repos()),
        }
    }

    #[test]
    fn github_clone_does_not_need_instance_git_approval() {
        let kit = kit();
        let remote = "https://github.com/acme/app.git";
        let mut github = inputs("capy", Some(&kit.version), &[remote]);
        github.repositories = Some(vec![json!({
            "fullName": "acme/app", "provider": "github", "cloneUrl": remote,
        })]);
        let out = result(&kit, &github);
        assert_eq!(out["checkout"]["hooks"], "active");
        assert!(
            out["steps"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["id"] != "git")
        );
        assert!(!out["lines"].to_string().to_lowercase().contains("git"));
        assert!(out["nextAction"].as_str().unwrap().contains("Plugin hooks"));
        github.client = Some(("claude-code".to_owned(), ClientFrom::ClientInfo));
        let active = result(&kit, &github);
        assert_eq!(active["nextAction"], "Nothing: every piece is set up.");
        assert!(!active["lines"].to_string().to_lowercase().contains("git"));
        assert!(!out.to_string().contains("Our Git"));
        assert!(!out.to_string().contains("ls-remote"));
    }

    #[test]
    fn mixed_project_checks_only_the_builtin_clone_before_requesting_approval() {
        let kit = kit();
        let remote = "https://github.com/acme/app.git";
        let mut mixed = inputs("codex", Some(&kit.version), &[remote]);
        mixed.repositories.as_mut().unwrap().insert(
            0,
            json!({
                "fullName": "acme/app", "provider": "github", "cloneUrl": remote,
            }),
        );
        let out = result(&kit, &mixed);
        let next = out["nextAction"].as_str().unwrap();
        assert!(next.contains("doctor --client codex"));
        assert!(next.contains("not_signed_in, expired or revoked"));
        assert!(next.contains("git ls-remote https://theburn.tryhamster.dev/git/burn/app.git"));
        assert!(!next.contains(remote));
    }

    #[test]
    fn an_active_checkout_with_the_kit_is_a_participant() {
        let kit = kit();
        let out = result(
            &kit,
            &inputs(
                "claude-code",
                Some(&kit.version),
                &["https://theburn.tryhamster.dev/git/burn/app"],
            ),
        );
        assert_eq!(out["client"], "claude-code");
        assert_eq!(out["checkout"]["hooks"], "active", "{out}");
        assert_eq!(out["checkout"]["repository"], "burn/app");
        let states: Vec<&str> = out["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["state"].as_str().unwrap())
            .collect();
        assert_eq!(
            states,
            ["pass", "pass", "pass", "pass", "pass", "pass", "unknown"]
        );
        assert!(
            out["kind"].as_str().unwrap().contains("both are set up"),
            "{out}"
        );
        assert!(
            out["nextAction"]
                .as_str()
                .unwrap()
                .contains("doctor --client claude --url"),
            "{out}"
        );
        assert_eq!(out["lines"].as_array().unwrap().len(), 7);
        assert_eq!(out["steps"][0]["required"], true);
        assert_eq!(out["steps"][4]["required"], false);
    }

    #[test]
    fn a_dormant_checkout_says_why_and_which_clone_activates_it() {
        let kit = kit();
        let out = result(
            &kit,
            &inputs(
                "capy",
                Some(&kit.version),
                &["git@github.com:someone/else.git"],
            ),
        );
        assert_eq!(out["checkout"]["hooks"], "dormant", "{out}");
        assert_eq!(
            out["checkout"]["activateWith"],
            json!(["https://theburn.tryhamster.dev/git/burn/app.git"])
        );
        assert!(
            out["kind"].as_str().unwrap().contains("is not finished"),
            "{out}"
        );
        // Capy can confirm the plugin locally even though the instance cannot.
        assert!(
            out["steps"][3]["nextAction"]
                .as_str()
                .unwrap()
                .contains("If the session hook already ran, this step is complete")
        );
    }

    #[test]
    fn a_dormant_or_unnamed_checkout_comes_before_the_git_sign_in() {
        let kit = kit();
        let dormant = result(
            &kit,
            &inputs(
                "claude-code",
                Some(&kit.version),
                &["git@github.com:someone/else.git"],
            ),
        );
        assert_eq!(dormant["steps"][6]["state"], "unknown");
        assert_eq!(
            dormant["nextAction"], dormant["checkout"]["summary"],
            "{dormant}"
        );
        assert!(dormant["nextAction"].as_str().unwrap().contains("dormant"));
        let unnamed = result(&kit, &inputs("claude-code", Some(&kit.version), &[]));
        assert!(
            unnamed["nextAction"]
                .as_str()
                .unwrap()
                .contains("read setup?remote="),
            "{unnamed}"
        );
        // Only once the checkout is active does the Git sign-in come up.
        let active = result(
            &kit,
            &inputs(
                "claude-code",
                Some(&kit.version),
                &["https://theburn.tryhamster.dev/git/burn/app"],
            ),
        );
        assert!(
            active["nextAction"]
                .as_str()
                .unwrap()
                .contains("git ls-remote https://theburn.tryhamster.dev/git/burn/app.git")
        );
    }

    #[test]
    fn missing_kit_unknown_client_and_chat_clients() {
        let kit = kit();
        let none = result(&kit, &inputs("capy", Some("none"), &[]));
        assert_eq!(none["steps"][2]["state"], "fail");
        assert_eq!(
            none["nextAction"],
            "Follow the install steps of read agent-kit?client=capy."
        );
        let old = result(&kit, &inputs("codex", Some("old+1"), &[]));
        assert!(
            old["nextAction"].as_str().unwrap().contains("update steps"),
            "{old}"
        );
        let unknown = result(&kit, &inputs("windsurf", None, &[]));
        assert_eq!(unknown["client"], Value::Null);
        assert_eq!(unknown["supported"], json!(CODING_CLIENTS));
        assert!(
            unknown["nextAction"]
                .as_str()
                .unwrap()
                .contains("read setup?client="),
            "{unknown}"
        );
        let chat = result(&kit, &inputs("claude-ai", None, &[]));
        assert_eq!(chat["client"], "claude");
        assert_eq!(chat["steps"][2]["state"], "skip");
        assert!(
            chat["kind"]
                .as_str()
                .unwrap()
                .starts_with("This connect is to give this agent Hamster tools: it has them.")
        );
    }

    #[test]
    fn remotes_compare_like_the_hooks() {
        assert_eq!(
            remote_key("https://user@Theburn.tryhamster.dev:443/git/Burn/App.git"),
            Some((
                "theburn.tryhamster.dev".to_owned(),
                "git/burn/app".to_owned()
            ))
        );
        assert_eq!(
            remote_key("http://127.0.0.1:17310/git/a/b"),
            Some(("127.0.0.1:17310".to_owned(), "git/a/b".to_owned()))
        );
        assert_eq!(
            remote_key("git@github.com:acme/app.git"),
            Some(("github.com".to_owned(), "acme/app".to_owned()))
        );
    }
}

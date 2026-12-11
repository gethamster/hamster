//! Read-only workspace setup help for Chief (`workspace.setup_help`).
//!
//! Returns verified clickable Hamster Settings links and concise setup steps for
//! common workspace configuration topics (Slack, local coding agents / MCP,
//! invitations and project access, models, webhooks, and Source) using the
//! instance's real validated origin and the caller's actual permissions.
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
    system_mcp::links::{self, ProjectSettingsPage, SettingsPage},
};
use serde::Deserialize;
use serde_json::{Value, json};
use studio_core::{PRODUCT_NAME, agent_connect};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    #[serde(default)]
    topic: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MemberPermissions {
    pub can_manage_org: bool,
    pub can_manage_project_access: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgentClient {
    ClaudeCode,
    Codex,
    Cursor,
    Antigravity,
    Capy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Topic {
    Overview,
    Slack,
    AgentKit(Option<AgentClient>),
    Invite,
    Models,
    Webhooks,
    Source,
}

const AVAILABLE_TOPICS: &[&str] = &[
    "slack",
    "agent_kit",
    "claude_code",
    "codex",
    "cursor",
    "antigravity",
    "capy",
    "invite",
    "members",
    "access",
    "models",
    "webhooks",
    "source",
];

fn normalize_topic(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

fn parse_topic(raw: Option<&str>) -> (Topic, Option<String>) {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return (Topic::Overview, None);
    };
    let normalized = normalize_topic(raw);
    let topic = match normalized.as_str() {
        "overview" | "settings" | "all" | "help" => Topic::Overview,
        "slack" | "integrations" | "chat" => Topic::Slack,
        "agent_kit" | "agentkit" | "agents" | "mcp" | "local_agent" | "local_agents" => {
            Topic::AgentKit(None)
        }
        "claude_code" | "claudecode" | "claude" => Topic::AgentKit(Some(AgentClient::ClaudeCode)),
        "codex" => Topic::AgentKit(Some(AgentClient::Codex)),
        "cursor" => Topic::AgentKit(Some(AgentClient::Cursor)),
        "antigravity" | "agy" => Topic::AgentKit(Some(AgentClient::Antigravity)),
        "capy" => Topic::AgentKit(Some(AgentClient::Capy)),
        "invite" | "invites" | "invitations" | "invitation" | "members" | "people" | "access"
        | "roles" | "permissions" => Topic::Invite,
        "models" | "model" | "inference" | "providers" | "provider" | "llm" => Topic::Models,
        "webhooks" | "webhook" | "notifications" | "alerts" => Topic::Webhooks,
        "source" | "github" | "git" | "repositories" | "repos" | "repo" => Topic::Source,
        _ => return (Topic::Overview, Some(raw.to_owned())),
    };
    (topic, None)
}

pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Input = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, or source)."
                .into(),
        )
    })?;
    let can_manage_org = state
        .authz
        .permissions(
            context.actor_id,
            context.organization_id,
            context.organization_id,
            &["manage_org"],
        )
        .await
        .map(|perms| perms.allows("manage_org"))
        .unwrap_or(false);
    let can_manage_project_access = match context.project_id {
        Some(project_id) => state
            .authz
            .permissions(
                context.actor_id,
                context.organization_id,
                project_id,
                &["manage_access"],
            )
            .await
            .map(|perms| perms.allows("manage_access"))
            .unwrap_or(can_manage_org),
        None => can_manage_org,
    };
    build_help(
        state.config.origin(),
        context.project_id,
        input.topic.as_deref(),
        MemberPermissions {
            can_manage_org,
            can_manage_project_access,
        },
    )
}

pub(crate) fn build_help(
    raw_origin: &str,
    project_id: Option<Uuid>,
    raw_topic: Option<&str>,
    perms: MemberPermissions,
) -> AppResult<Value> {
    let origin = links::validated_origin(raw_origin).ok_or_else(|| {
        AppError::Unavailable(format!(
            "{PRODUCT_NAME} does not have a valid public address configured right now."
        ))
    })?;
    let (topic, unknown_topic) = parse_topic(raw_topic);
    let mut payload = match topic {
        Topic::Overview => overview(origin, project_id, perms),
        Topic::Slack => slack_help(origin, perms),
        Topic::AgentKit(client) => agent_kit_help(origin, client),
        Topic::Invite => invite_help(origin, project_id, perms),
        Topic::Models => models_help(origin),
        Topic::Webhooks => webhooks_help(origin),
        Topic::Source => source_help(origin, project_id, perms),
    };
    if let Some(requested) = unknown_topic {
        payload["requestedTopic"] = json!(requested);
        payload["note"] = json!(
            "No dedicated guide matches that topic. Showing the full workspace setup overview instead."
        );
    }
    payload["availableTopics"] = json!(AVAILABLE_TOPICS);
    Ok(payload)
}

fn link_entry(label: &str, url: String, requires_org_admin: bool) -> Value {
    json!({
        "label": label,
        "studioUrl": url,
        "requiresOrgAdmin": requires_org_admin,
    })
}

fn overview(origin: &str, project_id: Option<Uuid>, perms: MemberPermissions) -> Value {
    let mut topics = vec![
        json!({
            "topic": "slack",
            "title": "Connect Slack",
            "studioUrl": links::settings(origin, Some(SettingsPage::OrganizationAgents)),
            "summary": "Connect your organization's Slack workspace so Chief can answer in channels and DMs.",
            "requiresOrgAdmin": true,
            "memberCanConfigure": perms.can_manage_org,
        }),
        json!({
            "topic": "agent_kit",
            "title": "Connect local coding agents (Claude Code, Codex, Cursor, Antigravity)",
            "studioUrl": links::settings(origin, Some(SettingsPage::PersonalAgents)),
            "connectGuideUrl": format!("{origin}/connect.md"),
            "summary": "Connect Claude Code, Codex, Cursor, or Antigravity over MCP and install the Hamster agent kit.",
            "requiresOrgAdmin": false,
            "memberCanConfigure": true,
        }),
        json!({
            "topic": "invite",
            "title": "Invite teammates & manage access",
            "studioUrl": links::settings(origin, Some(SettingsPage::OrganizationPeople)),
            "summary": "Invite people to the workspace and assign organization or project roles.",
            "requiresOrgAdmin": true,
            "memberCanConfigure": perms.can_manage_org,
        }),
        json!({
            "topic": "models",
            "title": "Configure models & inference providers",
            "studioUrl": links::settings(origin, Some(SettingsPage::PersonalInference)),
            "summary": "Connect personal or instance model providers and choose default models.",
            "requiresOrgAdmin": false,
            "memberCanConfigure": true,
        }),
        json!({
            "topic": "webhooks",
            "title": "Configure agent webhooks & notifications",
            "studioUrl": links::settings(origin, Some(SettingsPage::PersonalAgents)),
            "summary": "Add a webhook URL and token on a connected agent and choose notification levels.",
            "requiresOrgAdmin": false,
            "memberCanConfigure": true,
        }),
    ];
    let source_url = match project_id {
        Some(project) => links::project_settings(origin, project, ProjectSettingsPage::Source),
        None => links::settings(origin, Some(SettingsPage::OrganizationSource)),
    };
    topics.push(json!({
        "topic": "source",
        "title": "Connect Source / GitHub repositories",
        "studioUrl": source_url,
        "summary": "Connect GitHub, choose project repositories, or manage Built-in Git.",
        "requiresOrgAdmin": false,
        "memberCanConfigure": true,
    }));
    json!({
        "topic": "overview",
        "title": format!("{PRODUCT_NAME} workspace setup"),
        "studioUrl": links::settings(origin, None),
        "permissions": {
            "canManageOrganization": perms.can_manage_org,
            "canManageProjectAccess": perms.can_manage_project_access,
        },
        "topics": topics,
        "note": "Call workspace_setup_help with a specific topic for step-by-step instructions.",
    })
}

fn slack_help(origin: &str, perms: MemberPermissions) -> Value {
    let org_agents_url = links::settings(origin, Some(SettingsPage::OrganizationAgents));
    let personal_agents_url = links::settings(origin, Some(SettingsPage::PersonalAgents));
    let permission_note = if perms.can_manage_org {
        "You have organization admin access and can connect Slack now."
    } else {
        "Connecting Slack requires an organization admin. Share the link below with an organization admin to finish setup."
    };
    json!({
        "topic": "slack",
        "title": "Connect Slack",
        "studioUrl": org_agents_url,
        "links": [
            link_entry("Settings → Organization → Agents (Slack)", org_agents_url, true),
            link_entry("Settings → Personal → Agents (Slack DMs)", personal_agents_url, false),
        ],
        "requiresOrgAdmin": true,
        "memberCanConfigure": perms.can_manage_org,
        "permissionNote": permission_note,
        "steps": [
            "Open Settings → Organization → Agents using the link above (organization admin required).",
            "Under Slack, start guided setup with a Slack configuration token, or set it up by hand with the app manifest, bot token, and signing secret.",
            "Approve the app in Slack so Chief can answer in channels and direct messages.",
            "Optionally pick a default thread-list channel there, and link your personal Slack DMs in Settings → Personal → Agents."
        ],
    })
}

fn agent_kit_help(origin: &str, client: Option<AgentClient>) -> Value {
    let agents_url = links::settings(origin, Some(SettingsPage::PersonalAgents));
    let mcp_url = format!("{origin}/mcp");
    let connect_guide_url = agent_connect::connect_guide_url(&mcp_url);
    let server = agent_connect::server_name(&agent_connect::instance_name(&mcp_url));
    let claude_cmd = agent_connect::claude_code_command(&server, &mcp_url);
    let codex_cmd = agent_connect::codex_command(&server, &mcp_url);
    let config_entry = agent_connect::antigravity_config_entry(&server, &mcp_url);

    let (title, client_key, primary_step) = match client {
        Some(AgentClient::ClaudeCode) => (
            "Connect Claude Code",
            Some("claude-code"),
            format!(
                "Run `{claude_cmd}` in your terminal (or copy the connect prompt from Settings → Personal → Agents)."
            ),
        ),
        Some(AgentClient::Codex) => (
            "Connect Codex",
            Some("codex"),
            format!(
                "Run `{codex_cmd}` in your terminal (or copy the connect prompt from Settings → Personal → Agents)."
            ),
        ),
        Some(AgentClient::Cursor) => (
            "Connect Cursor",
            Some("cursor"),
            format!(
                "Add the MCP server `{server}` (`{mcp_url}`) to Cursor's `mcpServers` config: `{config_entry}`, or follow the connect guide."
            ),
        ),
        Some(AgentClient::Antigravity) => (
            "Connect Antigravity",
            Some("antigravity"),
            format!(
                "Add the MCP server `{server}` (`{mcp_url}`) to Antigravity's `mcpServers` config: `{config_entry}`, or follow the connect guide."
            ),
        ),
        Some(AgentClient::Capy) => (
            "Connect Capy",
            Some("capy"),
            format!(
                "Add `{mcp_url}` in Capy Settings → MCP & plugins (`{config_entry}` under Advanced), install the agent kit from `{connect_guide_url}?client=capy` (its install names this instance), then add the Hamster OSS plugin in any Capy thread from {}.",
                studio_core::agent_connect::CAPY_PLUGIN_REPOSITORY
            ),
        ),
        None => (
            "Connect local coding agents (Claude Code, Codex, Cursor, Antigravity, Capy)",
            None,
            format!(
                "Add the MCP server `{server}` at `{mcp_url}` — for Claude Code run `{claude_cmd}`; for Codex run `{codex_cmd}`; for Cursor, Antigravity or Capy add `{config_entry}` to `mcpServers`; Capy then adds the Hamster OSS plugin from {}.",
                studio_core::agent_connect::CAPY_PLUGIN_REPOSITORY
            ),
        ),
    };

    json!({
        "topic": "agent_kit",
        "client": client_key,
        "title": title,
        "studioUrl": agents_url,
        "connectGuideUrl": connect_guide_url,
        "mcpServer": {
            "name": server,
            "url": mcp_url,
        },
        "commands": {
            "claudeCode": claude_cmd,
            "codex": codex_cmd,
            "cursorOrAntigravityConfig": config_entry,
        },
        "links": [
            link_entry("Settings → Personal → Agents", agents_url, false),
            link_entry("Connect guide (connect.md)", connect_guide_url, false),
        ],
        "requiresOrgAdmin": false,
        "memberCanConfigure": true,
        "permissionNote": "Any signed-in member can connect their own coding agent. The connection uses your own project permissions.",
        "steps": [
            "Open Settings → Personal → Agents to copy the one-paste connect prompt, or open the connect guide link for full agent-kit steps.",
            primary_step,
            "Sign in when the browser consent prompt opens and choose the projects this agent can access.",
            "Restart your coding agent session once if it installed the Hamster agent-kit hooks, then confirm the connection in your new session."
        ],
    })
}

fn invite_help(origin: &str, project_id: Option<Uuid>, perms: MemberPermissions) -> Value {
    let people_url = links::settings(origin, Some(SettingsPage::OrganizationPeople));
    let project_access_url = project_id
        .map(|project| links::project_settings(origin, project, ProjectSettingsPage::Access));
    let mut page_links = vec![link_entry(
        "Settings → Organization → People (Invitations)",
        people_url.clone(),
        true,
    )];
    if let Some(access_url) = &project_access_url {
        page_links.push(link_entry(
            "Settings → Project → Access (Project roles)",
            access_url.clone(),
            false,
        ));
    }
    let permission_note = if perms.can_manage_org {
        "Chief cannot send invitations directly, but you have organization admin access and can invite teammates in Settings → Organization → People."
    } else if perms.can_manage_project_access {
        "Only an organization admin can invite new people to the workspace in Settings → Organization → People. Once they join, you can grant them roles on this project in Settings → Project → Access."
    } else {
        "Only an organization admin can invite new people to the workspace. Ask an organization admin to open Settings → Organization → People and invite your teammate."
    };
    let access_step = if project_access_url.is_some() {
        "To grant project-specific roles (such as Approver or Git Merge), open Settings → Project → Access using the project access link above."
    } else {
        "To grant project-specific roles (such as Approver or Git Merge), open Settings → Project → Access for that project."
    };
    json!({
        "topic": "invite",
        "title": "Invite teammates & manage access",
        "studioUrl": people_url,
        "projectAccessUrl": project_access_url,
        "links": page_links,
        "requiresOrgAdmin": true,
        "memberCanInvite": perms.can_manage_org,
        "memberCanManageProjectAccess": perms.can_manage_project_access,
        "permissionNote": permission_note,
        "steps": [
            "An organization admin opens Settings → Organization → People, then chooses Invitations → Invite a member.",
            "Enter the teammate's email (and optionally their name). Hamster sends an invitation email, or returns a private 7-day join link when email is not configured.",
            "The teammate opens the link to join the workspace (new members join as Contributor by default).",
            access_step
        ],
    })
}

fn models_help(origin: &str) -> Value {
    let personal_url = links::settings(origin, Some(SettingsPage::PersonalInference));
    let instance_url = links::settings(origin, Some(SettingsPage::InstanceInference));
    json!({
        "topic": "models",
        "title": "Configure models & inference providers",
        "studioUrl": personal_url,
        "links": [
            link_entry("Settings → Personal → Inference", personal_url, false),
            link_entry("Settings → Instance → Inference", instance_url, false),
        ],
        "requiresOrgAdmin": false,
        "memberCanConfigure": true,
        "permissionNote": "Any member can connect personal coding subscriptions or API keys. Workspace-wide provider defaults are managed by an instance administrator.",
        "steps": [
            "Open Settings → Personal → Inference and connect your coding subscription or model provider API key on the Connections tab.",
            "Switch to the Models tab on that same page to choose your default models.",
            "For shared workspace-wide provider keys or defaults, an instance administrator configures Settings → Instance → Inference."
        ],
    })
}

fn webhooks_help(origin: &str) -> Value {
    let agents_url = links::settings(origin, Some(SettingsPage::PersonalAgents));
    let alerts_url = links::settings(origin, Some(SettingsPage::InstanceAlerts));
    json!({
        "topic": "webhooks",
        "title": "Configure agent webhooks & notifications",
        "studioUrl": agents_url,
        "links": [
            link_entry("Settings → Personal → Agents (Webhooks & notifications)", agents_url, false),
            link_entry("Settings → Instance → Alerts", alerts_url, false),
        ],
        "requiresOrgAdmin": false,
        "memberCanConfigure": true,
        "permissionNote": "Any member can manage webhooks and notification levels for their own connected agents.",
        "steps": [
            "Open Settings → Personal → Agents.",
            "Expand a connected agent row and choose Webhook to add or update its callback URL and bearer token.",
            "Set your notification level on that page (or link Slack direct messages) to control which updates are delivered."
        ],
    })
}

fn source_help(origin: &str, project_id: Option<Uuid>, perms: MemberPermissions) -> Value {
    let project_source_url = project_id
        .map(|project| links::project_settings(origin, project, ProjectSettingsPage::Source));
    let org_source_url = links::settings(origin, Some(SettingsPage::OrganizationSource));
    let instance_source_url = links::settings(origin, Some(SettingsPage::InstanceSource));
    let personal_source_url = links::settings(origin, Some(SettingsPage::PersonalSource));
    let primary_url = project_source_url
        .clone()
        .unwrap_or_else(|| org_source_url.clone());

    let mut page_links = Vec::new();
    if let Some(url) = &project_source_url {
        page_links.push(link_entry(
            "Settings → Project → Source",
            url.clone(),
            false,
        ));
    }
    page_links.push(link_entry(
        "Settings → Organization → Source (GitHub installations)",
        org_source_url,
        true,
    ));
    page_links.push(link_entry(
        "Settings → Instance → Source (GitHub App)",
        instance_source_url,
        false,
    ));
    page_links.push(link_entry(
        "Settings → Personal → Source (Your GitHub account)",
        personal_source_url,
        false,
    ));
    let permission_note = if perms.can_manage_org {
        "You have organization admin access and can connect the organization's GitHub account as well as link your own."
    } else {
        "Connecting the organization's GitHub account requires an organization admin. You can link your own GitHub account in Settings → Personal → Source."
    };
    json!({
        "topic": "source",
        "title": "Connect Source / GitHub repositories",
        "studioUrl": primary_url,
        "links": page_links,
        "requiresOrgAdmin": false,
        "memberCanManageOrganization": perms.can_manage_org,
        "permissionNote": permission_note,
        "note": "To connect GitHub or choose/create repositories right inside this chat, call source_readiness (or source_repositories_new) as well.",
        "steps": [
            "For this project's repositories, open Settings → Project → Source (or use the inline Source step in chat via source_readiness).",
            "To connect the organization's GitHub installation, an organization admin opens Settings → Organization → Source.",
            "To configure the instance's GitHub App, an instance administrator opens Settings → Instance → Source.",
            "To link your personal GitHub account so delivery can push branches and open pull requests as you, open Settings → Personal → Source."
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://noodler.tryhamster.dev/";

    fn assert_no_secrets(value: &Value) {
        let text = value.to_string().to_ascii_lowercase();
        for forbidden in [
            "authorization: bearer",
            "ghp_",
            "xoxb-",
            "sk-",
            "hog_",
            "secret_key",
            "password=",
        ] {
            assert!(
                !text.contains(forbidden),
                "unexpected secret marker {forbidden} in {text}"
            );
        }
    }

    #[test]
    fn every_topic_returns_valid_hamster_urls_and_steps() {
        let project = Uuid::new_v4();
        let perms = MemberPermissions {
            can_manage_org: true,
            can_manage_project_access: true,
        };
        let cases: &[(&str, &str)] = &[
            (
                "slack",
                "https://noodler.tryhamster.dev/#settings/organization-agents",
            ),
            (
                "agent_kit",
                "https://noodler.tryhamster.dev/#settings/agents",
            ),
            (
                "claude_code",
                "https://noodler.tryhamster.dev/#settings/agents",
            ),
            ("codex", "https://noodler.tryhamster.dev/#settings/agents"),
            ("cursor", "https://noodler.tryhamster.dev/#settings/agents"),
            (
                "antigravity",
                "https://noodler.tryhamster.dev/#settings/agents",
            ),
            ("invite", "https://noodler.tryhamster.dev/#settings/people"),
            ("members", "https://noodler.tryhamster.dev/#settings/people"),
            ("access", "https://noodler.tryhamster.dev/#settings/people"),
            (
                "models",
                "https://noodler.tryhamster.dev/#settings/personal-inference",
            ),
            (
                "webhooks",
                "https://noodler.tryhamster.dev/#settings/agents",
            ),
            (
                "source",
                &format!("https://noodler.tryhamster.dev/#settings/projects/{project}/source"),
            ),
        ];
        for (topic, expected_url) in cases {
            let result = build_help(ORIGIN, Some(project), Some(topic), perms)
                .unwrap_or_else(|err| panic!("topic {topic} failed: {err}"));
            assert_eq!(result["studioUrl"], *expected_url, "topic {topic}");
            let steps = result["steps"]
                .as_array()
                .unwrap_or_else(|| panic!("topic {topic} missing steps"));
            assert!(
                (2..=4).contains(&steps.len()),
                "topic {topic} should have 2-4 concise steps, got {}",
                steps.len()
            );
            for link in result["links"].as_array().into_iter().flatten() {
                let url = link["studioUrl"].as_str().expect("link studioUrl string");
                assert!(
                    url.starts_with("https://noodler.tryhamster.dev/"),
                    "unexpected URL {url} for topic {topic}"
                );
            }
            assert_no_secrets(&result);
        }
    }

    #[test]
    fn overview_and_unknown_topic_return_all_valid_setup_links() {
        let project = Uuid::new_v4();
        let perms = MemberPermissions::default();
        let overview = build_help(ORIGIN, Some(project), None, perms).unwrap();
        assert_eq!(overview["topic"], "overview");
        assert_eq!(
            overview["studioUrl"],
            "https://noodler.tryhamster.dev/#settings"
        );
        assert_eq!(overview["topics"].as_array().map(Vec::len), Some(6));
        assert!(overview.get("requestedTopic").is_none());

        let unknown = build_help(ORIGIN, Some(project), Some("billing"), perms).unwrap();
        assert_eq!(unknown["topic"], "overview");
        assert_eq!(unknown["requestedTopic"], "billing");
        assert!(unknown["note"].as_str().unwrap().contains("overview"));
        assert_no_secrets(&unknown);
    }

    #[test]
    fn agent_kit_includes_exact_mcp_commands_and_connect_guide() {
        let result = build_help(
            ORIGIN,
            None,
            Some("claude-code"),
            MemberPermissions::default(),
        )
        .unwrap();
        assert_eq!(result["client"], "claude-code");
        assert_eq!(
            result["connectGuideUrl"],
            "https://noodler.tryhamster.dev/connect.md"
        );
        assert_eq!(result["mcpServer"]["name"], "hamster-noodler");
        assert_eq!(
            result["mcpServer"]["url"],
            "https://noodler.tryhamster.dev/mcp"
        );
        assert_eq!(
            result["commands"]["claudeCode"],
            "claude mcp add --scope user --transport http hamster-noodler https://noodler.tryhamster.dev/mcp"
        );
        assert_eq!(
            result["commands"]["codex"],
            "codex mcp add hamster-noodler --url https://noodler.tryhamster.dev/mcp"
        );
        assert_no_secrets(&result);
    }

    #[test]
    fn permissions_shape_slack_and_invite_guidance() {
        let project = Uuid::new_v4();
        let non_admin = MemberPermissions {
            can_manage_org: false,
            can_manage_project_access: false,
        };
        let slack = build_help(ORIGIN, Some(project), Some("slack"), non_admin).unwrap();
        assert_eq!(slack["memberCanConfigure"], false);
        assert!(
            slack["permissionNote"]
                .as_str()
                .unwrap()
                .contains("requires an organization admin")
        );

        let invite_non_admin =
            build_help(ORIGIN, Some(project), Some("invite"), non_admin).unwrap();
        assert_eq!(invite_non_admin["memberCanInvite"], false);
        assert_eq!(
            invite_non_admin["projectAccessUrl"],
            format!("https://noodler.tryhamster.dev/#settings/projects/{project}/access")
        );
        assert!(
            invite_non_admin["permissionNote"]
                .as_str()
                .unwrap()
                .contains("Ask an organization admin")
        );

        let admin = MemberPermissions {
            can_manage_org: true,
            can_manage_project_access: true,
        };
        let invite_admin = build_help(ORIGIN, Some(project), Some("invite"), admin).unwrap();
        assert_eq!(invite_admin["memberCanInvite"], true);
        assert!(
            invite_admin["permissionNote"]
                .as_str()
                .unwrap()
                .contains("Chief cannot send invitations directly")
        );
    }

    #[test]
    fn rejects_invalid_or_non_http_origins() {
        for bad in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://bad.example/path with space",
            "https://bad.example/(injected)",
        ] {
            let err = build_help(bad, None, Some("slack"), MemberPermissions::default())
                .expect_err(&format!("expected origin {bad:?} to fail"));
            assert!(matches!(err, AppError::Unavailable(_)), "{bad:?}: {err:?}");
        }
    }
}

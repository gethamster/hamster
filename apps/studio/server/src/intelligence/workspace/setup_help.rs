//! Read-only workspace setup help for Chief (`workspace.setup_help`).
//!
//! Returns verified clickable Hamster Settings links and concise setup steps for
//! common workspace configuration topics (Slack, local coding agents / MCP,
//! invitations and project access, models, webhooks, Source, and telemetry) using the
//! instance's real validated origin and the caller's actual permissions.
use crate::{
    AppState,
    chat::slack::views::telemetry_setup::{self, Asker},
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
    system_mcp::links::{self, ProjectSettingsPage, SettingsPage},
    telemetry::{ANOTHER, application::NewApplication},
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
    /// The connected repository the person said their app runs from.
    #[serde(default)]
    repository: Option<String>,
    /// The application the person asked to add, with the name and environment they gave.
    #[serde(default)]
    new_application: Option<NewApplication>,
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
    Omp,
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
    Telemetry,
}

const AVAILABLE_TOPICS: &[&str] = &[
    "slack",
    "agent_kit",
    "claude_code",
    "codex",
    "cursor",
    "antigravity",
    "capy",
    "omp",
    "invite",
    "members",
    "access",
    "models",
    "webhooks",
    "source",
    "telemetry",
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
        "omp" => Topic::AgentKit(Some(AgentClient::Omp)),
        "invite" | "invites" | "invitations" | "invitation" | "members" | "people" | "access"
        | "roles" | "permissions" => Topic::Invite,
        "models" | "model" | "inference" | "providers" | "provider" | "llm" => Topic::Models,
        "webhooks" | "webhook" | "notifications" => Topic::Webhooks,
        "source" | "github" | "git" | "repositories" | "repos" | "repo" => Topic::Source,
        // Alerts about the person's own app errors come from telemetry, not agent webhooks.
        "telemetry" | "otel" | "opentelemetry" | "signals" | "error_telemetry" | "alerts"
        | "error_alerts" => Topic::Telemetry,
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
            "Pass an optional topic string (such as slack, agent_kit, invite, models, webhooks, source, or telemetry), and with telemetry an optional repository name and new application (name, environment)."
                .into(),
        )
    })?;
    if let (Topic::Telemetry, Some(project)) =
        (parse_topic(input.topic.as_deref()).0, context.project_id)
    {
        let guess = match context.conversation_id {
            Some(conversation) => {
                crate::integrations::conversations::host_context::conversation_project_guess(
                    &state.pool,
                    context.organization_id,
                    conversation,
                    None,
                )
                .await?
            }
            None => false,
        };
        let asker = telemetry_setup::asker(
            state,
            context.conversation_id,
            context.actor_id,
            context.organization_id,
            project,
        )
        .await?;
        let only_asker = crate::integrations::conversations::readers::only_asker(
            &state.pool,
            context.actor_id,
            context.organization_id,
            context.conversation_id,
        )
        .await?;
        return telemetry_help(
            state,
            context.actor_id,
            &context.audience,
            context.organization_id,
            project,
            guess,
            asker,
            input.repository.as_deref(),
            input.new_application.map(NewApplication::cleaned).as_ref(),
            only_asker,
        )
        .await;
    }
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

/// The project's setup guide. Without a project, [`build_help`] answers (no new picker).
/// `asker` is set only when Studio can post a card under this turn's answer. `repository` is the
/// one the person named; the guide uses it only when it matches one connected repository.
/// `new_application` is the one they asked to add. `only_asker`: see [`crate::telemetry::setup_guide_with`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn telemetry_help(
    state: &AppState,
    actor: Uuid,
    audience: &[Uuid],
    org: Uuid,
    project: Uuid,
    guess: bool,
    asker: Option<Asker>,
    repository: Option<&str>,
    new_application: Option<&NewApplication>,
    only_asker: bool,
) -> AppResult<Value> {
    let mut guide = crate::telemetry::setup_guide_with(
        state,
        actor,
        audience,
        org,
        project,
        crate::telemetry::KnownCredentials::Fetch,
        repository,
        new_application,
        only_asker,
    )
    .await?;
    guide["topic"] = json!("telemetry");
    guide["availableTopics"] = json!(AVAILABLE_TOPICS);
    offer_set_up(&mut guide, project, guess);
    // The card matches the name again when it is posted, so it names the same repository.
    if let Some(repository) = repository
        && guide["setUp"].is_object()
    {
        guide["setUp"]["repository"] = json!(repository);
    }
    // The dialog opens with the name and environment the person gave.
    if let Some(new) = new_application
        && guide["setUp"].is_object()
    {
        guide["setUp"]["newApplication"] = json!(new);
        if guide["another"].is_string() {
            guide["setUp"]["another"] = guide["another"].clone();
        }
    }
    // The card's button leads to the variables, so the answer above it has none. No button,
    // no short answer: the full guide stays. It also stays for a project that already has an
    // application, whose reader is finishing or checking a setup, unless they asked for another.
    let mut asks_above_card = false;
    if guide["setUp"].is_object()
        && (guide["state"] == "no_application" || guide["another"] == ANOTHER)
        && let Some(asker) = asker.filter(|asker| asker.sees_set_up())
    {
        guide["answer"] = json!(crate::telemetry::answer_above_card(&guide, asker.direct));
        asks_above_card = guide["another"] == ANOTHER;
    }
    if guess && let Some(answer) = guide["answer"].as_str() {
        guide["answer"] = json!(format!(
            "{answer}\n\n{}",
            crate::chat::project_routing::WRONG_PROJECT
        ));
    }
    // The question is the next step too: a second text with an admin's link would answer it.
    if asks_above_card {
        guide["nextStep"]["action"] = guide["answer"].clone();
    }
    Ok(guide)
}

const GUESSED_PROJECT_NOTE: &str = "The project was guessed. This guide and every link in it are for that one project only: never change the project name in it or present it as another project's guide. If the member meant another project, say this guide is not for that project.";

/// An application can be added here: a Slack reply offers Set it up under the answer. Studio
/// decides who may press it when it posts; this only names the project. A guessed project gets
/// no offer, so a reply with a name is never a yes to one. The one exception is the question
/// whether to add another application: only its button, which names the project, is a yes. The
/// answer says how to correct a guess ([`telemetry_help`]), and `note` stops the model from putting
/// another project's name over this project's links.
fn offer_set_up(guide: &mut Value, project: Uuid, guess: bool) {
    if guess {
        crate::telemetry::drop_thread_offer(guide);
        guide["note"] = json!(GUESSED_PROJECT_NOTE);
    }
    if guide["another"] == ANOTHER || (!guess && guide["envLines"].is_array()) {
        guide["setUp"] = json!({ "projectId": project });
    }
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
        Topic::Webhooks => webhooks_help(origin, project_id),
        Topic::Source => source_help(origin, project_id, perms),
        // A conversation with no project; `execute` answers a project's guide itself.
        Topic::Telemetry => json!({
            "topic": "telemetry",
            "title": "Set up error telemetry",
            "note": "Open a project, then ask again. Hamster takes standard OpenTelemetry (OTLP); you need no special library. Never ask for, repeat or store a token.",
            "answer": "Open a project, then ask again. Hamster takes standard OpenTelemetry (OTLP); you need no special library.",
        }),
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

fn md_link(label: &str, url: &str) -> String {
    format!("[{label}]({url})")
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
            "title": "Connect local coding agents (Claude Code, Codex, Cursor, Antigravity, Capy, OMP)",
            "studioUrl": links::settings(origin, Some(SettingsPage::PersonalAgents)),
            "connectGuideUrl": format!("{origin}/connect.md"),
            "summary": "Connect Claude Code, Codex, Cursor, Antigravity, Capy, or OMP over MCP and install the Hamster agent kit.",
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
    if let Some(project) = project_id {
        topics.push(json!({
            "topic": "telemetry",
            "title": "Set up error telemetry",
            "studioUrl": links::project_settings(origin, project, ProjectSettingsPage::Telemetry),
            "summary": "Send application errors with standard OpenTelemetry. Hamster needs no special library.",
            "requiresOrgAdmin": false,
            "memberCanConfigure": perms.can_manage_project_access,
        }));
    }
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
    let org_agents_link = md_link(SettingsPage::OrganizationAgents.label(), &org_agents_url);
    let personal_agents_link = md_link(SettingsPage::PersonalAgents.label(), &personal_agents_url);
    let permission_note = if perms.can_manage_org {
        "You have organization admin access and can connect Slack now.".to_owned()
    } else {
        format!(
            "Connecting Slack requires an organization admin. Share {org_agents_link} with an organization admin to finish setup."
        )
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
            format!("Open {org_agents_link} (organization admin required)."),
            "Under Slack, start guided setup with a Slack configuration token, or set it up by hand with the app manifest, bot token, and signing secret.",
            "Approve the app in Slack so Chief can answer in channels and direct messages.",
            format!("Optionally pick a default thread-list channel there, and link your personal Slack DMs in {personal_agents_link}.")
        ],
    })
}

fn agent_kit_help(origin: &str, client: Option<AgentClient>) -> Value {
    let agents_url = links::settings(origin, Some(SettingsPage::PersonalAgents));
    let mcp_url = format!("{origin}/mcp");
    let connect_guide_url = agent_connect::connect_guide_url(&mcp_url);
    let agents_link = md_link(SettingsPage::PersonalAgents.label(), &agents_url);
    let connect_guide_link = md_link("connect guide", &connect_guide_url);
    let server = agent_connect::server_name(&agent_connect::instance_name(&mcp_url));
    let claude_cmd = agent_connect::claude_code_command(&server, &mcp_url);
    let codex_cmd = agent_connect::codex_command(&server, &mcp_url);
    let config_entry = agent_connect::antigravity_config_entry(&server, &mcp_url);
    let omp_entry = agent_connect::omp_config_entry(&server, &mcp_url);

    let (title, client_key, primary_step) = match client {
        Some(AgentClient::ClaudeCode) => (
            "Connect Claude Code",
            Some("claude-code"),
            format!(
                "Run `{claude_cmd}` in your terminal (or copy the connect prompt from {agents_link})."
            ),
        ),
        Some(AgentClient::Codex) => (
            "Connect Codex",
            Some("codex"),
            format!(
                "Run `{codex_cmd}` in your terminal (or copy the connect prompt from {agents_link})."
            ),
        ),
        Some(AgentClient::Cursor) => (
            "Connect Cursor",
            Some("cursor"),
            format!(
                "Add the MCP server `{server}` (`{mcp_url}`) to Cursor's `mcpServers` config: `{config_entry}`, or follow the {connect_guide_link}."
            ),
        ),
        Some(AgentClient::Antigravity) => (
            "Connect Antigravity",
            Some("antigravity"),
            format!(
                "Add the MCP server `{server}` (`{mcp_url}`) to Antigravity's `mcpServers` config: `{config_entry}`, or follow the {connect_guide_link}."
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
        Some(AgentClient::Omp) => (
            "Connect OMP",
            Some("omp"),
            format!(
                "Add the MCP server `{server}` (`{mcp_url}`) to `mcpServers` in `mcp.json` in your OMP agent folder (`~/.omp/agent`, or `$PI_CODING_AGENT_DIR` when set): `{omp_entry}`, or follow the {connect_guide_link}. Then start a new OMP session and run `/mcp reauth {server}` to sign in."
            ),
        ),
        None => (
            "Connect local coding agents (Claude Code, Codex, Cursor, Antigravity, Capy, OMP)",
            None,
            format!(
                "Add the MCP server `{server}` at `{mcp_url}` — for Claude Code run `{claude_cmd}`; for Codex run `{codex_cmd}`; for Cursor, Antigravity or Capy add `{config_entry}` to `mcpServers`; for OMP add `{omp_entry}`; Capy then adds the Hamster OSS plugin from {}.",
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
            format!("Open {agents_link} to copy the one-paste connect prompt, or open the {connect_guide_link} for full agent-kit steps."),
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
    let people_link = md_link(SettingsPage::OrganizationPeople.label(), &people_url);
    let project_access_link = project_access_url
        .as_deref()
        .map(|url| md_link("Settings → Project → Access", url));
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
        format!(
            "Chief cannot send invitations directly, but you have organization admin access and can invite teammates in {people_link}."
        )
    } else if perms.can_manage_project_access {
        match &project_access_link {
            Some(access_link) => format!(
                "Only an organization admin can invite new people to the workspace in {people_link}. Once they join, you can grant them roles on this project in {access_link}."
            ),
            None => format!(
                "Only an organization admin can invite new people to the workspace in {people_link}. Once they join, you can grant them roles on this project in Settings → Project → Access."
            ),
        }
    } else {
        format!(
            "Only an organization admin can invite new people to the workspace. Ask an organization admin to open {people_link} and invite your teammate."
        )
    };
    let access_step = match &project_access_link {
        Some(access_link) => {
            format!("To grant project-specific roles (such as Approver or Git Merge), open {access_link}.")
        }
        None => {
            "To grant project-specific roles (such as Approver or Git Merge), open Settings → Project → Access for that project.".to_owned()
        }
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
            format!("An organization admin opens {people_link}, then chooses Invitations → Invite a member."),
            "Enter the teammate's email (and optionally their name). Hamster sends an invitation email, or returns a private 7-day join link when email is not configured.",
            "The teammate opens the link to join the workspace (new members join as Contributor by default).",
            access_step
        ],
    })
}

fn models_help(origin: &str) -> Value {
    let personal_url = links::settings(origin, Some(SettingsPage::PersonalInference));
    let personal_models_url = format!("{personal_url}?tab=models");
    let instance_url = links::settings(origin, Some(SettingsPage::InstanceInference));
    let instance_models_url = format!("{instance_url}?tab=models");
    let personal_link = md_link(SettingsPage::PersonalInference.label(), &personal_url);
    let personal_models_link = md_link(
        "Settings → Personal → Inference → Models",
        &personal_models_url,
    );
    let instance_models_link = md_link(
        "Settings → Instance → Inference → Models",
        &instance_models_url,
    );
    json!({
        "topic": "models",
        "title": "Configure models & inference providers",
        "studioUrl": personal_models_url,
        "links": [
            link_entry("Settings → Personal → Inference → Models", personal_models_url, false),
            link_entry("Settings → Personal → Inference", personal_url, false),
            link_entry("Settings → Instance → Inference → Models", instance_models_url, false),
            link_entry("Settings → Instance → Inference", instance_url, false),
        ],
        "requiresOrgAdmin": false,
        "memberCanConfigure": true,
        "permissionNote": "Any member can connect personal coding subscriptions or API keys. Workspace-wide provider defaults are managed by an instance administrator.",
        "steps": [
            format!("Open {personal_link} and connect your coding subscription or model provider API key on the Connections tab."),
            format!("Open {personal_models_link} to choose your default models."),
            format!("For shared workspace-wide provider keys or model defaults, an instance administrator configures {instance_models_link}.")
        ],
    })
}

fn webhooks_help(origin: &str, project_id: Option<Uuid>) -> Value {
    let agents_url = links::settings(origin, Some(SettingsPage::PersonalAgents));
    let alerts_url = links::settings(origin, Some(SettingsPage::InstanceAlerts));
    let agents_link = md_link(SettingsPage::PersonalAgents.label(), &agents_url);
    let mut page_links = vec![
        link_entry(
            "Settings → Personal → Agents (Webhooks & notifications)",
            agents_url.clone(),
            false,
        ),
        link_entry("Settings → Instance → Alerts", alerts_url, false),
    ];
    let mut steps = vec![
        format!("Open {agents_link}."),
        "Expand a connected agent row and choose Webhook to add or update its callback URL and bearer token.".to_owned(),
        "Set your notification level on that page (or link Slack direct messages) to control which updates are delivered.".to_owned(),
    ];
    // ponytail: no project, no Telemetry page to link; the telemetry topic says to open one.
    if let Some(project) = project_id {
        let telemetry_url =
            links::project_settings(origin, project, ProjectSettingsPage::Telemetry);
        steps.push(format!(
            "Want to see your app's errors in Hamster? {}",
            md_link("Set up telemetry", &telemetry_url)
        ));
        page_links.push(link_entry("Settings → Telemetry", telemetry_url, false));
    }
    json!({
        "topic": "webhooks",
        "title": "Configure agent webhooks & notifications",
        "studioUrl": agents_url,
        "links": page_links,
        "requiresOrgAdmin": false,
        "memberCanConfigure": true,
        "permissionNote": "Any member can manage webhooks and notification levels for their own connected agents.",
        "steps": steps,
    })
}

fn source_help(origin: &str, project_id: Option<Uuid>, perms: MemberPermissions) -> Value {
    let project_source_url = project_id
        .map(|project| links::project_settings(origin, project, ProjectSettingsPage::Source));
    let org_source_url = links::settings(origin, Some(SettingsPage::OrganizationSource));
    let instance_source_url = links::settings(origin, Some(SettingsPage::InstanceSource));
    let personal_source_url = links::settings(origin, Some(SettingsPage::PersonalSource));
    let project_source_link = project_source_url
        .as_deref()
        .map(|url| md_link("Settings → Project → Source", url));
    let org_source_link = md_link(SettingsPage::OrganizationSource.label(), &org_source_url);
    let instance_source_link = md_link(SettingsPage::InstanceSource.label(), &instance_source_url);
    let personal_source_link = md_link(SettingsPage::PersonalSource.label(), &personal_source_url);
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
        "You have organization admin access and can connect the organization's GitHub account as well as link your own.".to_owned()
    } else {
        format!(
            "Connecting the organization's GitHub account requires an organization admin. You can link your own GitHub account in {personal_source_link}."
        )
    };
    let project_step = match &project_source_link {
        Some(link) => format!(
            "For this project's repositories, open {link} (or use the inline Source step in chat via source_readiness)."
        ),
        None => {
            "For this project's repositories, open Settings → Project → Source (or use the inline Source step in chat via source_readiness).".to_owned()
        }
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
            project_step,
            format!("To connect the organization's GitHub installation, an organization admin opens {org_source_link}."),
            format!("To configure the instance's GitHub App, an instance administrator opens {instance_source_link}."),
            format!("To link your personal GitHub account so delivery can push branches and open pull requests as you, open {personal_source_link}.")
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
    fn a_guessed_project_is_correctable_and_never_offered() {
        let project = Uuid::new_v4();
        let guide = |guess| {
            let mut guide = json!({
                "answer": "Signals is on for Atlas.\n1. Add it.\n\nWant me to open a thread?",
                "summary": "Signals is on for Atlas.",
                "steps": ["Add it.", "Want me to open a thread?"],
                "offerThread": true, "threadBrief": "Add it", "envLines": []});
            offer_set_up(&mut guide, project, guess);
            guide
        };
        let guessed = guide(true);
        assert!(guessed["setUp"].is_null());
        assert_eq!(guessed["answer"], "Signals is on for Atlas.\n1. Add it.",);
        assert_eq!(guessed["offerThread"], false);
        assert!(guessed["threadBrief"].is_null());
        let note = guessed["note"].as_str().unwrap();
        for part in [
            "every link in it are for that one project only",
            "never change the project name",
        ] {
            assert!(note.contains(part), "{note}");
        }
        let named = guide(false);
        assert_eq!(named["setUp"]["projectId"], json!(project));
        assert_eq!(named["offerThread"], true);
        assert!(named["note"].is_null());
        // The question about another application always has its button.
        let mut another = json!({"answer": "Do you want to add `jobs`?", "another": ANOTHER});
        offer_set_up(&mut another, project, true);
        assert_eq!(another["setUp"]["projectId"], json!(project));
        assert!(another["note"].is_string());
        // One that is there already is not offered.
        let mut exists = json!({"answer": "Atlas already has it.", "another": "exists"});
        offer_set_up(&mut exists, project, false);
        assert!(exists["setUp"].is_null());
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
            ("omp", "https://noodler.tryhamster.dev/#settings/agents"),
            ("invite", "https://noodler.tryhamster.dev/#settings/people"),
            ("members", "https://noodler.tryhamster.dev/#settings/people"),
            ("access", "https://noodler.tryhamster.dev/#settings/people"),
            (
                "models",
                "https://noodler.tryhamster.dev/#settings/personal-inference?tab=models",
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
        assert_eq!(overview["topics"].as_array().map(Vec::len), Some(7));
        assert!(overview.get("requestedTopic").is_none());

        let unknown = build_help(ORIGIN, Some(project), Some("billing"), perms).unwrap();
        assert_eq!(unknown["topic"], "overview");
        assert_eq!(unknown["requestedTopic"], "billing");
        assert!(unknown["note"].as_str().unwrap().contains("overview"));
        assert_no_secrets(&unknown);
    }

    #[test]
    fn the_omp_server_entry_names_its_transport() {
        for topic in ["omp", "agent_kit"] {
            let result =
                build_help(ORIGIN, None, Some(topic), MemberPermissions::default()).unwrap();
            let step = result["steps"][1].as_str().unwrap();
            assert!(
                step.contains(
                    r#"{"hamster-noodler":{"type":"http","url":"https://noodler.tryhamster.dev/mcp"}}"#
                ),
                "{topic}: {step}"
            );
        }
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
    fn settings_steps_and_notes_embed_inline_links_without_redundant_plain_paths() {
        let project = Uuid::new_v4();
        let perms = MemberPermissions {
            can_manage_org: false,
            can_manage_project_access: true,
        };

        // Models topic embeds both Personal and Instance Inference links inline.
        let models = build_help(ORIGIN, Some(project), Some("models"), perms).unwrap();
        let model_steps: Vec<&str> = models["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            model_steps[0].contains("[Settings → Personal → Inference](https://noodler.tryhamster.dev/#settings/personal-inference)"),
            "expected inline personal inference link, got: {}",
            model_steps[0]
        );
        assert!(
            model_steps[1].contains("[Settings → Personal → Inference → Models](https://noodler.tryhamster.dev/#settings/personal-inference?tab=models)"),
            "expected inline personal inference models link, got: {}",
            model_steps[1]
        );
        assert!(
            model_steps[2].contains("[Settings → Instance → Inference → Models](https://noodler.tryhamster.dev/#settings/instance-inference?tab=models)"),
            "expected inline instance inference models link, got: {}",
            model_steps[2]
        );

        // Every topic embeds inline Markdown links in steps and never uses "using the ... link above" indirection.
        for topic in [
            "slack",
            "agent_kit",
            "claude_code",
            "codex",
            "cursor",
            "antigravity",
            "invite",
            "models",
            "webhooks",
            "source",
        ] {
            let result = build_help(ORIGIN, Some(project), Some(topic), perms).unwrap();
            let steps: Vec<&str> = result["steps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap())
                .collect();
            assert!(
                steps
                    .iter()
                    .any(|step| step.contains("](https://noodler.tryhamster.dev/")),
                "topic {topic} should embed inline Hamster links in steps: {steps:?}"
            );
            for step in &steps {
                assert!(
                    !step.contains("using the link above")
                        && !step.contains("using the project access link above"),
                    "topic {topic} still has redundant link indirection: {step}"
                );
                // Every Hamster Settings path mentioned in a step (excluding Capy's own Settings UI)
                // must be inside `[Settings → ...](https://...)` rather than bare plain text.
                for (idx, _) in step.match_indices("Settings → ") {
                    let prefix = &step[..idx];
                    if prefix.ends_with("Capy ") {
                        continue;
                    }
                    assert!(
                        prefix.ends_with('['),
                        "topic {topic} has bare plain-text Settings path in step: {step}"
                    );
                }
            }
            let note = result["permissionNote"].as_str().unwrap();
            assert!(
                !note.contains("link below"),
                "topic {topic} permissionNote still has link-below indirection: {note}"
            );
            for (idx, _) in note.match_indices("Settings → ") {
                assert!(
                    note[..idx].ends_with('['),
                    "topic {topic} has bare plain-text Settings path in permissionNote: {note}"
                );
            }
        }

        // Without a project_id, project-scoped Settings paths remain plain text rather than broken links.
        let invite_no_project = build_help(ORIGIN, None, Some("invite"), perms).unwrap();
        let invite_note = invite_no_project["permissionNote"].as_str().unwrap();
        assert!(invite_note.contains(
            "[Settings → Organization → People](https://noodler.tryhamster.dev/#settings/people)"
        ));
        assert!(invite_note.contains("in Settings → Project → Access."));
        let source_no_project = build_help(ORIGIN, None, Some("source"), perms).unwrap();
        assert!(
            source_no_project["steps"][0]
                .as_str()
                .unwrap()
                .contains("open Settings → Project → Source")
        );
    }

    #[test]
    fn settings_steps_render_cleanly_to_slack_mrkdwn() {
        let project = Uuid::new_v4();
        let perms = MemberPermissions {
            can_manage_org: false,
            can_manage_project_access: true,
        };
        let models = build_help(
            "https://foundry.tryhamster.com/",
            Some(project),
            Some("models"),
            perms,
        )
        .unwrap();
        let steps: Vec<String> = models["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| crate::chat::slack::markdown::gfm_to_slack_mrkdwn(v.as_str().unwrap()))
            .collect();
        assert_eq!(
            steps[0],
            "Open <https://foundry.tryhamster.com/#settings/personal-inference|Settings → Personal → Inference> and connect your coding subscription or model provider API key on the Connections tab."
        );
        assert_eq!(
            steps[1],
            "Open <https://foundry.tryhamster.com/#settings/personal-inference?tab=models|Settings → Personal → Inference → Models> to choose your default models."
        );
        assert_eq!(
            steps[2],
            "For shared workspace-wide provider keys or model defaults, an instance administrator configures <https://foundry.tryhamster.com/#settings/instance-inference?tab=models|Settings → Instance → Inference → Models>."
        );
        for step in &steps {
            assert!(
                step.matches("Settings → Personal → Inference").count() <= 1
                    && step.matches("Settings → Instance → Inference").count() <= 1,
                "rendered Slack mrkdwn duplicated a Settings path: {step}"
            );
        }
    }

    #[test]
    fn telemetry_aliases_select_the_telemetry_topic() {
        for alias in [
            "telemetry",
            "otel",
            "opentelemetry",
            "signals",
            "error_telemetry",
            "error-telemetry",
            "alerts",
            "error_alerts",
            "error alerts",
        ] {
            let (topic, unknown) = parse_topic(Some(alias));
            assert_eq!(topic, Topic::Telemetry, "{alias}");
            assert!(unknown.is_none(), "{alias}");
        }
        for alias in ["webhooks", "webhook", "notifications"] {
            assert_eq!(parse_topic(Some(alias)).0, Topic::Webhooks, "{alias}");
        }
        let overview = build_help(
            ORIGIN,
            None,
            Some("telemetry"),
            MemberPermissions::default(),
        )
        .unwrap();
        assert!(
            overview["note"]
                .as_str()
                .unwrap()
                .contains("Open a project")
        );
        assert_eq!(overview["topic"], "telemetry");
        assert!(
            overview["availableTopics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|topic| topic == "telemetry")
        );
    }

    #[test]
    fn webhooks_guide_links_app_error_alerts_to_telemetry() {
        let project = Uuid::new_v4();
        let telemetry_url =
            links::project_settings(ORIGIN, project, ProjectSettingsPage::Telemetry);
        let help = build_help(
            ORIGIN,
            Some(project),
            Some("webhooks"),
            MemberPermissions::default(),
        )
        .unwrap();
        let line = format!(
            "Want to see your app's errors in Hamster? [Set up telemetry]({telemetry_url})"
        );
        assert_eq!(
            help["steps"].as_array().unwrap().last().unwrap(),
            &json!(line)
        );
        assert!(
            help["links"]
                .as_array()
                .unwrap()
                .iter()
                .any(|link| link["studioUrl"] == json!(telemetry_url))
        );
        let no_project =
            build_help(ORIGIN, None, Some("webhooks"), MemberPermissions::default()).unwrap();
        assert!(!no_project.to_string().contains("Set up telemetry"));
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

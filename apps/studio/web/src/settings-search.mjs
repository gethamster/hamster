// @ts-check
import { scoreSearchMatch } from "./chief-search.mjs";

/**
 * Single-source-of-truth Settings search index for Studio Web's Cmd+K palette.
 * Permission gating matches `SettingsPanel.tsx` so members only see pages they can open.
 */

/**
 * @typedef {"personal" | "instance" | "organization" | "project"} SettingsScope
 * @typedef {{
 *   id: string;
 *   title: string;
 *   scope: SettingsScope;
 *   scopeLabel: string;
 *   badge: string;
 *   description: string;
 *   hash: string;
 *   keywords: string[];
 * }} SettingsSearchEntry
 * @typedef {{
 *   organizations?: { id: string; name?: string; canManageOrganization?: boolean }[];
 *   projects?: { id: string; orgId: string; name: string; archived?: boolean; canManageAccess?: boolean; canManageSource?: boolean }[];
 *   canManageInstance?: boolean;
 * }} SettingsSearchSession
 */

/** Builds the visible Settings search entries for the current session, organization, and active project.
 * @param {{ session?: SettingsSearchSession | null; orgId?: string; projectId?: string }} context
 * @returns {SettingsSearchEntry[]} */
export function buildSettingsSearchIndex({ session, orgId = "", projectId = "" } = {}) {
  const managesOrg = !!orgId && !!session?.organizations?.find(org => org.id === orgId)?.canManageOrganization;
  const visibleProjects = (session?.projects ?? []).filter(project => project.orgId === orgId && !project.archived);
  const activeProject = orgId && projectId ? visibleProjects.find(project => project.id === projectId) ?? null : null;
  const canManageAccess = !!activeProject?.canManageAccess;
  const canOpenSource = !!activeProject && (!!activeProject.canManageSource || managesOrg);
  const canManageInstance = !!session?.canManageInstance;

  /** @type {SettingsSearchEntry[]} */
  const entries = [
    // Personal (always visible)
    {
      id: "personal:profile",
      title: "Profile",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Display name, email address, and personal account details.",
      hash: "#settings/profile",
      keywords: ["profile", "account", "name", "email", "personal"],
    },
    {
      id: "personal:appearance",
      title: "Appearance",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Switch between Light, Dark, and System theme.",
      hash: "#settings/appearance",
      keywords: ["appearance", "theme", "dark mode", "light mode", "system", "colors"],
    },
    {
      id: "personal:security",
      title: "Security & Passkeys",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Manage passkeys, authenticator apps, and account security.",
      hash: "#settings/security",
      keywords: ["security", "passkey", "passkeys", "2fa", "mfa", "totp", "authenticator", "two-factor"],
    },
    {
      id: "personal:agents",
      title: "Agents & MCP",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Connect coding agents, copy the MCP server URL, and manage bearer tokens and webhooks.",
      hash: "#settings/agents",
      keywords: ["agents", "mcp", "claude", "codex", "cursor", "bearer token", "webhook", "connections"],
    },
    {
      id: "personal:notifications",
      title: "Notifications",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Choose notification levels for connected agents and Slack direct messages.",
      hash: "#settings/agents",
      keywords: ["notifications", "alerts", "slack dm", "direct messages", "agent notifications", "mute", "balanced"],
    },
    {
      id: "personal:inference-connections",
      title: "Inference & API keys",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Add personal model provider connections and API keys.",
      hash: "#settings/personal-inference?tab=connections",
      keywords: ["inference", "connections", "api key", "api keys", "providers", "openai", "anthropic", "gemini", "llm"],
    },
    {
      id: "personal:inference-models",
      title: "Models",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Choose default models for personal inference.",
      hash: "#settings/personal-inference?tab=models",
      keywords: ["models", "inference", "default model", "llm", "reasoning", "personal models"],
    },
    {
      id: "personal:source",
      title: "Personal source",
      scope: "personal",
      scopeLabel: "Settings · Personal",
      badge: "Personal",
      description: "Connect personal GitHub or Git source accounts.",
      hash: "#settings/personal-source",
      keywords: ["source", "github", "git", "our git", "repositories", "personal source"],
    },

    // Instance (pages visible to every member, matching SettingsPanel.tsx)
    {
      id: "instance:alerts",
      title: "Alerts",
      scope: "instance",
      scopeLabel: "Settings · Instance",
      badge: "Instance",
      description: "Configure alert rules, notification destinations, and delivery webhooks.",
      hash: "#settings/alerts",
      keywords: ["alerts", "notifications", "destinations", "webhook", "rules", "signals"],
    },
    {
      id: "instance:inference-connections",
      title: "Instance inference",
      scope: "instance",
      scopeLabel: "Settings · Instance",
      badge: "Instance",
      description: "View or configure installation-wide inference providers and API keys.",
      hash: "#settings/instance-inference?tab=connections",
      keywords: ["inference", "instance inference", "providers", "api key", "api keys", "connections"],
    },
    {
      id: "instance:inference-models",
      title: "Instance models",
      scope: "instance",
      scopeLabel: "Settings · Instance",
      badge: "Instance",
      description: "View or choose installation-wide default models.",
      hash: "#settings/instance-inference?tab=models",
      keywords: ["models", "instance models", "inference", "default model"],
    },
  ];

  // Instance-admin-only pages
  if (canManageInstance) {
    entries.push(
      {
        id: "instance:networks",
        title: "Networks",
        scope: "instance",
        scopeLabel: "Settings · Instance",
        badge: "Instance",
        description: "Manage sandbox network egress and infrastructure connections.",
        hash: "#settings/networks",
        keywords: ["networks", "egress", "infrastructure", "sandbox", "proxy"],
      },
      {
        id: "instance:web-search",
        title: "Web search",
        scope: "instance",
        scopeLabel: "Settings · Instance",
        badge: "Instance",
        description: "Configure web search provider settings for agents.",
        hash: "#settings/web-search",
        keywords: ["web search", "search", "search provider"],
      },
      {
        id: "instance:source",
        title: "Instance source",
        scope: "instance",
        scopeLabel: "Settings · Instance",
        badge: "Instance",
        description: "Configure installation-level GitHub and Git source providers.",
        hash: "#settings/instance-source",
        keywords: ["source", "github", "our git", "git", "instance source"],
      },
      {
        id: "instance:build-providers",
        title: "Build providers",
        scope: "instance",
        scopeLabel: "Settings · Instance",
        badge: "Instance",
        description: "Configure installation-level build providers and runners.",
        hash: "#settings/build-providers",
        keywords: ["build", "build providers", "runners", "ci", "dagger"],
      },
      {
        id: "instance:updates",
        title: "Updates",
        scope: "instance",
        scopeLabel: "Settings · Instance",
        badge: "Instance",
        description: "Check and manage system updates and release tracks.",
        hash: "#settings/updates",
        keywords: ["updates", "system updates", "releases", "version", "upgrade"],
      },
      {
        id: "instance:secrets",
        title: "App secrets",
        scope: "instance",
        scopeLabel: "Settings · Instance",
        badge: "Instance",
        description: "Manage installation app secret keys.",
        hash: "#settings/secrets",
        keywords: ["secrets", "app secrets", "keys", "encryption"],
      },
    );
  }

  // Project-scoped settings (ONLY when an active project is selected and visible)
  if (activeProject) {
    const encodedProject = encodeURIComponent(activeProject.id);
    const projectScopeLabel = `Settings · ${activeProject.name}`;
    const projectBadge = activeProject.name;

    if (managesOrg) {
      entries.push(
        {
          id: `project:${activeProject.id}:variables`,
          title: "Variables and secrets",
          scope: "project",
          scopeLabel: projectScopeLabel,
          badge: projectBadge,
          description: "Manage project environment variables and secrets.",
          hash: `#settings/projects/${encodedProject}/variables`,
          keywords: ["variables", "secrets", "env", "environment", "project variables"],
        },
        {
          id: `project:${activeProject.id}:delivery`,
          title: "Delivery & Previews",
          scope: "project",
          scopeLabel: projectScopeLabel,
          badge: projectBadge,
          description: "Configure delivery sandboxes, Docker, sandbox sizes, and preview links.",
          hash: `#settings/projects/${encodedProject}/delivery`,
          keywords: ["delivery", "previews", "preview links", "sandbox", "docker", "sandbox size"],
        },
        {
          id: `project:${activeProject.id}:build`,
          title: "Project build",
          scope: "project",
          scopeLabel: projectScopeLabel,
          badge: projectBadge,
          description: "Configure project build connections and settings.",
          hash: `#settings/projects/${encodedProject}/build`,
          keywords: ["build", "builder", "ci", "project build"],
        },
      );
    }

    if (canOpenSource) {
      entries.push({
        id: `project:${activeProject.id}:source`,
        title: "Project source",
        scope: "project",
        scopeLabel: projectScopeLabel,
        badge: projectBadge,
        description: "Connect GitHub or Our Git repositories to this project.",
        hash: `#settings/projects/${encodedProject}/source`,
        keywords: ["source", "github", "our git", "repositories", "repo", "git"],
      });
    }

    // Dependencies and Telemetry are readable by every project member (matching SettingsPanel.tsx)
    entries.push(
      {
        id: `project:${activeProject.id}:dependencies`,
        title: "Dependencies",
        scope: "project",
        scopeLabel: projectScopeLabel,
        badge: projectBadge,
        description: "Inspect and retry dependency preparations for delivery sandboxes.",
        hash: `#settings/projects/${encodedProject}/dependencies`,
        keywords: ["dependencies", "delivery", "preparations", "packages", "cache"],
      },
      {
        id: `project:${activeProject.id}:telemetry`,
        title: "Telemetry & Signals",
        scope: "project",
        scopeLabel: projectScopeLabel,
        badge: projectBadge,
        description: "Configure OTLP telemetry endpoints and Signals applications.",
        hash: `#settings/projects/${encodedProject}/telemetry`,
        keywords: ["telemetry", "signals", "otlp", "traces", "metrics", "logs", "observability"],
      },
    );

    if (canManageAccess) {
      entries.push(
        {
          id: `project:${activeProject.id}:knowledge`,
          title: "Knowledge settings",
          scope: "project",
          scopeLabel: projectScopeLabel,
          badge: projectBadge,
          description: "Configure project knowledge settings and maintenance.",
          hash: `#settings/projects/${encodedProject}/knowledge`,
          keywords: ["knowledge", "docs", "maintenance", "knowledge settings"],
        },
        {
          id: `project:${activeProject.id}:access`,
          title: "Project access",
          scope: "project",
          scopeLabel: projectScopeLabel,
          badge: projectBadge,
          description: "Manage member, group, and role access for this project.",
          hash: `#settings/projects/${encodedProject}/access`,
          keywords: ["access", "permissions", "roles", "grants", "members"],
        },
      );
    }
  }

  // Organization settings (ONLY when user has org-admin permission, matching SettingsPanel.tsx)
  if (managesOrg) {
    entries.push(
      {
        id: "org:agents",
        title: "Organization agents & Integrations",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Manage organization integrations, Slack, and external prototype sharing.",
        hash: "#settings/organization-agents",
        keywords: ["agents", "integrations", "slack", "external prototype sharing", "organization agents"],
      },
      {
        id: "org:slack",
        title: "Slack integration",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Connect Slack to route workspace channels and direct messages.",
        hash: "#settings/organization-agents",
        keywords: ["slack", "integrations", "chat", "channels", "bot", "notifications"],
      },
      {
        id: "org:external-prototype-sharing",
        title: "External prototype sharing",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Allow or restrict publicly shareable prototype links.",
        hash: "#settings/organization-agents",
        keywords: ["external prototype sharing", "prototype", "share links", "public links", "sharing"],
      },
      {
        id: "org:source",
        title: "Organization source",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Manage organization GitHub App installations and Git source connections.",
        hash: "#settings/organization-source",
        keywords: ["source", "github", "github app", "our git", "repositories", "organization source"],
      },
      {
        id: "org:people",
        title: "People & Invites",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Manage organization members and invitations.",
        hash: "#settings/people",
        keywords: ["people", "members", "invites", "invitations", "users", "team"],
      },
      {
        id: "org:sign-in",
        title: "Sign-in & SSO",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Configure SSO, OIDC, and organization sign-in providers.",
        hash: "#settings/sign-in",
        keywords: ["sign-in", "sso", "oidc", "saml", "identity", "login", "authentication"],
      },
      {
        id: "org:units",
        title: "Business units",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Organize projects into business units.",
        hash: "#settings/units",
        keywords: ["business units", "units", "departments", "teams"],
      },
      {
        id: "org:projects",
        title: "Organization projects",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "View and manage organization projects.",
        hash: "#settings/projects",
        keywords: ["projects", "workspace projects", "archive"],
      },
      {
        id: "org:groups",
        title: "Groups",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Manage organization groups for access control.",
        hash: "#settings/groups",
        keywords: ["groups", "teams", "access"],
      },
      {
        id: "org:roles",
        title: "Roles",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Manage custom and built-in organization roles.",
        hash: "#settings/roles",
        keywords: ["roles", "permissions", "rbac"],
      },
      {
        id: "org:activity",
        title: "Activity",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Review organization audit log and administrative activity.",
        hash: "#settings/activity",
        keywords: ["activity", "audit", "audit log", "history", "events"],
      },
      {
        id: "org:usage",
        title: "Usage & Billing",
        scope: "organization",
        scopeLabel: "Settings · Organization",
        badge: "Organization",
        description: "Review model and environment usage, estimated costs, and billing.",
        hash: "#settings/usage",
        keywords: ["usage", "billing", "costs", "spend", "credits", "tokens", "invoice"],
      },
    );
  }

  return entries;
}

/** Searches visible Settings entries using the shared ranked fuzzy/partial matcher.
 * @param {string} query
 * @param {{ session?: SettingsSearchSession | null; orgId?: string; projectId?: string }} context
 * @returns {{ entry: SettingsSearchEntry; score: number }[]} */
export function searchSettings(query, context = {}) {
  const entries = buildSettingsSearchIndex(context);
  const trimmed = (query || "").trim();
  if (!trimmed) {
    return entries.map(entry => ({ entry, score: 1 }));
  }

  const ranked = [];
  for (let index = 0; index < entries.length; index += 1) {
    const entry = entries[index];
    const score = scoreSearchMatch(trimmed, entry.title, [
      entry.scopeLabel,
      entry.badge,
      entry.description,
      ...entry.keywords,
    ]);
    if (score > 0) {
      ranked.push({ entry, score, index });
    }
  }

  ranked.sort((a, b) => b.score - a.score || a.index - b.index);
  return ranked.map(({ entry, score }) => ({ entry, score }));
}

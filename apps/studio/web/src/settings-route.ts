import type { OrganizationPage } from "./admin/admin-types";
import { effectiveHash } from "./navigation.mjs";

export type SettingsPage = "web-search" | "profile" | "source" | "delivery" | "build" | "dependencies" | "knowledge" | "variables" | "telemetry" | "alerts" | "github" | "github-organization" | "personal-source" | "instance-source" | "organization-source" | "organization-agents" | "personal-inference" | "instance-inference" | "updates" | "secrets" | "appearance" | "security" | "identity" | "sign-in" | "integrations" | "agents" | "providers" | "networks" | "build-providers" | "models" | "usage" | OrganizationPage;

// Keep existing bookmarks/callbacks resolving to the page that now owns their work.
// `dependencies` stays its own address: it is the Dependencies tab of Delivery.
export function canonicalSettingsPage(page: SettingsPage): SettingsPage {
  return page === "identity" ? "people" : page === "github" ? "personal-source" : page === "github-organization" ? "organization-source" : page === "integrations" ? "organization-agents" : page;
}

// Deep link: `#settings`, `#settings/<page>`, or `#settings/projects/<id>/<page>`.
// Returns null when the hash is not a settings link,
// "" for the default page. Unknown or hidden pages fall back to Appearance in the panel.
export function settingsPageFromHash(hash = window.location.hash): SettingsPage | "" | null {
  const project = /^#settings\/projects\/([^/]+)\/(source|delivery|knowledge|build|dependencies|variables|telemetry|access)(?:\?.*)?$/.exec(hash);
  if (project) return settingsProjectFromHash(hash) ? canonicalSettingsPage(project[2] as SettingsPage) : null;
  const match = /^#settings(?:\/([\w-]+))?(?:\?.*)?$/.exec(hash);
  return match ? (match[1] ? canonicalSettingsPage(match[1] as SettingsPage) : "") : null;
}

export type SettingsTab = "connections" | "models";

export function settingsProjectFromHash(hash = window.location.hash): string | null {
  const match = /^#settings\/projects\/([^/]+)\/(source|delivery|knowledge|build|dependencies|variables|telemetry|access)(?:\?.*)?$/.exec(hash);
  try { return match ? decodeURIComponent(match[1]) : null; } catch { return null; }
}

export function settingsTabFromHash(hash = window.location.hash): SettingsTab | null {
  if (settingsPageFromHash(hash) === null) return null;
  const queryIndex = hash.indexOf("?");
  if (queryIndex < 0) return null;
  const tab = new URLSearchParams(hash.slice(queryIndex + 1)).get("tab");
  return tab === "connections" || tab === "models" ? tab : null;
}

// The person a project's Access link asks to give access to (`?member=<id>`), so Add access opens with them chosen.
export function settingsMemberFromHash(hash = window.location.hash): string | null {
  if (settingsPageFromHash(hash) !== "access" || !settingsProjectFromHash(hash)) return null;
  const member = new URLSearchParams(hash.slice(hash.indexOf("?") + 1)).get("member");
  return member && /^[0-9a-f-]{36}$/i.test(member) ? member : null;
}

// The application a Telemetry link asks to add (`?add=<name>&environment=<name>`), so Add application opens filled in.
export type AskedApplication = { name: string; environment: string };
export function settingsApplicationFromHash(hash = window.location.hash): AskedApplication | null {
  if (settingsPageFromHash(hash) !== "telemetry" || !settingsProjectFromHash(hash) || !hash.includes("?")) return null;
  const query = new URLSearchParams(hash.slice(hash.indexOf("?") + 1));
  return query.has("add") ? { name: query.get("add") ?? "", environment: query.get("environment") ?? "" } : null;
}

// The app rewrites settings links once it opens them, so the person or application a link names
// is kept here from the moment it arrives, for the project it names, until its form is used or
// closed or Settings is left.
let askedMember: { project: string; member: string } | null = null;
let askedApplication: { project: string; application: AskedApplication } | null = null;
function rememberSettingsLink() {
  const member = settingsMemberFromHash();
  const project = settingsProjectFromHash();
  const application = settingsApplicationFromHash();
  if (member && project) askedMember = { project, member };
  if (application && project) askedApplication = { project, application };
  // Leaving Settings ends the link's visit: a page opened later starts as usual.
  if (settingsPageFromHash() === null) askedMember = askedApplication = null;
}
if (typeof window !== "undefined") {
  rememberSettingsLink();
  window.addEventListener("hashchange", rememberSettingsLink);
}

export function settingsMemberFor(project: string): string | null {
  return askedMember?.project === project ? askedMember.member : null;
}

export function clearSettingsMember() {
  askedMember = null;
}

export function settingsApplicationFor(project: string): AskedApplication | null {
  return askedApplication?.project === project ? askedApplication.application : null;
}

export function clearSettingsApplication() {
  askedApplication = null;
}

// Hash of the page beneath the open panel. One panel per app, so module state is enough.
let beneathHash = "";
let pendingLinkReturn: string | null = null;

export function setSettingsBeneathHash(hash: string) {
  beneathHash = hash;
}

export function recordSettingsLinkReturn(fromHash: string) {
  if (settingsPageFromHash() !== null && settingsPageFromHash(fromHash) === null) {
    pendingLinkReturn = fromHash;
  }
}

export function consumeSettingsLinkReturn(): string | null {
  const value = pendingLinkReturn;
  pendingLinkReturn = null;
  return value;
}

// True when a navigation leaves Settings for the exact page beneath it (Back, or close in the UI):
// that page already shows this route, so the app should only close the modal, not re-route.
export function leavesSettingsToPageBeneath(event: { oldURL: string }) {
  return settingsPageFromHash(new URL(event.oldURL).hash) !== null && effectiveHash() === beneathHash;
}

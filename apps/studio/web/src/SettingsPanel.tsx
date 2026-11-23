import { OrganizationAdmin, type OrganizationPage } from "./admin/OrganizationAdmin";
import { UsagePage } from "./admin/UsagePage";
import { isOrganizationPage } from "./admin/admin-types";
import { useEffect, useRef, useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Bell, Package, Radio, BadgeCheck, Building2, CloudDownload, Cpu, SlidersHorizontal, Fingerprint, Folder, GitBranch, History, LockKeyhole, Monitor, Moon, Plug, Shield, Sun, SunMoon, UserRound, Users, Receipt, X, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/sonner";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageTabs } from "./components/PageTabs";
import { DividedList } from "./components/DividedList";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { setAppearance } from "./appearance.mjs";
import { useAppearanceMode } from "./useAppearanceMode";
import "./settings-panel.css";
import { Infrastructure } from "./Infrastructure";
import { Providers } from "./Providers";
import { Models } from "./Models";
import { PillPicker } from "./components/PillPicker";
import { ProjectPicker } from "./components/ProjectPicker";
import { AgentConnections } from "./AgentConnections";
import { GitConnections } from "./GitConnections";
import { GitHubAccount, GitHubOrganization } from "./GitHubSettings";
import { SlackSettings } from "./SlackSettings";
import { SlackDecisions } from "./SlackDecisions";
import { SourceSettings } from "./SourceSettings";
import { SignInSettings } from "./admin/SignInSettings";
import { AccountSecurity } from "./AccountSecurity";

import { Alerts } from "./Alerts";
import { TelemetrySettings } from "./TelemetrySettings";
import { SystemUpdates } from "./SystemUpdates";
import { ProjectVariables } from "./ProjectVariables";
import { DependencyPreparations } from "./DependencyPreparations";
import { useAuth } from "./auth/AuthBoundary";

export type SettingsPage = "source" | "dependencies" | "variables" | "telemetry" | "alerts" | "github" | "github-organization" | "updates" | "appearance" | "security" | "identity" | "sign-in" | "integrations" | "agents" | "providers" | "networks" | "build-providers" | "models" | "usage" | OrganizationPage;

type SettingsNavItem = { id: SettingsPage; label: string; icon: LucideIcon };
const personalPages: SettingsNavItem[] = [
  { id: "appearance", label: "Appearance", icon: SunMoon },
  { id: "security", label: "Security", icon: Shield },
  { id: "agents", label: "Agents", icon: Plug },
  { id: "github", label: "Source", icon: GitBranch },
];
const organizationPages: SettingsNavItem[] = [
  { id: "people", label: "People", icon: UserRound },
  { id: "sign-in", label: "Sign-in", icon: Fingerprint },
  { id: "units", label: "Business units", icon: Building2 },
  { id: "projects", label: "Projects", icon: Folder },
  { id: "groups", label: "Groups", icon: Users },
  { id: "roles", label: "Roles", icon: BadgeCheck },
  { id: "access", label: "Access", icon: LockKeyhole },
  { id: "activity", label: "Activity", icon: History },
  { id: "usage", label: "Usage", icon: Receipt },
];
const projectPages: SettingsNavItem[] = [
  { id: "source", label: "Source", icon: GitBranch },
  { id: "dependencies", label: "Dependencies", icon: Package },
  { id: "variables", label: "Variables and secrets", icon: LockKeyhole },
  { id: "telemetry", label: "Telemetry", icon: Radio },
];
const instancePages: SettingsNavItem[] = [
  { id: "alerts", label: "Alerts", icon: Bell },
  { id: "networks", label: "Networks", icon: Plug },
  { id: "build-providers", label: "Build providers", icon: Package },
  { id: "providers", label: "Providers", icon: Cpu },
  { id: "models", label: "Models", icon: SlidersHorizontal },
  { id: "integrations", label: "Integrations", icon: Plug },
  { id: "updates", label: "Updates", icon: CloudDownload },
];

// Keep existing bookmarks/callbacks resolving to the page that now owns their work.
export function canonicalSettingsPage(page: SettingsPage): SettingsPage {
  return page === "identity" ? "people" : page === "github-organization" ? "integrations" : page;
}

// Deep link: `#settings`, `#settings/<page>`, or `#settings/projects/<id>/<page>`.
// Returns null when the hash is not a settings link,
// "" for the default page. Unknown or hidden pages fall back to Appearance in the panel.
export function settingsPageFromHash(hash = window.location.hash): SettingsPage | "" | null {
  const project = /^#settings\/projects\/([^/]+)\/(source|dependencies|variables|telemetry)(?:\?.*)?$/.exec(hash);
  if (project) return settingsProjectFromHash(hash) ? project[2] as SettingsPage : null;
  const match = /^#settings(?:\/([\w-]+))?$/.exec(hash);
  return match ? (match[1] ? canonicalSettingsPage(match[1] as SettingsPage) : "") : null;
}
export function settingsProjectFromHash(hash = window.location.hash): string | null {
  const match = /^#settings\/projects\/([^/]+)\/(source|dependencies|variables|telemetry)(?:\?.*)?$/.exec(hash);
  try { return match ? decodeURIComponent(match[1]) : null; } catch { return null; }
}
// replaceState fires no hashchange, so the page under the modal keeps its own hash route.
const replaceHash = (hash: string) => history.replaceState(history.state, "", `${location.pathname}${location.search}${hash}`);
// Hash of the page beneath the open panel. One panel per app, so module state is enough.
let beneathHash = "";
// True when a hashchange leaves Settings for the page beneath it (Back, or close in the UI):
// that page already shows this hash, so the app should only close the modal, not re-route.
export function leavesSettingsToPageBeneath(event: HashChangeEvent) {
  return settingsPageFromHash(new URL(event.oldURL).hash) !== null && location.hash === beneathHash;
}

export function SettingsPanel({ open, onOpenChange, orgId, projectId, initialPage, initialProjectId }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  projectId: string;
  initialPage?: SettingsPage;
  initialProjectId?: string;
}) {
  const { session } = useAuth();
  const [selected, setPage] = useState<SettingsPage>("appearance");
  const [settingsProjectId, setSettingsProjectId] = useState(initialProjectId ?? projectId);
  useEffect(() => { setSettingsProjectId(initialProjectId ?? projectId); }, [orgId, projectId, initialProjectId]);
  const mode = useAppearanceMode();
  useEffect(() => { if (open && initialPage) setPage(canonicalSettingsPage(initialPage)); }, [open, initialPage]);
  // Settings always sits on its own history entry, so Back closes it and the page beneath keeps its hash.
  const backOnClose = useRef(false);
  const linkReturn = useRef<string | null>(null);
  useEffect(() => {
    // A settings link followed in this tab (paste, Forward) replaced this hash; remember it for close.
    const remember = (event: HashChangeEvent) => {
      const from = new URL(event.oldURL).hash;
      if (settingsPageFromHash() !== null && settingsPageFromHash(from) === null) linkReturn.current = from;
    };
    window.addEventListener("hashchange", remember);
    return () => window.removeEventListener("hashchange", remember);
  }, []);
  useEffect(() => {
    if (!open) return;
    const fromLink = settingsPageFromHash() !== null;
    beneathHash = fromLink ? linkReturn.current ?? "" : location.hash;
    // Only a page that loaded straight onto a settings link has no entry beneath to go back to.
    backOnClose.current = !fromLink || linkReturn.current !== null;
    linkReturn.current = null;
    if (!fromLink) history.pushState(history.state, "", `${location.pathname}${location.search}#settings`);
    // Closing goes Back and keeps this entry's settings hash, so Forward reopens the same page.
    // Without an entry beneath (loaded on a link), close in place by restoring the hash.
    return () => { if (!backOnClose.current && settingsPageFromHash() !== null) replaceHash(beneathHash); };
  }, [open]);
  // The server enforces every page; the nav only hides pages the session cannot use.
  const managesOrg = !!session.organizations.find(o => o.id === orgId)?.canManageOrganization;
  const projects = session.projects.filter(p => p.orgId === orgId && !p.archived);
  const hasProject = projects.length > 0;
  // A link can name a project this session cannot see: it opens Appearance, and the next project page opens the first project.
  const unknownProject = !!settingsProjectId && !projects.some(project => project.id === settingsProjectId);
  const activeProjectId = unknownProject ? projects[0]?.id ?? "" : settingsProjectId || projects[0]?.id || "";
  const canManageAccess = !!projects.find(project => project.id === activeProjectId)?.canManageAccess;
  const canManageSource = !!projects.find(project => project.id === activeProjectId)?.canManageSource;
  const orgPages = orgId ? organizationPages.filter(item => item.id === "access" ? canManageAccess : managesOrg) : [];
  // Every project member reads Dependencies and Telemetry; their actions check project permissions. Source also shows for a member who manages the project's repositories.
  const projPages = !orgId || !hasProject ? [] : managesOrg ? projectPages : projectPages.filter(p => p.id === "dependencies" || p.id === "telemetry" || (p.id === "source" && canManageSource));
  const instPages = instancePages.filter(p => ["updates", "networks", "build-providers"].includes(p.id) ? session.canManageInstance : p.id === "integrations" ? !!orgId && managesOrg : true);
  const visible = [...personalPages, ...orgPages, ...projPages, ...instPages].map(item => item.id);
  const selectedProjectPage = projectPages.some(item => item.id === selected);
  const page: SettingsPage = visible.includes(selected) && (!selectedProjectPage || !unknownProject) ? selected : "appearance";
  const onProjectPage = projectPages.some(item => item.id === page);
  const destination = onProjectPage ? `projects/${encodeURIComponent(activeProjectId)}/${page}` : page;
  useEffect(() => { if (open) replaceHash(`#settings/${destination}`); }, [open, destination]);
  const openPage = (id: SettingsPage) => { if (unknownProject) setSettingsProjectId(activeProjectId); setPage(id); };
  // Choosing a project from another page opens that project's first page.
  const chooseProject = (id: string) => { setSettingsProjectId(id); if (!onProjectPage) setPage(projPages[0].id); };
  const projectPicker = (variant?: "field") => <ProjectPicker projects={projects} value={activeProjectId} onChange={chooseProject} variant={variant} />;
  const navItem = ({ id, label, icon: Icon }: SettingsNavItem) => <Button key={id} variant="ghost" className="nav-row"
    aria-current={page === id ? "page" : undefined}
    onClick={() => openPage(id)}><Icon size={16} aria-hidden="true" /><span className="min-w-0 truncate" title={label}>{label}</span></Button>;

  // Esc that a control inside already handled (an inline edit, an open row panel) does not close Settings.
  return <Dialog.Root open={open} onOpenChange={(next, details) => {
    if (!next && details.reason === "escape-key" && details.event.defaultPrevented) { details.cancel(); return; }
    // Closing in the UI drops the entry pushed on open, so Forward cannot reopen a stale panel.
    if (!next && backOnClose.current) history.back();
    onOpenChange(next);
  }}>
    <Dialog.Portal>
      <Dialog.Backdrop className="settings-backdrop" />
      <Dialog.Popup className="settings-panel" aria-describedby={undefined}>
        <aside className="settings-navigation">
          <Dialog.Title>Settings</Dialog.Title>
          <nav aria-label="Settings pages" className="settings-page-links">
            <section aria-labelledby="personal-settings-label" className="settings-navigation-group">
              <h3 id="personal-settings-label">Personal</h3>
              {personalPages.map(item => navItem(item))}
            </section>
            {instPages.length > 0 && <section aria-label="Instance settings" className="settings-navigation-group">
              <h3>Instance</h3>
              {instPages.map(item => navItem(item))}
            </section>}
            {projPages.length > 0 && <section aria-labelledby="project-settings-label" className="settings-navigation-group">
              <h3 id="project-settings-label">Project</h3>
              {projectPicker()}
              {projPages.map(item => navItem(item))}
            </section>}
            {orgPages.length > 0 && <section aria-labelledby="organization-settings-label" className="settings-navigation-group">
              <h3 id="organization-settings-label">Organization</h3>
              {orgPages.map(item => navItem(item))}
            </section>}
          </nav>
          <div className="settings-mobile-pages">
            <PillPicker variant="field" ariaLabel="Settings page" value={page} onChange={value => openPage(value as SettingsPage)} options={[
              ...[...personalPages, ...instPages].map(item => ({ value: item.id, label: item.label })),
              // Without section headings, "Project" tells the project Source from the personal one.
              ...projPages.map(item => ({ value: item.id, label: `Project · ${item.label}` })),
              ...orgPages.map(item => ({ value: item.id, label: item.label })),
            ]} />
            {onProjectPage && projectPicker("field")}
          </div>
        </aside>
        <div className="settings-content" key={`${orgId}:${page}`}>
          <PageContent spacing="responsive" align="start">
            {isOrganizationPage(page) && orgId && <OrganizationAdmin key={page === "access" ? activeProjectId : page} orgId={orgId} projectId={activeProjectId} page={page} />}
            {open && page === "updates" && <SystemUpdates />}
            {open && page === "alerts" && <Alerts onOpenAgents={() => setPage("agents")} />}
            {open && page === "security" && <AccountSecurity />}
            {open && page === "sign-in" && orgId && <SignInSettings orgId={orgId} />}
            {open && page === "usage" && orgId && <UsagePage orgId={orgId} />}
            {open && page === "providers" && <Providers />}
            {open && page === "networks" && <Infrastructure key="networks" kind="networks" />}
            {open && page === "build-providers" && <Infrastructure key="builds" kind="builds" />}
            {open && page === "models" && <Models onOpenProviders={()=>setPage("providers")} />}
            {open && page === "agents" && <div className="grid grid-cols-1 gap-8"><AgentConnections orgId={orgId} /><GitConnections /></div>}
            {open && page === "github" && <GitHubAccount />}
            {open && page === "integrations" && orgId && <section className="grid gap-5"><PanelContentHeader title="Integrations" /><GitHubOrganization orgId={orgId} manageApp={session.canManageInstance} /><SlackSettings orgId={orgId} projects={projects} /><SlackDecisions orgId={orgId} /></section>}
            {open && page === "source" && orgId && <SourceSettings orgId={orgId} projectId={activeProjectId} />}
            {open && page === "dependencies" && orgId && <DependencyPreparations key={activeProjectId} orgId={orgId} projectId={activeProjectId} />}
            {open && page === "variables" && orgId && <ProjectVariables orgId={orgId} projectId={activeProjectId} />}
            {open && page === "telemetry" && orgId && <TelemetrySettings key={activeProjectId} orgId={orgId} projectId={activeProjectId} canManageAccess={canManageAccess} />}
            {page === "appearance" && <>
              <PanelContentHeader title="Appearance" />
              <SettingsSection>
                <DividedList as="div" card>
                  <SettingsRow label="Mode" control={<PageTabs ariaLabel="Appearance mode" value={mode} onChange={value => {
                    let saved = false;
                    try { saved = setAppearance(value, window, document); } catch { /* reported below as not saved */ }
                    if (saved) toast.dismiss("settings:appearance"); else toast.error("Appearance changed, but could not be saved.", { id: "settings:appearance" });
                  }} items={[
                    { value: "system", label: <><Monitor size={16} />System</> },
                    { value: "light", label: <><Sun size={16} />Light</> },
                    { value: "dark", label: <><Moon size={16} />Dark</> },
                  ]} />} />
                </DividedList>
              </SettingsSection>
            </>}
          </PageContent>
        </div>
        <Dialog.Close render={<Button variant="ghost" size="icon" className="settings-close" aria-label="Close settings" />}>
          <X size={18} />
        </Dialog.Close>
      </Dialog.Popup>
    </Dialog.Portal>
  </Dialog.Root>;
}

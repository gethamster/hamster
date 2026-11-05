import { OrganizationAdmin, type OrganizationPage } from "./admin/OrganizationAdmin";
import { isOrganizationPage } from "./admin/admin-types";
import { useEffect, useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Camera, Radio, BadgeCheck, Building2, Clock, CloudDownload, Package, Cpu, SlidersHorizontal, Fingerprint, Folder, GitBranch, History, LockKeyhole, Monitor, Moon, Plug, Shield, Sun, SunMoon, UserRound, Users, X, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageTabs } from "./components/PageTabs";
import { DividedList } from "./components/DividedList";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { APPEARANCE_EVENT, readAppearance, setAppearance } from "./appearance.mjs";
import "./settings-panel.css";
import { Providers } from "./Providers";
import { Models } from "./Models";
import { PillPicker } from "./components/PillPicker";
import { AgentConnections } from "./AgentConnections";
import { GitHubAccount } from "./GitHubSettings";
import { SourceSettings } from "./SourceSettings";
import { IntelligenceRoutines } from "./IntelligenceRecords";
import { IdentitySettings } from "./admin/IdentitySettings";
import { AccountSecurity } from "./AccountSecurity";

import { TelemetrySettings } from "./TelemetrySettings";
import { SystemUpdates } from "./SystemUpdates";
import { ManagedReleases } from "./ManagedReleases";
import { ProjectVariables } from "./ProjectVariables";
import { ProjectSnapshots } from "./ProjectSnapshots";
import { useAuth } from "./auth/AuthBoundary";

export type SettingsPage = "releases" | "snapshots" | "variables" | "telemetry" | "github" | "github-organization" | "updates" | "appearance" | "security" | "identity" | "agents" | "routines" | "providers" | "models" | OrganizationPage;
type SettingsNavItem = { id: SettingsPage; label: string; icon: LucideIcon };
const personalPages: SettingsNavItem[] = [
  { id: "appearance", label: "Appearance", icon: SunMoon },
  { id: "security", label: "Security", icon: Shield },
  { id: "agents", label: "Agents", icon: Plug },
  { id: "github", label: "Source", icon: GitBranch },
  { id: "routines", label: "Routines", icon: Clock },
];
const organizationPages: SettingsNavItem[] = [
  { id: "identity", label: "Identity", icon: Fingerprint },
  { id: "people", label: "People", icon: UserRound },
  { id: "units", label: "Business units", icon: Building2 },
  { id: "projects", label: "Projects", icon: Folder },
  { id: "groups", label: "Groups", icon: Users },
  { id: "roles", label: "Roles", icon: BadgeCheck },
  { id: "access", label: "Access", icon: LockKeyhole },
  { id: "activity", label: "Activity", icon: History },
  { id: "github-organization", label: "Source", icon: GitBranch },
  { id: "releases", label: "Releases", icon: Package },
  { id: "snapshots", label: "Sandbox snapshot", icon: Camera },
  { id: "variables", label: "Variables and Secrets", icon: LockKeyhole },
  { id: "telemetry", label: "Telemetry", icon: Radio },
];
const installationPages: SettingsNavItem[] = [{ id: "updates", label: "Updates", icon: CloudDownload }];

export function SettingsPanel({ open, onOpenChange, orgId, projectId, initialPage }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  projectId: string;
  initialPage?: SettingsPage;
}) {
  const { session } = useAuth();
  const [selected, setPage] = useState<SettingsPage>("appearance");
  const [mode, setMode] = useState(() => {
    try { return readAppearance(window.localStorage); } catch { return "system"; }
  });
  const [error, setError] = useState("");
  useEffect(() => { if (open && initialPage) setPage(initialPage); }, [open, initialPage]);
  useEffect(() => {
    const change = (event: Event) => setMode((event as CustomEvent).detail);
    window.addEventListener(APPEARANCE_EVENT, change);
    return () => window.removeEventListener(APPEARANCE_EVENT, change);
  }, []);
  // The server enforces every page; the nav only hides pages the session cannot use.
  const managesOrg = !!session.organizations.find(o => o.id === orgId)?.canManageOrganization;
  const hasProject = session.projects.some(p => p.orgId === orgId);
  const orgPages = !orgId ? [] : managesOrg ? organizationPages : organizationPages.filter(p => (p.id === "telemetry" || p.id === "snapshots") && hasProject);
  const instPages = session.canManageInstance ? installationPages : [];
  const visible = ["providers", "models", ...[...personalPages, ...orgPages, ...instPages].map(item => item.id)];
  const page: SettingsPage = visible.includes(selected) ? selected : "appearance";
  const navItem = ({ id, label, icon: Icon }: SettingsNavItem) => <Button key={id} variant="ghost" className="nav-row"
    aria-current={page === id ? "page" : undefined} onClick={() => setPage(id)}><Icon size={16} aria-hidden="true" /><span className="min-w-0 truncate" title={label}>{label}</span></Button>;

  // Esc that a control inside already handled (an inline edit, an open row panel) does not close Settings.
  return <Dialog.Root open={open} onOpenChange={(next, details) => {
    if (!next && details.reason === "escape-key" && details.event.defaultPrevented) { details.cancel(); return; }
    onOpenChange(next);
  }}>
    <Dialog.Portal>
      <Dialog.Backdrop className="settings-backdrop" />
      <Dialog.Popup className="settings-panel" aria-describedby={undefined}>
        <aside className="settings-navigation">
          <Dialog.Title>Settings</Dialog.Title>
          <nav aria-label="Settings pages" className="settings-page-links">
            <section className="settings-navigation-group">{navItem({id:"providers",label:"Providers",icon:Cpu})}{navItem({id:"models",label:"Models",icon:SlidersHorizontal})}</section>
            <section aria-labelledby="personal-settings-label" className="settings-navigation-group">
              <h3 id="personal-settings-label">Personal</h3>
              {personalPages.map(navItem)}
            </section>
            {orgPages.length > 0 && <section aria-labelledby="organization-settings-label" className="settings-navigation-group">
              <h3 id="organization-settings-label">Organization</h3>
              {orgPages.map(navItem)}
            </section>}
            {instPages.length > 0 && <section aria-label="Installation settings" className="settings-navigation-group">
              <h3>Installation</h3>
              {instPages.map(navItem)}
            </section>}
          </nav>
          <div className="settings-mobile-pages">
            <PillPicker variant="field" ariaLabel="Settings page" value={page} onChange={value=>setPage(value as SettingsPage)} options={[
              {value:'providers',label:'Providers'}, {value:'models',label:'Models'}, ...personalPages.map(item=>({value:item.id,label:item.label})),
              ...orgPages.map(item=>({value:item.id,label:item.label})),
              ...instPages.map(item=>({value:item.id,label:item.label})),
            ]}/>
          </div>
        </aside>
        <div className="settings-content" key={`${orgId}:${page}`}>
          <PageContent spacing="responsive" align="start">
            {isOrganizationPage(page) && orgId && <OrganizationAdmin orgId={orgId} projectId={projectId} page={page} />}
            {open && page === "telemetry" && orgId && <TelemetrySettings orgId={orgId} />}
            {open && page === "updates" && <SystemUpdates />}
            {open && page === "security" && <AccountSecurity />}
            {open && page === "identity" && orgId && <IdentitySettings orgId={orgId} />}
            {open && page === "providers" && <Providers />}
            {open && page === "models" && <Models onOpenProviders={()=>setPage("providers")} />}
            {open && page === "agents" && <AgentConnections orgId={orgId} />}
            {open && page === "github" && <GitHubAccount />}
            {open && page === "github-organization" && orgId && <SourceSettings orgId={orgId} />}
            {open && page === "releases" && orgId && <ManagedReleases orgId={orgId} projectId={projectId} />}
            {open && page === "snapshots" && orgId && <ProjectSnapshots orgId={orgId} projectId={projectId} />}
            {open && page === "variables" && orgId && <ProjectVariables orgId={orgId} projectId={projectId} />}
            {open && page === "routines" && <IntelligenceRoutines orgId={orgId}/>}
            {page === "appearance" && <>
              <PanelContentHeader title="Appearance" />
              <SettingsSection>
                <DividedList as="div" card>
                  <SettingsRow label="Mode" control={<PageTabs ariaLabel="Appearance mode" value={mode} onChange={value => {
                    try {
                      const saved = setAppearance(value, window, document);
                      setError(saved ? "" : "Appearance changed, but could not be saved.");
                    } catch { setError("Appearance changed, but could not be saved."); }
                  }} items={[
                    { value: "system", label: <><Monitor size={16} />System</> },
                    { value: "light", label: <><Sun size={16} />Light</> },
                    { value: "dark", label: <><Moon size={16} />Dark</> },
                  ]} />} />
                </DividedList>
              </SettingsSection>
              {error && <p role="alert">{error}</p>}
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

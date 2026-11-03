import { OrganizationAdmin, type OrganizationPage } from "./admin/OrganizationAdmin";
import { isOrganizationPage, pageTitles } from "./admin/admin-types";
import { useEffect, useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Activity, Radio, BadgeCheck, Building2, Clock, CloudDownload, Cpu, Fingerprint, Folder, GitBranch, History, LockKeyhole, Monitor, Moon, Plug, Shield, Sun, SunMoon, Terminal, UserRound, Users, X, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageTabs } from "./components/PageTabs";
import { DividedList } from "./components/DividedList";
import { SettingsRow, SettingsSection } from "./components/SettingsSection";
import { APPEARANCE_EVENT, readAppearance, setAppearance } from "./appearance.mjs";
import "./settings-panel.css";
import { ModelConnections } from "./ModelConnections";
import { AgentConnections } from "./AgentConnections";
import { CodingSubscriptions } from "./CodingSubscriptions";
import { GitHubAccount, GitHubOrganization } from "./GitHubSettings";
import { IntelligenceRoutines } from "./IntelligenceRecords";
import { IdentitySettings } from "./admin/IdentitySettings";
import { AccountSecurity } from "./AccountSecurity";

import { TelemetrySettings } from "./TelemetrySettings";
import { SystemUpdates } from "./SystemUpdates";

export type SettingsPage = "telemetry" | "signals" | "updates" | "appearance" | "security" | "identity" | "agents" | "coding" | "github" | "routines" | "models" | "github-organization" | OrganizationPage;
type SettingsNavItem = { id: SettingsPage; label: string; icon: LucideIcon };
const personalPages: SettingsNavItem[] = [
  { id: "appearance", label: "Appearance", icon: SunMoon },
  { id: "security", label: "Security", icon: Shield },
  { id: "agents", label: "Agents", icon: Plug },
  { id: "coding", label: "Coding subscriptions", icon: Terminal },
  { id: "github", label: "GitHub", icon: GitBranch },
  { id: "routines", label: "Routines", icon: Clock },
];
const adminIcons: Record<OrganizationPage, LucideIcon> = {
  people: UserRound, units: Building2, projects: Folder, groups: Users, roles: BadgeCheck, access: LockKeyhole, activity: History,
};
const organizationPages: SettingsNavItem[] = [
  { id: "identity", label: "Identity", icon: Fingerprint },
  { id: "models", label: "Models", icon: Cpu },
  { id: "github-organization", label: "GitHub", icon: GitBranch },
  { id: "telemetry", label: "Telemetry", icon: Radio },
  { id: "signals", label: "Signals", icon: Activity },
  // Admin pages and their labels come from admin-types.ts, which OrganizationAdmin also titles from.
  ...(Object.entries(pageTitles) as [OrganizationPage, string][]).map(([id, label]) => ({ id, label, icon: adminIcons[id] })),
];
const installationPages: SettingsNavItem[] = [{ id: "updates", label: "Updates", icon: CloudDownload }];

export function SettingsPanel({ open, onOpenChange, orgId, initialPage }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  orgId: string;
  initialPage?: SettingsPage;
}) {
  const [page, setPage] = useState<SettingsPage>("appearance");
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
  const navItem = ({ id, label, icon: Icon }: SettingsNavItem) => <Button key={id} variant="ghost" className="nav-row"
    aria-current={page === id ? "page" : undefined} onClick={() => setPage(id)}><Icon size={16} aria-hidden="true" /><span className="min-w-0 truncate" title={label}>{label}</span></Button>;
  const options = (items: SettingsNavItem[]) => items.map(({ id, label }) => <option key={id} value={id}>{label}</option>);

  return <Dialog.Root open={open} onOpenChange={onOpenChange}>
    <Dialog.Portal>
      <Dialog.Backdrop className="settings-backdrop" />
      <Dialog.Popup className="settings-panel" aria-describedby={undefined}>
        <aside className="settings-navigation">
          <Dialog.Title>Settings</Dialog.Title>
          <nav aria-label="Settings pages" className="settings-page-links">
            <section aria-labelledby="personal-settings-label" className="settings-navigation-group">
              <h3 id="personal-settings-label">Personal</h3>
              {personalPages.map(navItem)}
            </section>
            {orgId && <section aria-labelledby="organization-settings-label" className="settings-navigation-group">
              <h3 id="organization-settings-label">Organization</h3>
              {organizationPages.map(navItem)}
            </section>}
            <section aria-label="Installation settings" className="settings-navigation-group">
              <h3>Installation</h3>
              {installationPages.map(navItem)}
            </section>
          </nav>
          <label className="settings-mobile-pages">
            <span className="sr-only">Settings page</span>
            <select value={page} onChange={event => setPage(event.target.value as SettingsPage)}>
              <optgroup label="Personal">{options(personalPages)}</optgroup>
              {orgId && <optgroup label="Organization">{options(organizationPages)}</optgroup>}
              <optgroup label="Installation">{options(installationPages)}</optgroup>
            </select>
          </label>
        </aside>
        <div className="settings-content" key={`${orgId}:${page}`}>
          <PageContent spacing="responsive" align="start">
            {isOrganizationPage(page) && orgId && <OrganizationAdmin orgId={orgId} page={page} />}
            {open && page === "telemetry" && orgId && <TelemetrySettings orgId={orgId} />}
            {open && page === "signals" && orgId && <TelemetrySettings orgId={orgId} signals />}
            {open && page === "updates" && <SystemUpdates />}
            {open && page === "security" && <AccountSecurity />}
            {open && page === "identity" && orgId && <IdentitySettings orgId={orgId} />}
            {open && page === "models" && orgId && <ModelConnections orgId={orgId} />}
            {open && page === "agents" && <AgentConnections orgId={orgId} />}
            {open && page === "coding" && <CodingSubscriptions />}
            {open && page === "github" && <GitHubAccount />}
            {open && page === "github-organization" && orgId && <GitHubOrganization orgId={orgId} />}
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

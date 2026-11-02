import { OrganizationAdmin, type OrganizationPage } from "./admin/OrganizationAdmin";
import { useEffect, useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { Monitor, Moon, RefreshCw, Sun, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageTabs } from "./components/PageTabs";
import { APPEARANCE_EVENT, readAppearance, setAppearance } from "./appearance.mjs";
import "./settings-panel.css";
import { ModelConnections } from "./ModelConnections";
import { AgentConnections } from "./AgentConnections";
import { CodingSubscriptions } from "./CodingSubscriptions";
import { IntelligenceRoutines } from "./IntelligenceRecords";
import { IdentitySettings } from "./admin/IdentitySettings";
import { AccountSecurity } from "./AccountSecurity";

import { SystemUpdates } from "./SystemUpdates";

export type SettingsPage = "updates" | "appearance" | "security" | "identity" | "agents" | "routines" | "models" | OrganizationPage;
const organizationPages: { id: OrganizationPage; label: string }[] = [
  { id: "people", label: "People" },
  { id: "units", label: "Business units" },
  { id: "projects", label: "Projects" },
  { id: "groups", label: "Groups" },
  { id: "roles", label: "Roles" },
  { id: "access", label: "Access" },
  { id: "activity", label: "Activity" },
];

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
  const [agentsReload, setAgentsReload] = useState(0);
  useEffect(() => { if (open && initialPage) setPage(initialPage); }, [open, initialPage]);
  useEffect(() => {
    const change = (event: Event) => setMode((event as CustomEvent).detail);
    window.addEventListener(APPEARANCE_EVENT, change);
    return () => window.removeEventListener(APPEARANCE_EVENT, change);
  }, []);

  return <Dialog.Root open={open} onOpenChange={onOpenChange}>
    <Dialog.Portal>
      <Dialog.Backdrop className="settings-backdrop" />
      <Dialog.Popup className="settings-panel" aria-describedby={undefined}>
        <aside className="settings-navigation">
          <Dialog.Title>Settings</Dialog.Title>
          <nav aria-label="Settings pages" className="settings-page-links">
            <section aria-labelledby="personal-settings-label" className="settings-navigation-group">
              <h3 id="personal-settings-label">PERSONAL</h3>
              <Button variant={page === "appearance" ? "secondary" : "ghost"}
                aria-current={page === "appearance" ? "page" : undefined}
                onClick={() => setPage("appearance")}>Appearance</Button>
              <Button variant={page === "security" ? "secondary" : "ghost"} aria-current={page === "security" ? "page" : undefined} onClick={() => setPage("security")}>Security</Button>
              <Button variant={page === "agents" ? "secondary" : "ghost"}
                aria-current={page === "agents" ? "page" : undefined}
                onClick={() => setPage("agents")}>Agents</Button>
              <Button variant={page === "routines" ? "secondary" : "ghost"} aria-current={page === "routines" ? "page" : undefined} onClick={() => setPage("routines")}>Routines</Button>
            </section>
            {orgId && <section aria-labelledby="organization-settings-label" className="settings-navigation-group">
              <h3 id="organization-settings-label">ORGANIZATION</h3>
              <Button variant={page === "identity" ? "secondary" : "ghost"} aria-current={page === "identity" ? "page" : undefined} onClick={() => setPage("identity")}>Identity</Button>
              <Button variant={page === "models" ? "secondary" : "ghost"} aria-current={page === "models" ? "page" : undefined} onClick={() => setPage("models")}>Models</Button>
              {organizationPages.map(({ id, label }) => <Button key={id}
                variant={page === id ? "secondary" : "ghost"}
                aria-current={page === id ? "page" : undefined}
                onClick={() => setPage(id)}>{label}</Button>)}
            </section>}
            <section aria-label="Installation settings" className="settings-navigation-group">
              <h3>INSTALLATION</h3>
              <Button variant={page === "updates" ? "secondary" : "ghost"} aria-current={page === "updates" ? "page" : undefined} onClick={() => setPage("updates")}>Updates</Button>
            </section>
          </nav>
          <label className="settings-mobile-pages">
            <span className="sr-only">Settings page</span>
            <select value={page} onChange={event => setPage(event.target.value as SettingsPage)}>
              <optgroup label="PERSONAL"><option value="appearance">Appearance</option><option value="security">Security</option><option value="agents">Agents</option><option value="routines">Routines</option></optgroup>
              {orgId && <optgroup label="ORGANIZATION"><option value="identity">Identity</option><option value="models">Models</option>
                {organizationPages.map(({ id, label }) => <option key={id} value={id}>{label}</option>)}
              </optgroup>}
              <optgroup label="INSTALLATION"><option value="updates">Updates</option></optgroup>
            </select>
          </label>
        </aside>
        <div className="settings-content" key={`${orgId}:${page}`}>
          <PageContent spacing="responsive" align="start">
            {page !== "updates" && page !== "appearance" && page !== "security" && page !== "identity" && page !== "agents" && page !== "routines" && page !== "models" && orgId && <OrganizationAdmin orgId={orgId} page={page} />}
            {open && page === "updates" && <SystemUpdates />}
            {open && page === "security" && <AccountSecurity />}
            {open && page === "identity" && orgId && <IdentitySettings orgId={orgId} />}
            {open && page === "models" && orgId && <ModelConnections orgId={orgId} />}
            {open && page === "agents" && <>
              <PanelContentHeader title="Agents" actions={<Button variant="ghost" size="icon-sm" aria-label="Refresh agents" onClick={() => setAgentsReload(value => value + 1)}><RefreshCw size={16} /></Button>} />
              <div className="grid gap-6"><AgentConnections orgId={orgId} reload={agentsReload} /><CodingSubscriptions key={agentsReload} /></div>
            </>}
            {open && page === "routines" && <IntelligenceRoutines orgId={orgId}/>}
            {page === "appearance" && <>
              <PanelContentHeader title="Appearance" />
              <div className="settings-appearance-row compact-controls">
                <span>Mode</span>
                <PageTabs ariaLabel="Appearance mode" value={mode} onChange={value => {
                  try {
                    const saved = setAppearance(value, window, document);
                    setError(saved ? "" : "Appearance changed, but could not be saved.");
                  } catch { setError("Appearance changed, but could not be saved."); }
                }} items={[
                  { value: "system", label: <><Monitor size={16} />System</> },
                  { value: "light", label: <><Sun size={16} />Light</> },
                  { value: "dark", label: <><Moon size={16} />Dark</> },
                ]} />
              </div>
              {error && <p role="alert">{error}</p>}
            </>}
          </PageContent>
        </div>
        <Dialog.Close render={<Button variant="ghost" size="icon-sm" className="settings-close" aria-label="Close settings" />}>
          <X size={18} />
        </Dialog.Close>
      </Dialog.Popup>
    </Dialog.Portal>
  </Dialog.Root>;
}

import { GitHubAccount, GitHubAppSettings, GitHubOrganization } from "./GitHubSettings";
import { GitConnections } from "./GitConnections";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { SettingsSection } from "./components/SettingsSection";

export function PersonalSourceSettings() {
  return <section aria-label="Personal source settings" className="grid gap-5">
    <PanelContentHeader title="Source" />
    <SettingsSection label="GitHub"><GitHubAccount embedded /></SettingsSection>
    <GitConnections />
  </section>;
}

export function InstanceSourceSettings() {
  return <section aria-label="Instance source settings" className="grid gap-5">
    <PanelContentHeader title="Source" />
    <SettingsSection label="GitHub"><GitHubAppSettings /></SettingsSection>
  </section>;
}

export function OrganizationSourceSettings({ orgId }: { orgId: string }) {
  return <section aria-label="Organization source settings" className="grid gap-5">
    <PanelContentHeader title="Source" />
    <SettingsSection label="GitHub"><GitHubOrganization orgId={orgId} /></SettingsSection>
  </section>;
}

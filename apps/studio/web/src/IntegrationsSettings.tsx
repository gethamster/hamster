import { SlackSettings } from "./SlackSettings";
import { PanelContentHeader } from "./components/PanelContentHeader";

export function AgentProviderSettings({ orgId, projects }: {
  orgId: string; projects: { id: string; name: string }[];
}) {
  return <section aria-label="Organization agent settings" className="grid gap-5">
    <PanelContentHeader title="Agents" />
    <SlackSettings orgId={orgId} projects={projects} />
  </section>;
}

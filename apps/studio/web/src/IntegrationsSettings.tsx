import { useState } from "react";
import { GitHubOrganization } from "./GitHubSettings";
import { SlackSettings } from "./SlackSettings";
import { SlackDecisions } from "./SlackDecisions";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PageTabs } from "./components/PageTabs";

export function IntegrationsSettings({ orgId, manageApp, projects }: {
  orgId: string; manageApp: boolean; projects: { id: string; name: string }[];
}) {
  const [page, setPage] = useState("connections");
  return <PageTabs variant="tabs" ariaLabel="Integration sections" value={page} onChange={setPage}
    renderHeader={tabs => <PanelContentHeader title="Integrations" tabs={tabs} />}
    items={[{ value: "connections", label: "Connections" }, { value: "decisions", label: "Slack decisions" }]}
    panels={{
      connections: <><GitHubOrganization orgId={orgId} manageApp={manageApp} /><SlackSettings orgId={orgId} projects={projects} /></>,
      decisions: <SlackDecisions orgId={orgId} />,
    }} />;
}

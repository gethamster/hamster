import type { OverviewData } from "./JourneyOverview";
import type { Flow } from "./mcp-apps-index.mjs";
import type { CapabilityGroup, ToolCalls, ToolCatalog, buildToolIndex } from "./mcp-surface-index.mjs";

export type ChartStepPanel = {
  cardId: string;
  label: string;
  actor: string;
  journey?: { flow: string; step: string; index: number; href: string };
  calls: ToolCalls;
  groups: CapabilityGroup[];
  opens: boolean;
  tieLevel: "calls" | "groups" | "none";
};

export function buildChartStepPanels(options: {
  overview: Pick<OverviewData, "actors" | "strips">;
  catalog: ToolCatalog;
  flowFiles: Record<string, Flow>;
  toolIndex: ReturnType<typeof buildToolIndex>;
  links: Record<string, string>;
}): Record<string, ChartStepPanel>;

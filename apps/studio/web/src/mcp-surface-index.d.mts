import type { Flow } from "./mcp-apps-index.mjs";
import type { JourneyPartId, MAP_STATE_NAMES, OPERATION_KINDS } from "./MapLanguage.mjs";

export type ToolRecord = {
  server: string;
  name: string;
  description: string;
  kind: keyof typeof OPERATION_KINDS;
  object: string;
  caller: string;
  journeyParts: JourneyPartId[];
  journeySteps: { flow: string; step: string; label: string }[];
  evalRules: { id: string; label: string }[];
  hosted: boolean | null;
  surface: string;
  cardOnly: boolean;
  verb?: string;
  path?: string;
  availability: (keyof typeof MAP_STATE_NAMES)[];
};
export type MissingToolCall = { name: string; description?: string; group: string; server?: string };
export type CapabilityGroup = { id: string; name: string; operations: string[] };
export type ChartCoverage = { card: string; steps: string[]; basis: string; empty?: "person-only" | "no-evidence" };
export type WireSource = { server: string; commit: string; path: string; symbol: string };
export type ChartEvidence =
  | { step: string; operation?: string; source?: never }
  | { step?: string; operation: string; source: WireSource };
export type ChartWire = { card: string; group: string; evidence: ChartEvidence[] };
export type ChartMissing = { card: string; step: string; name: string };
export type ToolCalls = { tools: ToolRecord[]; missing: MissingToolCall[]; unresolved?: string[] };
export type ToolCatalog = {
  sources: { server: string; commit: string }[];
  operations: ToolRecord[];
  capabilityGroups: CapabilityGroup[];
  chartCoverage: ChartCoverage[];
  chartWires: ChartWire[];
  partWires: { part: JourneyPartId; group: string; evidence: { step: string; operation: string }[] }[];
  chartMissing: ChartMissing[];
  notBotButtons: MissingToolCall[];
  stepCoverage?: Record<string, { kind: "person-only" | "partial" | "not-built"; missing?: MissingToolCall[] }>;
};
export function toolKey(operation: Pick<ToolRecord, "server" | "name">): string;
export function toolLabel(operation: Pick<ToolRecord, "name" | "surface" | "verb" | "path">): string;
export function toolException(operation: Pick<ToolRecord, "availability" | "kind">): string | null;
export function toolHash(operation?: Pick<ToolRecord, "server" | "name">): string;
export function groupHash(group: string, groupScope?: "unreferenced"): string;
export function buildToolIndex(catalog: Pick<ToolCatalog, "operations" | "stepCoverage">, flowFiles: Record<string, Flow>): { byStep: Record<string, ToolCalls>; byFlow: Record<string, ToolCalls> };

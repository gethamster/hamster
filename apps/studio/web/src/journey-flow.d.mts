import type { Flow, FlowStep, StepScreen } from "./mcp-apps-index.mjs";
import type { CapabilityGroup, ToolCatalog, ToolCalls, ToolRecord } from "./mcp-surface-index.mjs";

export type JourneyRef = { kind: "journey"; file: string; step: string; platform?: string; quote?: string };
export type SourceRef = { kind: "source"; server: string; commit: string; path: string; symbol?: string; quote?: string };
export type Reference = JourneyRef | SourceRef;
export type PersonKind = "direct-link" | "by-hand" | "client";
export type FindingKind = "merge" | "repeat-ask" | "forced" | "not-reachable" | "not-built" | "no-journey" | "no-step" | "no-eval";
export type Kind = FindingKind | PersonKind | "no-chat" | "proof-unproven" | "proof-local" | "proof-hosted";
export type KindDescriptor = { id: Kind; label: string; family: "out" | "redundant" | "missing" | "proof" };
export type Call = { operation: string; references: Reference[]; runs?: string; displayName?: string; addressing?: "id-or-path"; payload?: { sends?: string; getsBack?: string } };
export type McpPath = { operations: string[]; references: Reference[] };
export type Move = { id: string; actor: string; surface?: string; text?: string; references: Reference[] } & (
  | { kind: "call"; call: Call }
  | { kind: "person"; entry?: boolean; place: string | null; owner: "ours" | "outside" | "client" | null; mustBeBrowser: boolean; rule?: Reference | Reference[]; mcpPath: McpPath | null; classificationNote?: string; call?: never }
  | { kind: "handoff" | "system" | "missing"; call?: never }
);
export type Finding = { id: string; kind: FindingKind; references: Reference[]; call?: string; move?: string; with?: string[]; path?: string; findingOnly?: boolean };
export type OtherPath = { id: string; name: string; kind: Kind | null; references: Reference[]; couldBe?: string[] | null };
export type ResolvedOtherPath = Omit<OtherPath, "couldBe"> & { couldBe: ToolRecord[] };
export type ScreenRef = { file: string; step: string };
export type ActionDefinition = { id: string; label: string; actor: string; built: boolean; proof?: unknown; link?: ScreenRef; breakBefore?: boolean };
export type MappedAction = { moves: Move[]; findings: Finding[]; otherPaths: OtherPath[]; evalIds: string[] };
export type FlowGroup = { id: string; name: string; actions: string[]; side?: boolean; after?: string };
export type FlowMap = { actions: Record<string, MappedAction>; evalReferences?: Record<string, unknown> };
export type EvalStatus = { id: string; status?: string | null; state?: "passed" | "not run" | "no record"; reference?: unknown };
export type ResolvedEval = EvalStatus & { status: string | null; state: "passed" | "not run" | "no record" };
export type ResolvedCall = Omit<Call, "runs"> & { tool: ToolRecord; run?: ToolRecord };
export type ResolvedMove = (Exclude<Move, { kind: "call" }> | (Omit<Extract<Move, { kind: "call" }>, "call"> & { call: ResolvedCall })) & { flowKind: PersonKind | null };
export type JourneyDestination = { flow: Flow; step: FlowStep; index: number; href: string };
export type ResolvedScreenRef = ScreenRef & { flow: Flow; screens: StepScreen[]; cast?: string; who: string; source: { kind: "authored" | "recorded"; platform?: string; index?: number } };
export type NormalizedAction = Omit<ActionDefinition, "actor"> & { surface: string; actorId: string; actor: string; opens: true; moves: ResolvedMove[]; calls: ToolCalls; findings: Finding[]; conversation: ResolvedScreenRef[]; conversationHole: "no-journey" | "no-chat" | null; otherPaths: ResolvedOtherPath[]; evals: ResolvedEval[]; journey?: JourneyDestination; mainKinds: Kind[]; alternativeKinds: Kind[]; kindTypes: Kind[] };
export type GroupModel = FlowGroup & { items: NormalizedAction[] };
export type FlowTotals = { actions: number; trips: number; byHand: number; client: number; calls: number };
export type MatrixColumn = { id: string; kind: "call" | "place"; label: string; tool?: ToolRecord; group?: CapabilityGroup; count: number };
export type MatrixCell = { column: string; count: number; moves: string[]; findings: Finding[]; kinds: Kind[]; state: "call" | "person" | "missing" };
export type MatrixRow = { id: string; action: NormalizedAction; group?: string; cells: Record<string, MatrixCell> };
export type FlowMatrix = { columns: MatrixColumn[]; rows: MatrixRow[]; totals: Record<string, number> };
export type JourneyFlow = { actions: NormalizedAction[]; byId: Record<string, NormalizedAction>; groups: GroupModel[]; stages: GroupModel[]; sideFlows: GroupModel[]; byStep: Record<string, ToolCalls>; totals: FlowTotals; chipCounts: Record<Kind, number>; matrix: FlowMatrix; kinds: KindDescriptor[] };
export const FLOW_KINDS: KindDescriptor[];
export function deriveMoveKind(move: Move | ResolvedMove): PersonKind | null;
export function isOutMove(move: Move | ResolvedMove): boolean;
export function measureFlow(actions: NormalizedAction[]): FlowTotals;
export function buildJourneyFlow(input: { map: FlowMap; actions: ActionDefinition[]; groups: FlowGroup[]; actors: { id: string; label: string }[]; surfaces: { id: string; label: string }[]; catalog: ToolCatalog; flowFiles: Record<string, Flow>; evals?: EvalStatus[] }): JourneyFlow;

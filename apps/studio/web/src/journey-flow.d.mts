import type { Flow, FlowStep, StepScreen } from "./mcp-apps-index.mjs";
import type { CapabilityGroup, ToolCatalog, ToolCalls, ToolRecord } from "./mcp-surface-index.mjs";

export type JourneyRef = { kind: "journey"; file: string; step: string; platform?: string; quote?: string };
export type SourceRef = { kind: "source"; server: string; commit: string; path: string; symbol?: string; quote?: string };
export type Reference = JourneyRef | SourceRef;
export type PersonKind = "direct-link" | "by-hand" | "client";
export type FindingKind = "merge" | "repeat-ask" | "forced" | "not-reachable" | "not-built" | "no-journey" | "no-step" | "no-eval";
export type Kind = FindingKind | PersonKind | "no-chat" | "proof-unproven" | "proof-local" | "proof-hosted";
export type KindDescriptor = { id: Kind; label: string; family: "out" | "redundant" | "missing" | "proof" };
export type ExitGroupId = "off-platform" | "on-platform-off-bot";
/** Ownership chips count distinct matching cards across all paths. */
export type ExitChip = { id: ExitGroupId; label: string; actionIds: string[]; count: number };
export type ExitPlace = { place: string; label: string; group: ExitGroupId; pathNames: string[]; operations: ToolOperation[] };
export type PayloadSelection = { optionalInputs?: string[] } & ({ result: string; refusal?: never } | { refusal: string; result?: never });
export type PayloadWitnessRef = `${"tools" | "operations"}:${string}`;
export type PayloadField = { name: string; required?: boolean; conditional?: boolean; type?: string; witnessRefs: PayloadWitnessRef[] };
export type PayloadVariant = { fields: PayloadField[]; preferred?: string[]; witnessRefs: PayloadWitnessRef[]; code?: string };
export type PayloadSchemas = {
  tools: Record<string, { server: string; registeredToolName: string; inputs: PayloadField[]; sourceRefs: string[] }>;
  operations: Record<string, { toolSchema: string; method: string; path: string | null; routeInputs?: PayloadField[]; resultVariants: Record<string, PayloadVariant>; refusals: Record<string, PayloadVariant>; sourceRefs: string[] }>;
  witnesses: Record<string, { server: string; commit: string; path: string; lines: string; excerpt: string }>;
};
export type CallPayload = { name: string; inputFields: string[]; outputFields: string[]; sends?: string; getsBack?: string; refused?: string };
export type Call = { operation: string; references: Reference[]; runs?: string; selection: PayloadSelection };
export type Verification = { status: "holds" | "wrong" | "unproven"; reason: string; references: Reference[]; available?: boolean | null };
export type McpPath = { operations: string[]; available?: boolean | null; references: Reference[] };
export type PersonSubact = { id: string; text: string; references: Reference[] };
export type Place = { id: string; label: string; placeIds?: string[] };
export type ToolOperation = ToolRecord;
export type ResolvedMcpPath = Omit<McpPath, "operations"> & { operations: ToolOperation[] };
export type OutOfBotMark = { kind: PersonKind; place: string; placeLabel: string; main: boolean; operations: ToolOperation[] };
export type OutOfBotCount = { main: number; other: number; cards: number; mainCards: number; otherOnlyCards: number };
export type OutOfBotCounts = Record<PersonKind, OutOfBotCount>;
export type MissingMcpPath = { action: string; move: string; path?: string; place: string; placeLabel: string; main: boolean; kind: "not-reachable"; references: Reference[] };
export type Move = { id: string; actor: string; surface?: string; text?: string; references: Reference[]; verification?: Verification } & (
  | { kind: "call"; call: Call }
  | { kind: "person"; entry?: boolean; place: string | null; owner: "ours" | "outside" | "client" | null; mustBeBrowser: boolean; rule?: Reference | Reference[]; mcpPath: McpPath | null; subacts?: PersonSubact[]; classificationNote?: string; call?: never }
  | { kind: "handoff" | "system" | "missing"; call?: never }
);
export type Finding = { id: string; kind: FindingKind; references: Reference[]; verification?: Verification; call?: string; move?: string; with?: string[]; path?: string; findingOnly?: boolean };
export type OtherPath = { id: string; name: string; references: Reference[]; moves: Move[]; findings?: Finding[] };
export type ResolvedOtherPath = Omit<OtherPath, "moves" | "findings"> & { moves: ResolvedMove[]; findings: Finding[] };
export type ScreenRef = { file: string; step: string };
export type ActionDefinition = { id: string; label: string; actor: string; built: boolean; proof?: unknown; link?: ScreenRef; breakBefore?: boolean };
export type MappedAction = { moves: Move[]; findings: Finding[]; otherPaths: OtherPath[]; evalIds: string[] };
export type FlowGroup = { id: string; name: string; actions: string[]; side?: boolean; after?: string };
export type FlowMap = { actions: Record<string, MappedAction>; places?: Place[]; evalReferences?: Record<string, unknown> };
export type EvalStatus = { id: string; status?: string | null; state?: "passed" | "not run" | "no record"; reference?: unknown };
export type ResolvedEval = EvalStatus & { status: string | null; state: "passed" | "not run" | "no record" };
export type ResolvedCall = Omit<Call, "runs" | "selection"> & { tool: ToolRecord; run?: ToolRecord; payload: CallPayload };
export type ResolvedMove = (
  | Exclude<Move, { kind: "call" | "person" }>
  | (Omit<Extract<Move, { kind: "call" }>, "call"> & { call: ResolvedCall })
  | (Omit<Extract<Move, { kind: "person" }>, "mcpPath"> & { placeLabel: string | null; mcpPath: ResolvedMcpPath | null })
) & { flowKind: PersonKind | null };
export type JourneyDestination = { flow: Flow; step: FlowStep; index: number; href: string };
export type ResolvedScreenRef = ScreenRef & { flow: Flow; screens: StepScreen[]; cast?: string; who: string; source: { kind: "authored" | "recorded"; platform?: string; index?: number } };
export type NormalizedAction = Omit<ActionDefinition, "actor"> & { surface: string; actorId: string; actor: string; opens: true; moves: ResolvedMove[]; calls: ToolCalls; findings: Finding[]; conversation: ResolvedScreenRef[]; conversationHole: "no-journey" | "no-chat" | null; otherPaths: ResolvedOtherPath[]; outOfBotMarks: OutOfBotMark[]; outOfBotCounts: OutOfBotCounts; exitPlaces: ExitPlace[]; missingMcpPaths: MissingMcpPath[]; evals: ResolvedEval[]; journey?: JourneyDestination; mainKinds: Kind[]; alternativeKinds: Kind[]; kindTypes: Kind[] };
export type GroupModel = FlowGroup & { items: NormalizedAction[] };
export type FlowTotals = { actions: number; trips: number; byHand: number; client: number; calls: number };
/** count/totals count distinct actions with actual occurrences; main/other count occurrences, never potentials. */
export type MatrixColumn = { id: string; kind: "call" | "place"; label: string; tool?: ToolRecord; group?: CapabilityGroup; exitGroup?: ExitGroupId; count: number; main: number; other: number };
export type MatrixCallMarkId = "actual" | "potential";
export type MatrixCallMarkDescriptor = { id: MatrixCallMarkId; label: string };
export type MatrixMoveRef = { id: string; main: boolean; path?: string };
/** moveRefs/count/main/other describe actual occurrences only; potentialRefs retain capability-only provenance. */
export type MatrixCell = { column: string; title: string; count: number; main: number; other: number; moves: string[]; moveRefs: MatrixMoveRef[]; potentialRefs: MatrixMoveRef[]; findings: Finding[]; kinds: Kind[]; state: "call" | "person" | "missing" | "potential" };
export type MatrixRow = { id: string; action: NormalizedAction; group?: string; cells: Record<string, MatrixCell> };
export type FlowMatrix = { columns: MatrixColumn[]; rows: MatrixRow[]; totals: Record<string, number> };
export type JourneyFlow = { actions: NormalizedAction[]; byId: Record<string, NormalizedAction>; groups: GroupModel[]; stages: GroupModel[]; sideFlows: GroupModel[]; byStep: Record<string, ToolCalls>; totals: FlowTotals; exitChips: ExitChip[]; chipCounts: Record<Kind, number>; outOfBotCounts: OutOfBotCounts; missingMcpPaths: MissingMcpPath[]; matrix: FlowMatrix; kinds: KindDescriptor[] };
export const FLOW_KINDS: KindDescriptor[];
export const MATRIX_CALL_MARKS: MatrixCallMarkDescriptor[];
export function deriveMoveKind(move: Move | ResolvedMove): PersonKind | null;
export function isOutMove(move: Move | ResolvedMove): boolean;
export function measureFlow(actions: NormalizedAction[]): FlowTotals;
export function validatePayloadSchemas(schemas: PayloadSchemas, sources: { server: string; commit: string }[]): void;
export function deriveCallPayload(schemas: PayloadSchemas, operation: string, selection: PayloadSelection): CallPayload;
export function buildJourneyFlow(input: { map: FlowMap; actions: ActionDefinition[]; groups: FlowGroup[]; actors: { id: string; label: string }[]; surfaces: { id: string; label: string }[]; catalog: ToolCatalog; flowFiles: Record<string, Flow>; evals?: EvalStatus[] }): JourneyFlow;

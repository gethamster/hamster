export type Standing = "accepted" | "proposed" | "historical" | "reference";
export type KnowledgeRoute = { project: string | null; doc: string | null; revision: string | null };
export function isKnowledgeHash(hash: string): boolean;
export function knowledgeRoute(hash: string): KnowledgeRoute;
export function knowledgeHash(route?: { project?: string | null; doc?: string | null; revision?: string | null }): string;
export function standingLabel(standing: Standing | string): string;
export function knowledgeListPaths(project: string, query: string, standings: string[]): string[];
export function mergeKnowledgeResults<T extends { id: string; score?: number }>(responses: { results?: T[]; documents?: T[] }[], search: boolean): T[];

export type KnowledgeView = "list" | "cards";
export const KNOWLEDGE_VIEW_KEY: string;
export function readKnowledgeView(storage: Pick<Storage, "getItem"> | undefined): KnowledgeView;
export function saveKnowledgeView(storage: Pick<Storage, "setItem">, value: string): boolean;
export function moveIndex(key: string, index: number, count: number, columns?: number): number | null;

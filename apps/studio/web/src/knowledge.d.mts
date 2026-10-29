export type Standing = "accepted" | "proposed" | "historical" | "reference";
export type KnowledgeRoute = { project: string | null; doc: string | null; revision: string | null };
export function isKnowledgeHash(hash: string): boolean;
export function knowledgeRoute(hash: string): KnowledgeRoute;
export function knowledgeHash(route?: { project?: string | null; doc?: string | null; revision?: string | null }): string;
export function standingLabel(standing: Standing | string): string;

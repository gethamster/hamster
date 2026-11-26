export type FollowedRecord = { path: string; type: string | null; title: string | null; appliesTo?: string[]; fileId: string };
export function followKind(record: FollowedRecord): string;
export function relevance(record: FollowedRecord, context: { title?: string; areas?: string[] } | null): number;
export function followGroups<T extends FollowedRecord>(records: T[], context: { title?: string; areas?: string[] } | null): { kind: string; label: string; items: T[] }[];
export function threadAreas(contents: (string | null | undefined)[]): string[];
export const FOLLOWS_SHOWN: number;
export function relevantFollows<T extends FollowedRecord>(records: T[], context: { title?: string; areas?: string[] } | null, limit?: number): T[];

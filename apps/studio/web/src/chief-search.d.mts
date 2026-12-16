export function fuzzyScore(query: string, candidate: string): number;
export function scoreSearchMatch(query: string, primary: string, secondary?: string[]): number;
export function matches(text: string, query: string): boolean;
export function relativeTime(at: string, now?: number): string;
export function starterLabel(startedBy: string, client: string | null | undefined): string;
export const SEARCH_KINDS: readonly ["conversation", "thread", "knowledge", "change", "settings"];
export function groupResults<R extends { kind: "conversation" | "thread" | "knowledge" | "change" | "settings"; waiting?: number; score?: number }>(
  results: R[],
  perGroup?: number,
): { kind: R["kind"]; label: string; items: R[] }[];

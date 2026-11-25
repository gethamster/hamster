export function matches(text: string, query: string): boolean;
export function relativeTime(at: string, now?: number): string;
export function starterLabel(startedBy: string, client: string | null | undefined): string;
export const SEARCH_KINDS: readonly ["conversation", "thread", "knowledge", "change"];
export function groupResults<R extends { kind: "conversation" | "thread" | "knowledge" | "change"; waiting?: number }>(
  results: R[],
  perGroup?: number,
): { kind: R["kind"]; label: string; items: R[] }[];

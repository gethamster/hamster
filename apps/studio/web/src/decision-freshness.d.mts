import type { DocumentView } from "./knowledge-types";
export const DECISION_REFRESH_MS: number;
export function awaitsDecision(view: DocumentView | null | undefined): boolean;
export function settledLine(view: DocumentView | null | undefined, me: string): string | null;
export function changeNotice(before: DocumentView | null | undefined, after: DocumentView | null | undefined, me: string): string | null;
export function decidedElsewhere(opened: DocumentView | null | undefined, view: DocumentView | null | undefined, me: string): boolean;

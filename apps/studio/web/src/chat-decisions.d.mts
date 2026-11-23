export type DecisionLabelOption = { value: string; text: string };
export type DecisionFilter = { posted: 'all' | 'posted' | 'silent'; outcome: 'all' | 'vetoed' | 'decided' | 'failed'; labelled: 'all' | 'labelled' | 'unlabelled'; nearThreshold: boolean; since: string };
export function labelsFor(decision: { posted: boolean }): DecisionLabelOption[];
export function labelText(value: string): string;
export function botAction(decision: { posted: boolean; outcome: string; shouldEngage: boolean; reason?: string | null; suppressedReason?: string | null; post?: { failure?: string } | null }): string;
export function decisionQuery(filter: DecisionFilter, cursor?: { beforeAt: string; beforeId: string } | null): string;
export function percent(share: number): string;
export function precisionLine(summary: { posted: number; postedLabelled: number; helpful: number; precision: number | null }): string;

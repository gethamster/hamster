export type EvalStatus = "PASS" | "PARTIAL" | "PENDING" | "NOT RUN" | "FAIL" | "BLOCKED";
export type EvalScenario = { id: string; title: string; content: string; given: string; when: string; then: string; evidence: string; status: EvalStatus; note?: string; records: { title: string; content: string }[] };
export function parseEvalCatalog(contracts: string, results: string, evidenceSections?: Record<string, string[]>): EvalScenario[];

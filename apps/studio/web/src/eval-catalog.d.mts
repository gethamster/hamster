export type EvalStatus = "PASS" | "PARTIAL" | "NOT RUN" | "FAIL" | "BLOCKED";
export type EvalScenario = { id: string; title: string; content: string; given: string; when: string; then: string; evidence: string; status: EvalStatus; note: string };
export function parseEvalCatalog(contracts: string, results: string): EvalScenario[];

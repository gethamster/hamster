import { Circle, CircleCheck, CircleDashed, CircleX, Clock } from "lucide-react";
import contracts from "../../docs/collaboration-eval-contracts.md?raw";
import results from "../../evals/collaboration/results.md?raw";
import { parseEvalCatalog, type EvalScenario, type EvalStatus as Status } from "./eval-catalog.mjs";
import { JourneyArtboard } from "./JourneyArtboard";

export const EVALS = parseEvalCatalog(contracts, results);
const STATUS = {
  PASS: { label: "Passed", Icon: CircleCheck },
  PARTIAL: { label: "Partial", Icon: CircleDashed },
  "NOT RUN": { label: "Not run", Icon: Clock },
  FAIL: { label: "Failed", Icon: CircleX },
  BLOCKED: { label: "Blocked", Icon: Circle },
};

export function EvalStatus({ status, compact = false }: { status: Status; compact?: boolean }) {
  const { label, Icon } = STATUS[status];
  return <span className="artboard-status" data-status={status} title={label} role={compact ? "img" : undefined} aria-label={compact ? label : undefined}><Icon size={14} aria-hidden />{!compact && <span>{label}</span>}</span>;
}

export function EvalArtboard({ scenario }: { scenario: EvalScenario }) {
  return <JourneyArtboard id={scenario.id} title={scenario.title} overall={scenario} status={<EvalStatus status={scenario.status} compact />} />;
}

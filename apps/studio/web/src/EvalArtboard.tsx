import { Circle, CircleCheck, CircleDashed, CircleX, Clock } from "lucide-react";
import type { ReactNode } from "react";
import contracts from "../../docs/collaboration-eval-contracts.md?raw";
import results from "../../evals/collaboration/results.md?raw";
import { parseEvalCatalog, type EvalScenario, type EvalStatus as Status } from "./eval-catalog.mjs";
import { JourneyArtboard } from "./JourneyArtboard";
import { MarkdownView } from "./MarkdownView";
import evidenceSections from "./collaboration-evidence.json";
import inviteContracts from "../../docs/invite-eval-contracts.md?raw";
import inviteResults from "../../evals/invite/results.md?raw";
import learningContracts from "../../docs/learning-eval-contracts.md?raw";
import learningResults from "../../evals/learning/results.md?raw";
import teamContracts from "../../docs/team-eval-contracts.md?raw";
import teamResults from "../../evals/team/results.md?raw";
import permissionContracts from "../../docs/permission-eval-contracts.md?raw";
import permissionResults from "../../evals/permission/results.md?raw";

export const EVALS = [
  ...parseEvalCatalog(contracts, results, evidenceSections),
  ...parseEvalCatalog(inviteContracts, inviteResults),
  ...parseEvalCatalog(learningContracts, learningResults),
  ...parseEvalCatalog(teamContracts, teamResults),
  ...parseEvalCatalog(permissionContracts, permissionResults),
];
const permissionSharedRules = permissionContracts.split("\n## Permission-item coverage inventory\n", 1)[0];
const STATUS = {
  PASS: { label: "Passed", Icon: CircleCheck },
  PARTIAL: { label: "Partial", Icon: CircleDashed },
  PENDING: { label: "Pending", Icon: Clock },
  "NOT RUN": { label: "Not run", Icon: Clock },
  FAIL: { label: "Failed", Icon: CircleX },
  BLOCKED: { label: "Blocked", Icon: Circle },
};
const LEDGER_FAMILIES = { COL: "collaboration", INV: "invite", LEARN: "learning", TEAM: "team", PERM: "permission" };

export function EvalStatus({ status, compact = false }: { status: Status; compact?: boolean }) {
  const { label, Icon } = STATUS[status];
  return <span className="artboard-status" data-status={status} title={label} role={compact ? "img" : undefined} aria-label={compact ? label : undefined}><Icon size={14} aria-hidden />{!compact && <span>{label}</span>}</span>;
}

export function EvalArtboard({ scenario, demonstrations = [], children }: { scenario: EvalScenario; demonstrations?: { title: string; href: string }[]; children?: ReactNode }) {
  const unrun = scenario.status === "NOT RUN";
  const hasInteraction = demonstrations.length > 0;
  const permission = scenario.id.startsWith("PERM-");
  const family = LEDGER_FAMILIES[scenario.id.split("-")[0] as keyof typeof LEDGER_FAMILIES];
  const story = hasInteraction
    ? unrun ? "Illustrated interaction, written and not yet run" : `Illustrated interaction · recorded status: ${scenario.status}`
    : unrun ? "Written contract, not yet run" : `Written contract · recorded status: ${scenario.status}`;
  return <JourneyArtboard id={scenario.id} title={scenario.title} story={`${scenario.id} · ${story}`} overall={unrun || permission ? { ...scenario, note: undefined } : scenario} status={<EvalStatus status={scenario.status} />} >
    {hasInteraction && children}
    <section className="journey-overall" aria-label="Demonstrations and evidence">
      {permission && <details>
        <summary>Required shared permission rules</summary>
        <MarkdownView content={permissionSharedRules} frontmatter={false} compact />
      </details>}
      {hasInteraction && <>
        <h3>Explore the interaction</h3>
        <ul>{demonstrations.map(item => <li key={item.href}><a href={item.href}>{item.title}</a></li>)}</ul>
        <p>Conversations illustrate written scenarios, not evaluated behavior or captures from the named hosts.</p>
      </>}
      {unrun ? !permission && <p>{scenario.note}</p> : <a href={`https://github.com/gethamster/oss-system/blob/main/apps/studio/evals/${family}/results.md#scenario-checklist`} target="_blank" rel="noreferrer">Read the recorded evidence ledger</a>}
    </section>
  </JourneyArtboard>;
}

import { useRef } from "react";
import { WorkStopConfirmation, type TeamWorkActions } from "./TeamWorkActions";
import { Button } from "@/components/ui/button";
import { ConfirmPopover, confirmButtonProps } from "./components/ConfirmPopover";
import { MarkdownView } from "./MarkdownView";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { navigateReleases } from "./release-changes";
import { displayTitle } from "./display-title.mjs";
import { memberName } from "./member-name.mjs";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { workRecoveryNotice, workSummaryText, workspaceLine } from "./work-summary-text.mjs";
import type { KnowledgeProposal, TeamWorkAttention, TeamWorkStatus } from "./thread-shapes";
import "./lifecycle-panel.css";
/** Why the work is waiting, derived by Studio from stored state. */
type WaitingFor = NonNullable<TeamWorkAttention["waitingFor"]>;
// Questions, proposals, blocked progress and exhausted deliveries already render below.
const shownElsewhere = (waiting: WaitingFor) =>
  ["question", "knowledge_acceptance", "blocked", "failed"].includes(waiting.kind) || Boolean(waiting.exhausted);

/**
 * A stored projection only: rendering this panel never asks Chief to reason. The work's status line
 * lives above the thread composer; while the work moves, so does its stop. `showStop` offers stop
 * here for stoppable work that is not moving.
 */
export function TeamWorkSummary({ work, projectId, proposals = [], members = [], actions, showStop }: {
  projectId: string | null;
  work?: TeamWorkStatus;
  proposals?: KnowledgeProposal[];
  members?: { id: string; name: string }[];
  actions: TeamWorkActions;
  showStop: boolean;
}) {
  const stopButton = useRef<HTMLButtonElement>(null);
  const { pending, decide } = actions;
  // A stop failure is shown in the open stop confirmation instead.
  const error = actions.confirmingStop ? "" : actions.error;
  const notice = workRecoveryNotice(work);
  const workspace = workspaceLine(work);
  const summary = workSummaryText(work);
  const sourceChanges = projectId && work?.sourceChanges?.length ? work.sourceChanges : [];
  const detail = work?.state ? summary.detail : null;
  const waiting = work?.attention?.waitingFor && !shownElsewhere(work.attention.waitingFor) ? work.attention.waitingFor.message : null;
  const exhausted = work?.deliveries?.filter(delivery => delivery.state === "exhausted") ?? [];
  const questions = work?.questions ?? [];
  if (!work?.state && !notice && proposals.length === 0) return null;
  if (!notice && !workspace && !sourceChanges.length && !detail && !waiting && !showStop && !work?.scopeBinding
    && !exhausted.length && !questions.length && !proposals.length && !error) return null;
  return <section className="lifecycle-section" aria-label="Shared team work">
    <PanelContentHeader title="Shared work" />
    <div className="detail-row-body">
      {notice && <p role="status" className={notice.quiet ? "recovery-notice recovery-notice-quiet" : "recovery-notice"}><strong>{notice.title}.</strong> {notice.detail}</p>}
      {workspace && <p>{workspace}</p>}
      {projectId && sourceChanges.length ? <EvidenceDisclosure label="Source changes">
        {sourceChanges.map(change => <p key={change.id}><Button variant="link" size="sm" onClick={() => navigateReleases(projectId, { view: "changes", change: change.id, imported: false, file: null })}>{change.repository}</Button></p>)}
      </EvidenceDisclosure> : null}
      {detail && <MarkdownView compact content={detail} />}
      {waiting && <p>{waiting}</p>}
      {showStop && <p>
        <Button ref={stopButton} type="button" variant="outline" disabled={pending}
          {...confirmButtonProps(actions.confirmingStop, actions.requestStop)}>Stop work…</Button>
        <ConfirmPopover button={stopButton} open={actions.confirmingStop}
          onOpenChange={open => open ? actions.requestStop() : actions.cancelStop()} label="Stop work" side="bottom" align="start">
          <WorkStopConfirmation actions={actions} />
        </ConfirmPopover>
      </p>}
      {work?.scopeBinding && <EvidenceDisclosure label={`Delivery baseline · revision ${work.scopeBinding.revision.slice(0, 8)}`}>
        <p>Scope: {displayTitle(work.scopeBinding.scope)}</p>
        {work.scopeBinding.decisions.map(d => <p key={d.path}>Decision: {displayTitle(d)}</p>)}
        {work.scopeBinding.method.map(d => <p key={d.path}>Method: {displayTitle(d)}</p>)}
      </EvidenceDisclosure>}
      {exhausted.map(delivery => <p key={delivery.id}>Message delivery paused after {delivery.attempts} {delivery.attempts === 1 ? "attempt" : "attempts"}. An authorized teammate can retry this delivery through their connected agent.</p>)}
      {/* Stopped and failed work refuse an answer (failed work until a retry), so their open question waits for nobody (`team_work/attention.rs` `derive`). */}
      {questions.map(question => <div key={question.id} className="grid gap-1">
        <MarkdownView compact content={question.question} />
        {question.answer
          ? <MarkdownView compact content={`${memberName(members, question.answeredBy)} answered: ${question.answer}`} />
          : work?.state !== "stopped" && work?.state !== "failed" && <p>Waiting for {memberName(members, question.respondentId, "an authorized teammate")}</p>}
      </div>)}
      {proposals.map(proposal => <EvidenceDisclosure key={`${proposal.fileId}:${proposal.revision}`} label={`Review decision: ${proposal.file.path.split("/").pop()}`}>
        <p>Path: {proposal.file.path}</p>
        <p>Revision {proposal.revision}.{proposal.applicability ? ` Applies to ${proposal.applicability}.` : ""}</p>
        <MarkdownView compact content={proposal.file.content} />
        <p>Publishing this proposal has not changed accepted guidance.</p>
        {proposal.current
          ? <p><Button disabled={pending} onClick={() => void decide(proposal, "accept")}>Accept this exact revision</Button>{" "}
            <Button variant="outline" disabled={pending} onClick={() => void decide(proposal, "reject")}>Reject</Button></p>
          : <p>Knowledge changed since this proposal was published; review the current revision in Knowledge.</p>}
      </EvidenceDisclosure>)}
      {error && <p role="alert">{error}</p>}
    </div>
  </section>;
}

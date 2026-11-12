import { useState } from "react";
import { ThreadActivityIndicator } from "./components/ThreadActivityIndicator";
import type { ThreadActivityStatus } from "./useThreadActivityStatus";
import { Button } from "@/components/ui/button";
import type { ThreadCommand } from "./api";
import { MarkdownView } from "./MarkdownView";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { navigateReleases } from "./release-changes";
import { displayTitle } from "./display-title.mjs";
import { memberName } from "./member-name.mjs";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { canStop, workRecoveryNotice, workSummaryText, workspaceLine } from "./work-summary-text.mjs";
import type { KnowledgeProposal, TeamWorkAttention, TeamWorkStatus } from "./thread-shapes";
import "./lifecycle-panel.css";
import { userMessage } from "./api-errors.mjs";
/** Why the work is waiting, derived by Studio from stored state. */
type WaitingFor = NonNullable<TeamWorkAttention["waitingFor"]>;
// Questions, proposals, blocked progress and exhausted deliveries already render below.
const shownElsewhere = (waiting: WaitingFor) =>
  ["question", "knowledge_acceptance", "blocked", "failed"].includes(waiting.kind) || Boolean(waiting.exhausted);

/** A stored projection only: rendering this panel never asks Chief to reason. */
export function TeamWorkSummary({ activity, work, projectId, proposals = [], members = [], command }: {
  activity: ThreadActivityStatus;
  projectId: string | null;
  work?: TeamWorkStatus;
  proposals?: KnowledgeProposal[];
  command: ThreadCommand;
  members?: { id: string; name: string }[];
}) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const [confirmingStop, setConfirmingStop] = useState(false);
  async function decide(proposal: KnowledgeProposal, action: "accept" | "reject") {
    setPending(true); setError("");
    try {
      await command("accept_knowledge", { fileId: proposal.fileId, revision: proposal.revision, action });
    } catch (error) { setError(userMessage(error, "The decision could not be recorded. Refresh the page.")); }
    finally { setPending(false); }
  }
  async function stop() {
    setPending(true); setError("");
    try {
      await command("stop");
      setConfirmingStop(false);
    } catch (error) { setError(userMessage(error, "The work could not be stopped. Refresh the page.")); }
    finally { setPending(false); }
  }
  const stoppable = canStop(work);
  const notice = workRecoveryNotice(work);
  const workspace = workspaceLine(work);
  const summary = workSummaryText(work);
  if (!work?.state && !notice && proposals.length === 0) return null;
  return <section className="lifecycle-section" aria-label="Shared team work">
    <PanelContentHeader title="Shared work" />
    <div className="detail-row-body">
      {notice && <p role="status" className={notice.quiet ? "recovery-notice recovery-notice-quiet" : "recovery-notice"}><strong>{notice.title}.</strong> {notice.detail}</p>}
      {workspace && <p>{workspace}</p>}
      {projectId && work?.sourceChanges?.length ? <EvidenceDisclosure label="Source changes">
        {work.sourceChanges.map(change => <p key={change.id}><Button variant="link" size="sm" onClick={() => navigateReleases(projectId, { view: "changes", change: change.id, imported: false, file: null })}>{change.repository}</Button></p>)}
      </EvidenceDisclosure> : null}
      {work?.state && <ThreadActivityIndicator {...activity} surface="summary" />}
      {work?.state && summary.detail && <MarkdownView compact content={summary.detail} />}
      {work?.attention?.waitingFor && !shownElsewhere(work.attention.waitingFor) && <p>{work.attention.waitingFor.message}</p>}
      {stoppable && (confirmingStop
        ? <p>Stopping ends this work for good: its environment is deleted, so changes not pushed are lost, and its delivery agent takes no more messages.{" "}
          <Button variant="destructive" disabled={pending} onClick={() => void stop()}>Stop work</Button>{" "}
          <Button variant="outline" disabled={pending} onClick={() => setConfirmingStop(false)}>Keep working</Button></p>
        : <p><Button variant="outline" disabled={pending} onClick={() => setConfirmingStop(true)}>Stop work…</Button></p>)}
      {work?.scopeBinding && <EvidenceDisclosure label={`Delivery baseline · revision ${work.scopeBinding.revision.slice(0, 8)}`}>
        <p>Scope: {displayTitle(work.scopeBinding.scope)}</p>
        {work.scopeBinding.decisions.map(d => <p key={d.path}>Decision: {displayTitle(d)}</p>)}
        {work.scopeBinding.method.map(d => <p key={d.path}>Method: {displayTitle(d)}</p>)}
      </EvidenceDisclosure>}
      {work?.deliveries?.filter(delivery => delivery.state === "exhausted").map(delivery => <p key={delivery.id}>Message delivery paused after {delivery.attempts} {delivery.attempts === 1 ? "attempt" : "attempts"}. An authorized teammate can retry this delivery through their connected agent.</p>)}
      {/* Stopped and failed work refuse an answer (failed work until a retry), so their open question waits for nobody (`team_work/attention.rs` `derive`). */}
      {work?.questions.map(question => <div key={question.id} className="grid gap-1">
        <MarkdownView compact content={question.question} />
        {question.answer
          ? <MarkdownView compact content={`${memberName(members, question.answeredBy)} answered: ${question.answer}`} />
          : work.state !== "stopped" && work.state !== "failed" && <p>Waiting for {memberName(members, question.respondentId, "an authorized teammate")}</p>}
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

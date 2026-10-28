import { useState } from "react";
import { Button } from "@/components/ui/button";
import type { ThreadCommand } from "./api";
type SharedWork = {
  state?: string | null;
  progress?: string | null;
  workspace?: { phase: string; generation: number; draftCheckpoint?: string | null; hydratedRevision?: string | null } | null;
  deliveries?: { id: string; state: string; attempts: number }[];
  questions: { id: string; question: string; respondentId: string; answer?: string | null; answeredBy?: string | null }[];
};
type Decision = { acceptanceId: string; applicability: string; fileId: string; revision: string; acceptedAt: string };

type Proposal = { fileId: string; revision: string; expectedAcceptedRevision: string | null; applicability: string; file: { path: string; content: string } };

/** A stored projection only: rendering this panel never asks Chief to reason. */
export function TeamWorkSummary({ work, decisions = [], proposals = [], members = [], command }: {
  work?: SharedWork;
  proposals?: Proposal[];
  command: ThreadCommand;
  decisions?: Decision[];
  members?: { id: string; name: string }[];
}) {
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  async function accept(proposal: Proposal) {
    setPending(true); setError("");
    try {
      const { file: _file, ...payload } = proposal;
      await command("accept_knowledge", payload);
    } catch (error) { setError(error instanceof Error ? error.message : "Acceptance could not be recorded."); }
    finally { setPending(false); }
  }
  if (!work?.state && decisions.length === 0 && proposals.length === 0) return null;
  const member = (id?: string | null) => members.find(m => m.id === id)?.name || "Authorized teammate";
  return <section aria-label="Shared team work">
    <h3>Shared work</h3>
    {work?.workspace && <p>{work.workspace.phase === "suspended" ? "Workspace paused · private draft saved" : work.workspace.phase === "suspending" ? "Saving draft and pausing workspace" : "Workspace available"}</p>}
    {work?.state && <p>{work.state}{work.progress ? ` · ${work.progress}` : ""}</p>}
    {work?.deliveries?.filter(delivery => delivery.state === "exhausted").map(delivery => <p key={delivery.id}>Message delivery paused after {delivery.attempts} attempts. An authorized teammate can retry this delivery through their connected agent.</p>)}
    {work?.questions.map(question => <div key={question.id}>
      <p><strong>{question.question}</strong></p>
      <p>{question.answer ? `${member(question.answeredBy)} answered: ${question.answer}` : `Waiting for ${member(question.respondentId)}`}</p>
    </div>)}
    {proposals.map(proposal => <details key={`${proposal.fileId}:${proposal.revision}`}>
      <summary>Review decision: {proposal.file.path}</summary>
      <p>Applies to {proposal.applicability}. Revision {proposal.revision}.</p>
      <pre style={{ whiteSpace: "pre-wrap" }}>{proposal.file.content}</pre>
      <p>Publishing this proposal has not changed the accepted decision.</p>
      <Button disabled={pending} onClick={() => void accept(proposal)}>Accept this exact revision</Button>
    </details>)}
    {error && <p role="alert">{error}</p>}
    {decisions.length > 0 && <details>
      <summary>Accepted decisions ({decisions.length})</summary>
      {decisions.map(decision => <dl key={decision.acceptanceId}>
        <dt>Applies to</dt><dd>{decision.applicability}</dd>
        <dt>Source file</dt><dd>{decision.fileId}</dd>
        <dt>Accepted revision</dt><dd>{decision.revision}</dd>
        <dt>Accepted</dt><dd>{decision.acceptedAt}</dd>
      </dl>)}
    </details>}
  </section>;
}

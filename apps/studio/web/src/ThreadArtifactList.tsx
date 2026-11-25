import { BookOpen, Box, FileText, Flag, GitPullRequest, Lightbulb, Scale, Sparkles, Target, TriangleAlert, type LucideIcon } from "lucide-react";
import type { TeamWorkActions } from "./TeamWorkActions";
import { Button } from "@/components/ui/button";
import { MarkdownView } from "./MarkdownView";
import { DetailRow } from "./components/DetailRow";
import { ListRow } from "./components/ListRow";
import { ClampedText } from "./components/MessageAbout";
import { DividedList } from "./components/DividedList";
import { EmptyList } from "./components/EmptyList";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { StatusPill } from "./components/StatusPill";
import { WorkGroup } from "./components/WorkGroup";
import { displayTitle } from "./display-title.mjs";
import { plainLines } from "./change-title.mjs";
import { memberName } from "./member-name.mjs";
import { threadArtifacts, threadChanges, type ChangeArtifact, type ThreadArtifact } from "./thread-artifacts.mjs";
import type { KnowledgeKind } from "./knowledge-kind.mjs";
import { pausedDeliveries, spendLine, threadPullRequest, workRecoveryNotice } from "./work-summary-text.mjs";
import type { KnowledgeProposal, TeamWorkAttention, TeamWorkStatus, ThreadDetail } from "./thread-shapes";
import { TeamQuestionAnswer, type QuestionAnswering } from "./TeamQuestionAnswer";
import "./lifecycle-panel.css";

/** Why the work is waiting, derived by Studio from stored state. */
type WaitingFor = NonNullable<TeamWorkAttention["waitingFor"]>;
// Questions, proposals, blocked progress and exhausted deliveries already render on their own.
const shownElsewhere = (waiting: WaitingFor) =>
  ["question", "knowledge_acceptance", "blocked", "failed"].includes(waiting.kind) || Boolean(waiting.exhausted);

/**
 * The questions any delivery sandbox asked, at the thread level. A stored projection only:
 * rendering it never asks Chief to reason.
 */
export function ThreadQuestions({ work, members = [], answering }: { work?: TeamWorkStatus; members?: { id: string; name: string }[]; answering?: QuestionAnswering }) {
  const questions = work?.questions ?? [];
  if (!questions.length) return null;
  return <section className="lifecycle-section" aria-label="Questions">
    <PanelContentHeader title="Questions" />
    <div className="mt-2 grid gap-3 [&_p]:m-0">
      {/* Stopped and failed work refuse an answer (failed work until a retry), so their open question waits for nobody (`team_work/attention.rs` `derive`). */}
      {questions.map(question => <div key={question.id} className="grid gap-1">
        <MarkdownView compact content={question.question} />
        {question.answer
          ? <MarkdownView compact content={`${memberName(members, question.answeredBy)} answered: ${question.answer}`} />
          : work?.state === "stopped" || work?.state === "failed" ? null
            : answering && question.respondentId === answering.currentUserId ? <TeamQuestionAnswer questionId={question.id} answering={answering} />
            : <p>Waiting for {memberName(members, question.respondentId, "an authorized teammate")}</p>}
      </div>)}
    </div>
  </section>;
}

/**
 * What the thread produced, in two groups. **Changes** (as Releases → Changes names them) lists
 * the changes raised on the thread with their review state, those still waiting first, so what
 * waits for a merge is plain. **Artifacts** lists its knowledge and delivery sandboxes. With
 * nothing at all, Artifacts says so and offers its one action; a group with nothing in it is
 * left out otherwise. The work's status line lives above the composer and its stop on the
 * composer or in the thread header menu.
 */
export function ThreadArtifactList({ thread, actions, onOpenArtifact, onStartDelivery, showHeading = true }: {
  thread: Pick<ThreadDetail, "id" | "projectId" | "records" | "knowledgeProposals" | "teamWork" | "title">;
  actions: TeamWorkActions;
  onOpenArtifact: (id: string) => void;
  /** Offered only with nothing produced, to a viewer who can message the thread. */
  onStartDelivery?: () => void;
  showHeading?: boolean;
}) {
  const changes = threadChanges(thread);
  const artifacts = threadArtifacts(thread);
  const content = artifacts.length === 0
    ? <EmptyList message="Nothing produced yet." action={onStartDelivery ? { label: "Start delivery", onClick: onStartDelivery } : undefined} />
    : <DividedList aria-label="Artifacts">{artifacts.map(artifact => <ArtifactRow key={artifact.key} artifact={artifact} thread={thread} actions={actions} onOpenArtifact={onOpenArtifact} />)}</DividedList>;
  return <>
    {changes.length > 0 && <WorkGroup label="Changes">
      <DividedList aria-label="Changes">
        {changes.map(change => <ChangeRow key={change.key} change={change} />)}
      </DividedList>
    </WorkGroup>}
    {(artifacts.length > 0 || changes.length === 0) && (showHeading
      ? <WorkGroup label="Artifacts">{content}</WorkGroup>
      : <section className="min-w-0" aria-label="Artifacts">{content}</section>)}
  </>;
}

/** A change raised on the thread: its own title, its description on one line (Show more), its repository, who
 * raised it and who merged it, its review state, and Review (while it waits) or Open on Releases. */
function ChangeRow({ change }: { change: ChangeArtifact }) {
  return <DetailRow
    icon={<GitPullRequest size={18} aria-hidden="true" />}
    title={change.title}
    meta={change.meta}
    children={change.description ? <div className="change-description text-xs whitespace-pre-line text-muted-foreground">
      <ClampedText lines={1}>{plainLines(change.description)}</ClampedText>
    </div> : undefined}
    actions={<>
      <StatusPill tone={change.tone ?? undefined}>{change.label}</StatusPill>
      <Button variant={change.open ? "secondary" : "outline"} size="sm" nativeButton={false} render={<a href={change.href} />}>{change.open ? "Review" : "Open"}</Button>
    </>}
  />;
}

/** Each kind of knowledge its own mark, so a list of them reads at a glance. */
const KIND_ICONS: Partial<Record<KnowledgeKind, LucideIcon>> = {
  decision: Scale, scope: Target, lesson: Lightbulb, result: Flag, concern: TriangleAlert, feature: Sparkles, term: BookOpen,
};

function ArtifactRow({ artifact, thread, actions, onOpenArtifact }: {
  artifact: ThreadArtifact;
  thread: Pick<ThreadDetail, "projectId" | "teamWork">;
  actions: TeamWorkActions;
  onOpenArtifact: (id: string) => void;
}) {
  if (artifact.kind === "knowledge") {
    const Icon = KIND_ICONS[artifact.type] ?? FileText;
    const status = <StatusPill tone={artifact.tone ?? undefined}>{artifact.label}</StatusPill>;
    const decision = artifact.proposal && <ProposalDecision proposal={artifact.proposal} actions={actions} />;
    if (!artifact.artifactId && !artifact.href) return <DetailRow icon={<Icon size={18} aria-hidden="true" />} title={artifact.title} truncateTitle actions={status}>{decision}</DetailRow>;
    return <li className="min-w-0">
      <ListRow icon={<Icon size={18} aria-hidden="true" />} title={artifact.title} singleLine trailing={status}
        onClick={artifact.artifactId ? () => onOpenArtifact(artifact.artifactId!) : undefined} href={artifact.href ?? undefined} />
      {decision && <div className="px-2 pb-2">{decision}</div>}
    </li>;
  }
  return <DetailRow
    icon={<Box size={18} aria-hidden="true" />}
    title={artifact.title}
    meta={artifact.status ?? undefined}
    actions={artifact.href && <Button variant="outline" size="sm" nativeButton={false}
      render={<a href={artifact.href} target="_blank" rel="noopener noreferrer" />}>{artifact.linkLabel}</Button>}
  ><SandboxDetail work={thread.teamWork} summary={artifact.summary} report={artifact.report} /></DetailRow>;
}

/**
 * What else the delivery sandbox reports: its plain summary, recovery, cost, pull request and
 * waiting, then one Details disclosure with the full report, the repositories it changed (with
 * their commits) and its baseline. Ids and commits stay in the disclosure.
 */
function SandboxDetail({ work, summary, report }: { work?: TeamWorkStatus; summary: string | null; report: string | null }) {
  const notice = workRecoveryNotice(work);
  const spend = spendLine(work);
  const pullRequest = threadPullRequest(work);
  const waiting = work?.attention?.waitingFor && !shownElsewhere(work.attention.waitingFor) ? work.attention.waitingFor.message : null;
  const exhausted = pausedDeliveries(work);
  const repositories = [...(work?.results ?? [])].reverse().find(result => result.delivered?.repositories?.length)?.delivered?.repositories ?? [];
  const details = Boolean(report || repositories.length || work?.scopeBinding);
  if (!summary && !notice && !spend && !pullRequest && !waiting && !details && !exhausted.length) return null;
  return <>
    {summary && <p className="text-foreground">{summary}</p>}
    {notice && <p role="status" className={notice.quiet ? "recovery-notice recovery-notice-quiet" : "recovery-notice"}><strong>{notice.title}.</strong> {notice.detail}</p>}
    {waiting && <p>{waiting}</p>}
    {spend && <p>{spend}</p>}
    {pullRequest && <p><Button variant="link" size="sm" render={<a href={pullRequest.href} target="_blank" rel="noreferrer" />} nativeButton={false}>{pullRequest.label}</Button></p>}
    {exhausted.map(delivery => <p key={delivery.id}>Message delivery paused after {delivery.attempts} {delivery.attempts === 1 ? "attempt" : "attempts"}. An authorized teammate can retry this delivery through their connected agent.</p>)}
    {details && <EvidenceDisclosure label="Details">
      {report && <MarkdownView compact content={report} />}
      {repositories.length > 0 && <ul className="m-0 my-2 grid list-none gap-1 p-0 [&_code]:text-xs" aria-label="Repositories">
        {repositories.map(repository => <li key={`${repository.name}:${repository.branch}`}>
          {repository.name} · <code>{repository.branch}</code> · <code title={repository.commit}>{repository.commit.slice(0, 7)}</code>
        </li>)}
      </ul>}
      {work?.scopeBinding && <>
        <p>Baseline revision <code title={work.scopeBinding.revision}>{work.scopeBinding.revision.slice(0, 8)}</code></p>
        <p>Scope: {displayTitle(work.scopeBinding.scope)}</p>
        {work.scopeBinding.decisions.map(d => <p key={d.path}>Decision: {displayTitle(d)}</p>)}
        {work.scopeBinding.method.map(d => <p key={d.path}>Method: {displayTitle(d)}</p>)}
      </>}
    </EvidenceDisclosure>}
  </>;
}

/** A proposal's decision on its row: Accept and Reject for its exact revision while it is still the head. Open reads it
 * first; deciding here records the same decision the Knowledge page does. */
function ProposalDecision({ proposal, actions }: { proposal: KnowledgeProposal; actions: TeamWorkActions }) {
  const { pending, decide } = actions;
  if (!proposal.current) return <p className="text-xs text-muted-foreground">Knowledge changed since this was proposed. Open it to review the current revision.</p>;
  const revision = String(proposal.revision);
  return <div className="flex flex-wrap items-center gap-2" role="group" aria-label={`Decide on ${proposal.file.path.split("/").pop()}`}>
    <Button size="sm" disabled={pending} title={`Accept revision ${revision}`} onClick={() => void decide(proposal, "accept")}>Accept</Button>
    <Button size="sm" variant="outline" disabled={pending} title={`Reject revision ${revision}`} onClick={() => void decide(proposal, "reject")}>Reject</Button>
    <span className="text-xs text-muted-foreground">{proposal.applicability ? `Applies to ${proposal.applicability}` : `Revision ${revision.slice(0, 8)}`}</span>
  </div>;
}

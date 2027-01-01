import { useEffect, useId, useRef, useState } from "react";
import { FileCheck2, History, MessageSquareText, TriangleAlert, X } from "lucide-react";
import { KnowledgeVersions, VersionDiff, versionLabel } from "./KnowledgeVersions";
import { knowledgeUrl } from "./navigation.mjs";
import { StatusPill, type StatusTone } from "./components/StatusPill";
import { KnowledgeStanding } from "./KnowledgeList";
import { MarkdownView } from "./MarkdownView";
import { documentBody, splitFrontmatter } from "./markdown.mjs";
import { pendingChangeLines, reasonItems, receiptSentence } from "./knowledge.mjs";
import { EvidenceDisclosure } from "./components/EvidenceDisclosure";
import { PageTabs } from "./components/PageTabs";
import { DocumentByline } from "./components/DocumentByline";
import { DocumentShareAction } from "./components/DocumentShareAction";
import { DocumentReviewActions } from "./components/DocumentReviewActions";
import { InlineDocumentField } from "./components/InlineDocumentField";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { TimelineRun, TimelineRow } from "./components/TimelineRail";
import { formatHistoryDate } from "./history-timeline.mjs";
import { PeopleList } from "./components/PeopleList";
import { DocumentPaneToolbar } from "./components/DocumentPaneToolbar";
import { Button } from "./components/ui/button";
import { Card } from "./components/ui/card";
import { Field, FieldLabel } from "./components/ui/field";
import { Item, ItemActions, ItemContent, ItemGroup, ItemTitle } from "./components/ui/item";
import { Textarea } from "./components/ui/textarea";
import { EmptyList } from "./components/EmptyList";
import { useKnowledgeDraft } from "./useKnowledgeDraft";
import { DecisionBuildActions } from "./components/DecisionBuildActions";
import type { BuildRequest, DocumentView } from "./knowledge-types";
import { TermFacts } from "./TermFacts";
import { TermAnchors } from "./TermAnchors";
import { LessonMeasureCard } from "./LessonMeasure";
import { changeNotice, decidedElsewhere, settledLine } from "./decision-freshness.mjs";

type View = "document" | "activity" | "people" | "links" | "versions";
/** The threads the document came from; a server without the list names only its one thread. */
const documentThreadList = (view: DocumentView): NonNullable<DocumentView["threads"]> =>
  view.threads ?? (view.thread ? [{ threadId: view.thread.id, title: view.thread.title, role: "proposed" }] : []);
/** Small muted text under the document: notes, rationales, the empty Links line. */
const meta = "text-xs text-muted-foreground wrap-anywhere";
export function KnowledgeDocument({ view, projectId, orgId, currentUserId, currentThreadId, onShared, onClose, onSaved, rationale, setRationale, decisionError, pending: busy, open, decide, version = null, pinned = false, active = true, closable = true }: {
  view: DocumentView; projectId: string; active?: boolean; onClose: () => void; onSaved: (view: DocumentView) => void;
  /** Whether the pane draws its own close; a phone's Back to knowledge closes it instead. */ closable?: boolean;
  /** Who may be shared with (the organization's people), and who is sharing. */ orgId: string; currentUserId: string; currentThreadId?: string; onShared: () => void;
  rationale: string; setRationale: (value: string) => void; decisionError: string; pending: boolean;
  /** A version link's revision: the history opens at it. */ version?: string | null;
  /** The link named a revision, as links did before: the page notes it shows the current version. */ pinned?: boolean;
  open: (id: string) => void; decide: (action: "accept" | "reject" | "retire", file?: string, build?: BuildRequest) => Promise<string | void>;
}) {
  const [section, setSection] = useState<View>(() => version ? "versions" : "document");
  const decisionErrorId = useId();
  const draft = useKnowledgeDraft(projectId, view, onSaved);
  useEffect(() => { if (version) setSection("versions"); }, [version]);
  const [buildStatus, setBuildStatus] = useState("");
  const [showPending, setShowPending] = useState(false);
  const pending = view.pending;
  const guidance = view.document.type?.toLowerCase() === "proposal" && view.document.standing === "accepted";
  const successor = view.document.successor;
  // The page always shows the current version; old versions are read only in the history.
  const decidable = view.canDecide && view.document.standing === "proposed";
  const accepted = view.canDecide && view.document.standing === "accepted";
  // The page reads the document again while it waits for a decision. A change by someone else is said in plain words,
  // and a decision someone else made replaces the controls with who made it.
  const opened = useRef(view);
  const seen = useRef(view);
  const [notice, setNotice] = useState("");
  useEffect(() => {
    const said = changeNotice(seen.current, view, currentUserId);
    seen.current = view;
    if (said) setNotice(said);
  }, [view, currentUserId]);
  const settled = settledLine(view, currentUserId);
  const settledHere = decidedElsewhere(opened.current, view, currentUserId);
  const linkWarning = !settledHere && (decidable || (pending && view.canDecide)) && (pending ?? view.document).linkWarning;
  const messageId = useId();
  const missingField = draft.missing && (draft.title.trim() ? "content" : "title");
  const unsaved = draft.title !== (view.document.title || "") || draft.content !== splitFrontmatter(view.document.content).body;
  const contributors = view.contributors ?? [...new Map(view.history.filter(entry => entry.actorId).map(entry => [entry.actorId!, { id: entry.actorId!, name: entry.actor }])).values()];
  // The excerpts can include links or images. Keep them inert in both views.
  const reviewNotes = (view.discussion ?? []).flatMap(entry =>
    entry.kind === "comment" && entry.body && entry.data?.evidence
      ? [{ id: entry.entryId, at: entry.at, actor: entry.by?.name || "Knowledge dreaming",
        body: entry.body.replace(/`([^`]+)`/g, "“$1”"), evidence: entry.data.evidence }] : []);
  const activity = [
    ...reviewNotes.map(note => ({ ...note, detail: "Suggested a review", rationale: note.body, icon: <MessageSquareText aria-hidden="true" /> })),
    ...view.history.map(entry => ({ id: `version:${entry.revision}`, at: entry.at, actor: entry.actor, detail: "Updated document", rationale: entry.reason ?? "", icon: <History aria-hidden="true" /> })),
    ...view.receipts.map(receipt => ({ id: `receipt:${receipt.id}`, at: receipt.at, actor: receipt.actor, detail: receiptSentence(receipt), rationale: receipt.rationale, icon: <FileCheck2 aria-hidden="true" /> })),
  ].sort((left, right) => Date.parse(right.at) - Date.parse(left.at));
  const reasonId = useId();
  const reasonField = <>
    <Field className="document-review-note gap-2">
      <FieldLabel htmlFor={reasonId}>Reason (optional)</FieldLabel>
      <Textarea id={reasonId} className="min-h-24 resize-none pointer-coarse:text-base" value={rationale} maxLength={4000} aria-describedby={decisionError ? decisionErrorId : undefined} onChange={event => setRationale(event.target.value)} />
    </Field>
    {decisionError && <p id={decisionErrorId} role="alert" className="mt-2 text-sm text-destructive">{decisionError}</p>}
  </>;
  return <section className="knowledge-document flex h-full min-h-0 w-full flex-col">
      <DocumentPaneToolbar className="knowledge-document-toolbar" title={<PageTabs<View> ariaLabel="Knowledge document views" value={section} onChange={setSection} items={[
        { value: "document", label: "Document" }, { value: "links", label: "Links" },
        { value: "activity", label: "Activity" }, { value: "people", label: "People" },
        { value: "versions", label: "Versions" },
      ]} />} actions={<>
        <DocumentShareAction projectId={projectId} documentId={view.document.id} orgId={orgId} standing={view.document.standing}
          currentUserId={currentUserId} sharedWith={view.sharedWith ?? []} onShared={onShared} />
        {closable && <Button variant="ghost" size="icon-sm" aria-label="Close knowledge" onClick={onClose}><X size={16} /></Button>}
      </>} />
    <div className="knowledge-document-body relative -me-(--pane-content-inset) min-h-0 flex-1 overflow-y-auto overscroll-contain pe-(--pane-content-inset)">
    {pinned && <p className={`${meta} mb-4`} role="status">This link named an earlier version. This is the current version; earlier ones are in the version history.</p>}
    {section === "versions" && <KnowledgeVersions key={version} view={view} projectId={projectId} initial={version}
      uses={revision => <ContractUses view={view} projectId={projectId} revision={revision} />} />}
    {section === "document" && <>
      <div className="px-2"><PanelContentHeader title={<InlineDocumentField title value={draft.title} onChange={draft.setTitle} onCommit={() => void draft.save()}
        label="Document title" placeholder="Untitled" readOnly={draft.locked} errorId={missingField === "title" ? messageId : undefined} />} /></div>
      <DocumentByline type={guidance ? "Proposal accepted as guidance" : view.document.type} standing={view.document.standing} proposedBy={view.proposedBy} waitingOn={view.waitingOn} viewerId={currentUserId} threads={documentThreadList(view).filter(thread => thread.threadId !== currentThreadId)} />
      {view.document.standing === "accepted" && reviewNotes.map(note =>
        !view.history.some(version => Date.parse(version.at) > Date.parse(note.at)) &&
        <aside key={note.id} className="mx-2 my-3 rounded-lg bg-muted p-2">
          <EvidenceDisclosure label={`A rule may be out of date · ${formatHistoryDate(note.at)}`}>
            <p className="whitespace-pre-line">{note.body}</p>
            <Button className="justify-self-start" variant="link" onClick={() => open(note.evidence)}>Open later decision</Button>
          </EvidenceDisclosure>
        </aside>)}
      {successor && <div className="px-2">
        <Button variant="link" onClick={() => open(successor.id)}>Open current guidance · {successor.title}</Button>
        {successor.content && <MarkdownView content={documentBody(splitFrontmatter(successor.content).body).body} frontmatter={false} />}
      </div>}
      {view.document.term && <TermFacts term={view.document.term} />}
      {view.document.term && view.document.term.represents.length > 0 && <TermAnchors active={active} projectId={projectId} termId={view.document.id} />}
      {!successor?.content && <div className="px-2"><InlineDocumentField value={draft.content} onChange={draft.setContent} onCommit={() => void draft.save()} label="Document content" placeholder="Start writing"
        readOnly={draft.locked} errorId={missingField === "content" ? messageId : undefined} renderValue={content => <MarkdownView content={documentBody(splitFrontmatter(content).body).body} frontmatter={false} />} /></div>}
      {pending && <PendingChanges pending={pending} current={view.document} showDiff={showPending} onToggleDiff={() => setShowPending(value => !value)} />}
      {view.measure && <LessonMeasureCard measure={view.measure} />}
      <ContractUses view={view} projectId={projectId} />
    </>}
    {(draft.error || draft.missing) && <div className="my-4 flex flex-wrap items-center gap-2 text-sm text-destructive" role="alert"><p id={messageId} className="basis-full">{draft.error || draft.missing}</p>{draft.error && <Button size="sm" variant="secondary" onClick={() => void draft.save()}>Retry</Button>}<Button size="sm" variant="ghost" onClick={() => void draft.discard()}>Discard my changes</Button></div>}
    {section === "people" && (contributors.length ? <PeopleList people={contributors} /> : <div className="flex min-h-full"><EmptyList message="No contributors yet." /></div>)}
    {section === "activity" && <>
      {!activity.length && <div className="flex min-h-full"><EmptyList message="No activity yet." /></div>}
      <TimelineRun dates role="list" aria-label="Document activity" className="document-activity px-2">
        {activity.map(event => <TimelineRow key={event.id} role="listitem" icon={event.icon}
          date={<time dateTime={event.at}>{formatHistoryDate(event.at)}</time>}>
          <strong className="font-medium wrap-anywhere">{event.actor}</strong>
          <p className="m-0 text-xs text-muted-foreground">{event.detail}</p>
          {event.rationale && <p className="m-0 wrap-anywhere">{event.rationale}</p>}
        </TimelineRow>)}
      </TimelineRun>
    </>}
    {section === "links" && <>{!view.links.outgoing.length && !view.links.backlinks.length && !view.links.unresolved.length && <div className="flex min-h-full"><EmptyList message="No linked documents." /></div>}
      <ItemGroup className="knowledge-links gap-0">
        {[...view.links.outgoing.map(link => ({ key: `out-${link.rel}-${link.document.id}`, link, label: link.rel })),
          ...view.links.backlinks.map(link => ({ key: `in-${link.rel}-${link.document.id}`, link, label: "Links here" }))].map(({ key, link, label }) =>
          <Item key={key} size="sm" className="relative p-2 hover:bg-hover-solid has-focus-visible:bg-hover-solid" role="listitem">
            <ItemContent className="min-w-0">
              <ItemTitle className="line-clamp-none w-full wrap-anywhere"><button type="button" className="cursor-pointer text-left after:absolute after:inset-0 focus-visible:outline-none" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</button></ItemTitle>
            </ItemContent>
            <ItemActions className="text-xs text-muted-foreground">{label}</ItemActions>
          </Item>)}
        {view.links.unresolved.map(link => <Item key={`missing-${link.rel}-${link.target}`} size="sm" className="p-2 text-muted-foreground" role="listitem">
          <ItemContent className="min-w-0 wrap-anywhere">{link.target}</ItemContent><ItemActions className="text-xs">Not found</ItemActions>
        </Item>)}
      </ItemGroup></>}
    </div>
    {section === "document" && notice && !settled && <p role="status" className="mt-3 text-sm text-muted-foreground">{notice}</p>}
    {section === "document" && linkWarning && <p role="status" className="mt-3 flex gap-2 text-sm wrap-anywhere"><TriangleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-warning" />{linkWarning}</p>}
    {section === "document" && <DocumentReviewActions
      key={pending?.id ?? view.document.standing} accepted={accepted && !pending && !settledHere}
      canDecide={!settledHere && (decidable || accepted || (!!pending && view.canDecide))}
      status={settled ? <span className="text-sm text-muted-foreground">{settled}</span>
        : <KnowledgeStanding item={{ ...view.document, standing: pending ? "proposed" : view.document.standing }} showReference label={pending ? "Proposed changes" : undefined} />}
      disabled={busy || unsaved} pending={busy} reason={reasonField} error={decisionError}
      onDecide={action => void decide(action, pending?.id)}
      extra={view.build && !settledHere && (decidable || pending) && view.canDecide
        ? <DecisionBuildActions choices={view.build} disabled={busy || unsaved} onBuild={async build => {
            const outcome = await decide("accept", pending?.id, build);
            if (outcome) setBuildStatus(outcome);
          }} />
        : buildStatus && <p className="text-end text-sm text-muted-foreground" role="status">{buildStatus}</p>} />}
  </section>;
}

const resultLabels: Record<NonNullable<DocumentView["contractUses"]>[number]["status"], [string, StatusTone]> = {
  fixing: ["Fixing", "attention"], failed: ["Failed", "attention"], needs_evidence: ["Needs evidence", "attention"],
  not_run: ["Not run", "ended"], running: ["Running", "waiting"], passed: ["Passed", "done"],
};

function ContractUses({ view, projectId, revision }: { view: DocumentView; projectId: string; revision?: string }) {
  const uses = view.contractUses?.filter(use => !revision || (use.documentRevision ?? use.revision) === revision);
  if (!uses?.length) return null;
  return <section className="mx-2 my-4 min-w-0" aria-label="Used in contracts">
    <h3 className="mb-1 text-xs font-medium">Used in contracts</h3>
    <ItemGroup className="gap-0 divide-y border-t">
      {uses.map(use => {
        const [label, tone] = resultLabels[use.status];
        const index = view.history.findIndex(entry => entry.revision === (use.documentRevision ?? use.revision));
        return <Item key={use.url} role="listitem" size="xs" className="min-w-0 flex-nowrap gap-2 px-0">
          <StatusPill tone={tone}>{label}</StatusPill>
          <ItemContent className="min-w-0">
            <a className="truncate underline decoration-border underline-offset-3 hover:decoration-current" href={use.url}
              title={use.obligation} aria-label={`${use.title} · ${use.obligation}`}>{use.title}</a>
            {use.obligation !== use.title && <p className="text-xs text-muted-foreground wrap-anywhere">{use.obligation}</p>}
          </ItemContent>
          {!revision && use.revision && index !== 0 && <ItemActions>
            <a className="text-xs text-muted-foreground underline underline-offset-3 hover:text-foreground"
              href={knowledgeUrl({ project: projectId, doc: view.document.id, version: use.revision })}>
              {index < 0 ? "Cited version" : versionLabel(view, index) ?? "Cited version"}
            </a>
          </ItemActions>}
        </Item>;
      })}
    </ItemGroup>
  </section>;
}

/**
 * A pending version of accepted guidance: what it changes (title, sections, lines), who proposed
 * it and why, and the full diff on request. The accepted text stays current until it is accepted.
 */
function PendingChanges({ pending, current, showDiff, onToggleDiff }: {
  pending: NonNullable<DocumentView["pending"]>; current: DocumentView["document"]; showDiff: boolean; onToggleDiff: () => void;
}) {
  const changes = pendingChangeLines(pending.changes);
  const reasons = reasonItems(pending.reason);
  const by = pending.proposedBy;
  const titleBefore = pending.changes?.titleAfter != null ? `# ${pending.changes.titleBefore ?? ""}\n\n` : "";
  const titleAfter = pending.changes?.titleAfter != null ? `# ${pending.changes.titleAfter}\n\n` : "";
  return <Card size="sm" className="my-4 gap-2 bg-muted px-4" role="region" aria-label="Changes proposed">
    <div className="flex flex-wrap items-center gap-x-2 gap-y-1"><strong className="font-medium">Changes proposed</strong><span className={meta}>The accepted text stays current until a person accepts them.</span>
      <Button variant="ghost" size="sm" className="ml-auto" aria-expanded={showDiff} onClick={onToggleDiff}>{showDiff ? "Hide diff" : "View diff"}</Button></div>
    {changes.length > 0 && <ul className="m-0 flex list-none flex-col gap-1 p-0 text-sm" aria-label="What changes">
      {changes.map(line => <li key={line} className="wrap-anywhere">{line}</li>)}
    </ul>}
    {by && <p className={meta}>Proposed by {by.actor}{by.at ? <> · <time dateTime={by.at}>{formatHistoryDate(by.at)}</time></> : null}</p>}
    {reasons.length === 1 && <p className="m-0 text-sm wrap-anywhere">{reasons[0]}</p>}
    {reasons.length > 1 && <ul className="m-0 flex list-disc flex-col gap-1 pl-5 text-sm" aria-label="Reasons">
      {reasons.map((reason, index) => <li key={index} className="wrap-anywhere">{reason}</li>)}
    </ul>}
    {showDiff && <VersionDiff before={titleBefore + splitFrontmatter(current.content).body} after={titleAfter + splitFrontmatter(pending.content).body} />}
  </Card>;
}

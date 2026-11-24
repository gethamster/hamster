import { useEffect, useId, useState } from "react";
import { ArrowLeft, FileCheck2, History } from "lucide-react";
import { KnowledgeVersions, VersionDiff, versionLabel } from "./KnowledgeVersions";
import { MarkdownView } from "./MarkdownView";
import { documentBody, splitFrontmatter } from "./markdown.mjs";
import { receiptSentence } from "./knowledge.mjs";
import { PageTabs } from "./components/PageTabs";
import { DocumentByline } from "./components/DocumentByline";
import { DocumentShareAction } from "./components/DocumentShareAction";
import { DocumentOverflowMenu } from "./components/DocumentOverflowMenu";
import { InlineDocumentField } from "./components/InlineDocumentField";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PeopleList } from "./components/PeopleList";
import { Button } from "./components/ui/button";
import { useKnowledgeDraft } from "./useKnowledgeDraft";
import type { DocumentView } from "./knowledge-types";
import { TermFacts } from "./TermFacts";
import { TermAnchors } from "./TermAnchors";

type View = "document" | "activity" | "people" | "links";
export function KnowledgeDocument({ view, projectId, orgId, currentUserId, onShared, onClose, onSaved, rationale, setRationale, decisionError, pending: busy, open, decide, version = null, pinned = false, active = true }: {
  view: DocumentView; projectId: string; active?: boolean; onClose: () => void; onSaved: (view: DocumentView) => void;
  /** Who may be shared with (the organization's people), and who is sharing. */ orgId: string; currentUserId: string; onShared: () => void;
  rationale: string; setRationale: (value: string) => void; decisionError: string; pending: boolean;
  /** A version link's revision: the history opens at it. */ version?: string | null;
  /** The link named a revision, as links did before: the page notes it shows the current version. */ pinned?: boolean;
  open: (id: string) => void; decide: (action: "accept" | "reject" | "retire", file?: string) => Promise<void>;
}) {
  const [section, setSection] = useState<View>("document");
  const decisionErrorId = useId();
  const draft = useKnowledgeDraft(projectId, view, onSaved);
  const [versions, setVersions] = useState(() => !!version);
  useEffect(() => { if (version) setVersions(true); }, [version]);
  const [showPending, setShowPending] = useState(false);
  const pending = view.pending;
  // The page always shows the current version; old versions are read only in the history.
  const decidable = view.canDecide && view.document.standing === "proposed";
  const retirable = view.canDecide && view.document.standing === "accepted";
  const unsaved = draft.title !== (view.document.title || "") || draft.content !== splitFrontmatter(view.document.content).body;
  const contributors = view.contributors ?? [...new Map(view.history.filter(entry => entry.actorId).map(entry => [entry.actorId!, { id: entry.actorId!, name: entry.actor }])).values()];
  const reasonField = <>
    <label className="document-review-note">Reason (optional)<textarea value={rationale} maxLength={4000} aria-describedby={decisionError ? decisionErrorId : undefined} onChange={event => setRationale(event.target.value)} /></label>
    {decisionError && <p id={decisionErrorId} role="alert">{decisionError}</p>}
  </>;
  return <section className="knowledge-document">
    <div className="knowledge-reader-toolbar">
      <Button variant="ghost" size="sm" onClick={onClose}><ArrowLeft size={16} />Knowledge</Button>
      <div className="flex items-center gap-1">
        {view.history.length > 0 && <Button variant="outline" size="sm" className="knowledge-version-badge" aria-label="Version history" onClick={() => setVersions(true)}><History size={16} />{versionLabel(view, 0) ?? "History"}</Button>}
        <DocumentShareAction projectId={projectId} documentId={view.document.id} orgId={orgId} standing={view.document.standing}
          currentUserId={currentUserId} sharedWith={view.sharedWith ?? []} onShared={onShared} />
        <DocumentOverflowMenu title={view.document.title || view.document.path} content={view.document.content} path={view.document.path} revision={view.revision} documentId={view.document.id} />
      </div>
    </div>
    <PageTabs<View> ariaLabel="Knowledge document views" value={section} onChange={setSection} items={[
      { value: "document", label: "Document" }, { value: "links", label: "Links" },
      { value: "activity", label: "Activity" }, { value: "people", label: "People" },
    ]} />
    {pinned && <p className="knowledge-meta document-current-note" role="status">This link named an earlier version. This is the current version; earlier ones are in the version history.</p>}
    <KnowledgeVersions view={view} projectId={projectId} open={versions} onOpenChange={setVersions} initial={version} />
    {section === "document" && <>
      <PanelContentHeader title={<InlineDocumentField title value={draft.title} onChange={draft.setTitle} onCommit={() => void draft.save()}
        label="Document title" placeholder="Untitled" readOnly={draft.locked} />} />
      <DocumentByline type={view.document.type} standing={view.document.standing} proposedBy={view.proposedBy} waitingOn={view.waitingOn} />
      {view.document.term && <TermFacts term={view.document.term} />}
      {view.document.term && view.document.term.represents.length > 0 && <TermAnchors active={active} projectId={projectId} termId={view.document.id} />}
      <InlineDocumentField value={draft.content} onChange={draft.setContent} onCommit={() => void draft.save()} label="Document content" placeholder="Start writing"
        readOnly={draft.locked} renderValue={content => <MarkdownView content={documentBody(splitFrontmatter(content).body).body} frontmatter={false} />} />
      {pending && <section className="document-pending" aria-label="Changes proposed">
        <div className="document-pending-bar"><strong>Changes proposed</strong><span className="knowledge-meta">The accepted text stays current until a person accepts them.</span>
          <Button variant="ghost" size="sm" aria-expanded={showPending} onClick={() => setShowPending(value => !value)}>{showPending ? "Hide diff" : "View diff"}</Button></div>
        {pending.rationale && <p className="knowledge-meta">{pending.rationale}</p>}
        {showPending && <VersionDiff before={splitFrontmatter(view.document.content).body} after={splitFrontmatter(pending.content).body} />}
        {view.canDecide && <>
          {reasonField}
          <div className="document-review-actions"><Button disabled={busy || unsaved} onClick={() => void decide("accept", pending.id)}>Accept changes</Button><Button variant="outline" disabled={busy || unsaved} onClick={() => void decide("reject", pending.id)}>Reject changes</Button></div>
        </>}
      </section>}
      {decidable && <>
        <p className="document-review-prompt">Use this version as guidance for agents working on this project?</p>
        {reasonField}
        <div className="document-review-actions"><Button disabled={busy || unsaved} onClick={() => void decide("accept")}>Use as guidance</Button><Button variant="outline" disabled={busy || unsaved} onClick={() => void decide("reject")}>Reject proposal</Button></div>
      </>}
      {retirable && <details className="knowledge-document-details"><summary>Guidance settings</summary>
        {reasonField}
        <div className="document-review-actions"><Button variant="outline" disabled={busy} onClick={() => void decide("retire")}>Stop using as guidance</Button><span>Stopping keeps its history.</span></div>
      </details>}
    </>}
    {draft.error && <div className="document-save-error" role="alert"><p>{draft.error}</p><Button size="sm" variant="secondary" onClick={() => void draft.save()}>Retry</Button><Button size="sm" variant="ghost" onClick={() => void draft.discard()}>Discard my changes</Button></div>}
    {section === "people" && <><PanelContentHeader title="People" /><PeopleList people={contributors} /></>}
    {section === "activity" && <>
      <PanelContentHeader title="Activity" />
      <ol role="list" className="document-activity">{view.history.map(entry => <li key={entry.revision}>
        <History size={16} aria-hidden="true" /><div><strong>{entry.actor}</strong><time dateTime={entry.at}>{new Date(entry.at).toLocaleString()}</time></div>
      </li>)}</ol>
      {view.receipts.length > 0 && <ol role="list" className="document-activity">{view.receipts.map(receipt => <li key={receipt.id}><FileCheck2 size={16} aria-hidden="true" /><div><strong>{receipt.actor}</strong><span>{receiptSentence(receipt)}</span><time dateTime={receipt.at}>{new Date(receipt.at).toLocaleString()}</time>{receipt.rationale && <p>{receipt.rationale}</p>}</div></li>)}</ol>}
    </>}
    {section === "links" && <><PanelContentHeader title="Links" />{!view.links.outgoing.length && !view.links.backlinks.length && !view.links.unresolved.length && <p className="knowledge-meta">No linked documents.</p>}<ul role="list" className="knowledge-links">
      {view.links.outgoing.map(link => <li key={`out-${link.rel}-${link.document.id}`}><Button variant="ghost" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</Button><span>{link.rel}</span></li>)}
      {view.links.backlinks.map(link => <li key={`in-${link.rel}-${link.document.id}`}><Button variant="ghost" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</Button><span>Links here</span></li>)}
      {view.links.unresolved.map(link => <li key={`missing-${link.rel}-${link.target}`}>{link.target}</li>)}
    </ul></>}
  </section>;
}

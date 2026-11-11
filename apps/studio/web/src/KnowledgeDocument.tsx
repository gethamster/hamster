import { useEffect, useState } from "react";
import { ArrowLeft, Check, Copy, FileCheck2, History } from "lucide-react";
import { MarkdownView } from "./MarkdownView";
import { splitFrontmatter } from "./markdown.mjs";
import { receiptSentence } from "./knowledge.mjs";
import { PageTabs } from "./components/PageTabs";
import { KnowledgeIcon, KnowledgeStanding } from "./KnowledgeList";
import { knowledgeTypeLabel } from "./knowledge.mjs";
import { InlineDocumentField } from "./components/InlineDocumentField";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PeopleList } from "./components/PeopleList";
import { useActionFeedback } from "./components/ActionFeedback";
import { Button } from "./components/ui/button";
import { useKnowledgeDraft } from "./useKnowledgeDraft";
import type { DocumentView } from "./knowledge-types";
import { TermFacts } from "./TermFacts";
import { TermAnchors } from "./TermAnchors";

type View = "document" | "activity" | "people" | "links" | "review";
export function KnowledgeDocument({ view, projectId, onClose, onSaved, rationale, setRationale, pending, open, decide, active = true }: {
  view: DocumentView; projectId: string; active?: boolean; onClose: () => void; onSaved: (view: DocumentView) => void;
  rationale: string; setRationale: (value: string) => void; pending: boolean;
  open: (id: string, revision?: string) => void; decide: (action: "accept" | "reject" | "retire") => Promise<void>;
}) {
  const [requestedSection, setSection] = useState<View>("document");
  const [copied, setCopied] = useState(false);
  useEffect(() => { if (!copied) return; const timer = setTimeout(() => setCopied(false), 1800); return () => clearTimeout(timer); }, [copied]);
  const feedback = useActionFeedback();
  const draft = useKnowledgeDraft(projectId, view, onSaved);
  const atHead = view.revision === view.head;
  const decidable = atHead && view.canDecide && view.document.standing === "proposed";
  const retirable = atHead && view.canDecide && view.document.standing === "accepted";
  const section = requestedSection === "review" && !decidable && !retirable ? "document" : requestedSection;
  const contributors = view.contributors ?? [...new Map(view.history.filter(entry => entry.actorId).map(entry => [entry.actorId!, { id: entry.actorId!, name: entry.actor }])).values()];
  async function copyId() {
    try { await navigator.clipboard.writeText(view.document.id); setCopied(true); }
    catch { feedback("The document ID could not be copied."); }
  }
  return <section className="knowledge-document">
    <div className="knowledge-reader-toolbar">
      <Button variant="ghost" size="sm" onClick={onClose}><ArrowLeft size={16} />Knowledge</Button>
      <span className="knowledge-meta">{atHead ? "Current version" : "Historical version"}</span>
    </div>
    <div className="knowledge-document-meta"><KnowledgeIcon item={view.document} /><span>{knowledgeTypeLabel(view.document.type)}</span><KnowledgeStanding item={view.document} /></div>
    <PageTabs<View> ariaLabel="Knowledge document views" value={section} onChange={setSection} items={[
      { value: "document", label: "Document" }, { value: "links", label: "Links" },
      { value: "activity", label: "Activity" }, { value: "people", label: "People" },
      ...((decidable || retirable) ? [{ value: "review" as const, label: decidable ? "Review proposal" : "Guidance" }] : []),
    ]} />
    <span role="status" className="sr-only">{copied ? "Document ID copied" : ""}</span>
    {section === "document" && <>
      <PanelContentHeader title={<InlineDocumentField title value={draft.title} onChange={draft.setTitle} onCommit={() => void draft.save()}
        label="Document title" placeholder="Untitled" readOnly={draft.locked} />} />
      {view.document.term && <TermFacts term={view.document.term} />}
      {view.document.term && view.document.term.represents.length > 0 && <TermAnchors active={active} projectId={projectId} termId={view.document.id} />}
      {!atHead && <div className="document-history-notice"><span>Historical version</span><Button variant="ghost" size="sm" onClick={() => open(view.document.id)}>View current</Button></div>}
      {decidable && <div className="document-history-notice" role="status"><span>Proposal waiting for your decision</span><Button variant="secondary" size="sm" onClick={() => setSection("review")}>Review and decide</Button></div>}
      <InlineDocumentField value={draft.content} onChange={draft.setContent} onCommit={() => void draft.save()} label="Document content" placeholder="Start writing"
        readOnly={draft.locked} renderValue={content => <MarkdownView content={splitFrontmatter(content).body} frontmatter={false} />} />
      <details className="knowledge-document-details"><summary>Document details</summary>
        <dl><dt>Path</dt><dd>{view.document.path}</dd><dt>Revision</dt><dd>{view.revision}</dd></dl>
        <Button variant="ghost" size="sm" aria-label={copied ? "Document ID copied" : "Copy document ID"} onClick={() => void copyId()}>{copied ? <Check size={16} /> : <Copy size={16} />}{copied ? "Copied" : "Copy document ID"}</Button>
      </details>
    </>}
    {draft.error && <div className="document-save-error" role="alert"><p>{draft.error}</p><Button size="sm" variant="secondary" onClick={() => void draft.save()}>Retry</Button><Button size="sm" variant="ghost" onClick={() => void draft.discard()}>Discard my changes</Button></div>}
    {section === "people" && <><PanelContentHeader title="People" /><PeopleList people={contributors.map(person => ({ ...person, detail: "Contributor" }))} /></>}
    {section === "activity" && <>
      <PanelContentHeader title="Activity" />
      <ol role="list" className="document-activity">{view.history.map(entry => <li key={entry.revision}>
        <History size={16} aria-hidden="true" /><div><strong>{entry.actor}</strong><span>Updated this document</span><time dateTime={entry.at}>{new Date(entry.at).toLocaleString()}</time></div>
        <Button size="sm" variant="ghost" disabled={entry.revision === view.revision} onClick={() => open(view.document.id, entry.revision)}>View</Button>
      </li>)}</ol>
      {view.receipts.length > 0 && <ol role="list" className="document-activity">{view.receipts.map(receipt => <li key={receipt.id}><FileCheck2 size={16} aria-hidden="true" /><div><strong>{receipt.actor}</strong><span>{receiptSentence(receipt)}</span><time dateTime={receipt.at}>{new Date(receipt.at).toLocaleString()}</time>{receipt.rationale && <p>{receipt.rationale}</p>}</div></li>)}</ol>}
    </>}
    {section === "links" && <><PanelContentHeader title="Links" />{!view.links.outgoing.length && !view.links.backlinks.length && !view.links.unresolved.length && <p className="knowledge-meta">No linked documents.</p>}<ul role="list" className="knowledge-links">
      {view.links.outgoing.map(link => <li key={`out-${link.rel}-${link.document.id}`}><Button variant="ghost" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</Button><span>{link.rel}</span></li>)}
      {view.links.backlinks.map(link => <li key={`in-${link.rel}-${link.document.id}`}><Button variant="ghost" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</Button><span>Links here</span></li>)}
      {view.links.unresolved.map(link => <li key={`missing-${link.rel}-${link.target}`}>{link.target}</li>)}
    </ul></>}
    {section === "review" && <>
      <PanelContentHeader title={view.document.title || (decidable ? "Review proposal" : "Agent guidance")} />
      <MarkdownView content={splitFrontmatter(view.document.content).body} frontmatter={false} />
      <p className="document-review-prompt">{decidable
        ? "Use this version as guidance for agents working on this project?"
        : "Agents follow this version as project guidance. You can stop using it while keeping its history."}</p>
      <label className="document-review-note">Reason (optional)<textarea value={rationale} maxLength={4000} onChange={event => setRationale(event.target.value)} /></label>
      <div className="document-review-actions">{decidable && <><Button disabled={pending} onClick={() => void decide("accept")}>Use as guidance</Button><Button variant="outline" disabled={pending} onClick={() => void decide("reject")}>Reject proposal</Button></>}
        {retirable && <Button variant="outline" disabled={pending} onClick={() => void decide("retire")}>Stop using as guidance</Button>}</div>
    </>}
  </section>;
}

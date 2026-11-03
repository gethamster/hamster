import { MarkdownView } from "./MarkdownView";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "./components/ui/button";
import { standingLabel } from "./knowledge.mjs";
import type { DocumentView } from "./knowledge-types";

export function KnowledgeDocument({ view, rationale, setRationale, pending, open, decide }: {
  view: DocumentView; rationale: string; setRationale: (value: string) => void; pending: boolean;
  open: (id: string, revision?: string) => void;
  decide: (action: "accept" | "reject" | "retire") => Promise<void>;
}) {
  const atHead = view.revision === view.head;
  const decidable = atHead && view.canDecide && view.document.standing !== "accepted" && view.document.standing !== "historical";
  const retirable = atHead && view.canDecide && view.document.standing === "accepted";
  return <section className="knowledge-document">
    <PanelContentHeader title={view.document.title || view.document.path} />
    <p className="knowledge-meta">
      <span className={`knowledge-standing standing-${view.document.standing}`}>{standingLabel(view.document.standing)}</span>
      {" "}{view.document.path} · revision {view.revision.slice(0, 8)}{atHead ? " (current)" : " (historical revision)"}
    </p>
    {!atHead && view.head && <Button variant="outline" size="sm" onClick={() => open(view.document.id)}>View current revision</Button>}
    {view.document.rationale && <p className="knowledge-rationale"><strong>Rationale:</strong> {view.document.rationale}</p>}
    <MarkdownView content={view.document.content} />
    {decidable && <div className="knowledge-decision" aria-label="Decision">
      <label>Decision note<textarea value={rationale} maxLength={4000} onChange={event => setRationale(event.target.value)} /></label>
      <p>Deciding records your choice on revision {view.revision.slice(0, 8)} exactly. Accepting supersedes any accepted record this proposal names.</p>
      <Button disabled={pending} onClick={() => void decide("accept")}>Accept this revision</Button>{" "}
      <Button variant="outline" disabled={pending} onClick={() => void decide("reject")}>Reject</Button>
    </div>}
    {retirable && <div className="knowledge-decision" aria-label="Retirement">
      <label>Retirement note<textarea value={rationale} maxLength={4000} onChange={event => setRationale(event.target.value)} /></label>
      <p>Retiring withdraws this accepted revision {view.revision.slice(0, 8)} from future guidance. Its text and decisions stay in history.</p>
      <Button variant="outline" disabled={pending} onClick={() => void decide("retire")}>Retire this revision</Button>
    </div>}
    <h3>Links</h3>
    <ul className="knowledge-links">
      {view.links.outgoing.map(link => <li key={`o-${link.rel}-${link.document.id}`}>{link.rel} → <button type="button" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</button> <em>{standingLabel(link.document.standing)}</em></li>)}
      {view.links.backlinks.map(link => <li key={`b-${link.rel}-${link.document.id}`}><button type="button" onClick={() => open(link.document.id)}>{link.document.title || link.document.path}</button> {link.rel} → this <em>{standingLabel(link.document.standing)}</em></li>)}
      {view.links.unresolved.map(link => <li key={`u-${link.rel}-${link.target}`}>{link.rel} → {link.target} <em>unresolved</em></li>)}
      {view.links.outgoing.length + view.links.backlinks.length + view.links.unresolved.length === 0 && <li>No links.</li>}
    </ul>
    <h3>Revision history</h3>
    <ul className="knowledge-history">
      {view.history.map(entry => <li key={entry.revision}><button type="button" aria-current={entry.revision === view.revision || undefined} onClick={() => open(view.document.id, entry.revision)}>{entry.revision.slice(0, 8)}</button> {entry.actor} · {new Date(entry.at).toLocaleString()} · {entry.path}</li>)}
    </ul>
    {view.receipts.length > 0 && <><h3>Decisions</h3>
      <ul className="knowledge-history">
        {view.receipts.map(receipt => <li key={receipt.id}>{receipt.actor} {receipt.action === "accept" ? "accepted" : receipt.action === "retire" ? "retired" : "rejected"} revision {receipt.reviewedRevision.slice(0, 8)} · {new Date(receipt.at).toLocaleString()}{receipt.rationale ? ` · “${receipt.rationale}”` : ""}</li>)}
      </ul></>}
  </section>;
}

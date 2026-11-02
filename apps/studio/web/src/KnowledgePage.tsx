import { useEffect, useState } from "react";
import { ArrowLeft } from "lucide-react";
import { request, post, operationId } from "./api";
import { MarkdownView } from "./MarkdownView";
import { PageShell } from "./components/PageShell";
import { PageContent } from "./components/PageContent";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PillPicker } from "./components/PillPicker";
import { SearchInput } from "./components/SearchInput";
import { Button } from "./components/ui/button";
import { knowledgeRoute, knowledgeHash, standingLabel, type Standing } from "./knowledge.mjs";
import "./knowledge.css";

type Summary = { id: string; path: string; revision: string; type?: string | null; title?: string | null; status?: string | null; standing: Standing; appliesTo?: string[]; snippet?: string; score?: number };
type Link = { rel: string; document: Summary };
type HistoryEntry = { revision: string; path: string; actor: string; at: string };
type Receipt = { id: string; action: "accept" | "reject" | "retire"; reviewedRevision: string; revision: string | null; rationale: string; actor: string; at: string; superseded: string[] };
type DocumentView = {
  revision: string;
  head: string | null;
  canDecide: boolean;
  document: Summary & { content: string; rationale?: string | null };
  links: { outgoing: Link[]; backlinks: Link[]; unresolved: { rel: string; target: string }[] };
  history: HistoryEntry[];
  receipts: Receipt[];
};

const standings = [["", "All"], ["accepted", "Accepted guidance"], ["proposed", "Proposals"], ["historical", "Historical"], ["reference", "Reference"]];

/** Knowledge is agent-authored OKF files; Studio shows it and records human decisions. */
export function KnowledgePage({ orgId }: { orgId?: string }) {
  const [route, setRoute] = useState(() => knowledgeRoute(window.location.hash));
  const [projects, setProjects] = useState<{ id: string; name: string }[]>([]);
  const [query, setQuery] = useState("");
  const [standing, setStanding] = useState("");
  const [results, setResults] = useState<Summary[]>([]);
  const [corpusRevision, setCorpusRevision] = useState<string | null>(null);
  const [view, setView] = useState<DocumentView | null>(null);
  const [rationale, setRationale] = useState("");
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    const onHash = () => setRoute(knowledgeRoute(window.location.hash));
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);
  useEffect(() => {
    void request<{ id: string; name: string }[]>(`/api/v1/projects${orgId ? `?orgId=${encodeURIComponent(orgId)}` : ""}`)
      .then(items => {
        setProjects(items);
        if (!route.project && items[0]) window.location.hash = knowledgeHash({ project: items[0].id });
      })
      .catch(failure => setError(failure instanceof Error ? failure.message : "Projects are unavailable."));
  }, [orgId]);
  useEffect(() => {
    if (!route.project) return;
    const controller = new AbortController();
    const base = `/api/v1/projects/${route.project}/knowledge`;
    const path = query.trim()
      ? `${base}/search?q=${encodeURIComponent(query)}${standing ? `&standing=${standing}` : ""}`
      : `${base}/documents${standing ? `?standing=${standing}` : ""}`;
    const timer = setTimeout(() => {
      void request<{ revision: string | null; results?: Summary[]; documents?: Summary[] }>(path, { signal: controller.signal })
        .then(value => { setResults(value.results ?? value.documents ?? []); setCorpusRevision(value.revision); setError(""); })
        .catch(failure => { if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : "Search failed."); });
    }, 200);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [route.project, query, standing, reload]);
  useEffect(() => {
    if (!route.project || !route.doc) { setView(null); return; }
    const controller = new AbortController();
    const revision = route.revision ? `?revision=${route.revision}` : "";
    void request<DocumentView>(`/api/v1/projects/${route.project}/knowledge/documents/${route.doc}${revision}`, { signal: controller.signal })
      .then(value => { setView(value); setError(""); })
      .catch(failure => { if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : "The document is unavailable."); });
    return () => controller.abort();
  }, [route.project, route.doc, route.revision, reload]);

  const open = (doc: string, revision?: string) => { window.location.hash = knowledgeHash({ project: route.project, doc, revision }); };
  async function decide(action: "accept" | "reject" | "retire") {
    if (!view || !route.project) return;
    setPending(true); setError("");
    try {
      await post(`/api/v1/projects/${route.project}/knowledge/decisions`, { operationId: operationId(), fileId: view.document.id, revision: view.revision, action, rationale });
      setRationale("");
      window.location.hash = knowledgeHash({ project: route.project, doc: view.document.id });
      setReload(value => value + 1);
    } catch (failure) { setError(failure instanceof Error ? failure.message : "The decision was not recorded."); }
    finally { setPending(false); }
  }

  const atHead = view !== null && view.revision === view.head;
  const decidable = view !== null && atHead && view.canDecide && view.document.standing !== "accepted" && view.document.standing !== "historical";
  const retirable = view !== null && atHead && view.canDecide && view.document.standing === "accepted";
  return <div className="app-shell">
    <PageShell screenKey="knowledge">
      <PageContent className="knowledge-page" spacing="responsive">
        <div className="knowledge-toolbar">
          <Button variant="ghost" size="sm" onClick={() => { window.location.hash = ""; }}><ArrowLeft size={15} aria-hidden="true" /> Workspace</Button>
          {projects.length > 0 && <PillPicker ariaLabel="Project" value={route.project || ""} onChange={project => { window.location.hash = knowledgeHash({ project }); }} options={projects.map(p => ({ value: p.id, label: p.name }))} />}
          <PillPicker ariaLabel="Standing" value={standing} onChange={setStanding} options={standings.map(([value, label]) => ({ value, label }))} />
        </div>
        <div className="knowledge-layout">
          <section aria-label="Knowledge search" className="knowledge-results">
            <SearchInput label="Search knowledge" value={query} onChange={setQuery} />
            <p className="knowledge-meta">{corpusRevision ? `Published revision ${corpusRevision.slice(0, 8)}` : "No published knowledge yet"}</p>
            <ul>
              {results.map(item => <li key={item.id}>
                <button type="button" className="knowledge-result" aria-current={route.doc === item.id || undefined} onClick={() => open(item.id)}>
                  <span className="knowledge-title">{item.title || item.path}</span>
                  <span className={`knowledge-standing standing-${item.standing}`}>{standingLabel(item.standing)}</span>
                  <span className="knowledge-path">{item.type ? `${item.type} · ` : ""}{item.path}</span>
                  {item.snippet && <span className="knowledge-snippet">{item.snippet}</span>}
                </button>
              </li>)}
            </ul>
          </section>
          <section aria-label="Knowledge document" className="knowledge-document">
            {error && <p role="alert">{error}</p>}
            {view ? <>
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
            </> : <p className="knowledge-meta">Select a document to read it.</p>}
          </section>
        </div>
      </PageContent>
    </PageShell>
  </div>;
}

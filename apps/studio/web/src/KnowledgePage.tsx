import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { flushSync } from "react-dom";
import { History, Link, X } from "lucide-react";
import { request, post, operationId } from "./api";
import { MarkdownView } from "./MarkdownView";
import { PageHeader } from "./components/PageHeader";
import { ListDisplay, cardViews } from "./components/ListDisplay";
import { ListToolbar } from "./components/ListToolbar";
import { PanelActions } from "./components/PanelActions";
import { Panel, ReorderablePanels, useStackedPanes } from "./components/ReorderablePanels";
import { useActionFeedback } from "./components/ActionFeedback";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { PillPicker } from "./components/PillPicker";
import { SearchInput } from "./components/SearchInput";
import { Button } from "./components/ui/button";
import { EmptyList } from "./components/EmptyList";
import { displayTitle } from "./display-title.mjs";
import { TEXT_LIMIT_BYTES, withinTextLimit } from "./text-limit.mjs";
import { knowledgeRoute, knowledgeHash, moveIndex, readKnowledgeView, saveKnowledgeView, standingLabel, type KnowledgeView, type Standing } from "./knowledge.mjs";
import "./components/field-shell.css";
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

type UserStorage = Pick<Storage, "getItem" | "setItem">;

/**
 * Knowledge is agent-authored OKF files; Studio shows it and records human decisions.
 * The collection and the open document are the same work panes as a thread and its panels.
 */
export function KnowledgePage({ orgId, storage }: { orgId?: string; storage: UserStorage }) {
  const [route, setRoute] = useState(() => knowledgeRoute(window.location.hash));
  const [projects, setProjects] = useState<{ id: string; name: string }[]>([]);
  const stacked = useStackedPanes();
  const [query, setQuery] = useState("");
  const [standing, setStanding] = useState("");
  // The query and standing the current results answer; the search is debounced, so they can lag the inputs.
  const [resultsFor, setResultsFor] = useState<{ query: string; standing: string } | null>(null);
  const [results, setResults] = useState<Summary[]>([]);
  const [corpusRevision, setCorpusRevision] = useState<string | null>(null);
  const [view, setView] = useState<DocumentView | null>(null);
  const [rationale, setRationale] = useState("");
  const [noteError, setNoteError] = useState("");
  const noteErrorId = useId();
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  const [reload, setReload] = useState(0);
  const [display, setDisplay] = useState<KnowledgeView>(() => readKnowledgeView(storage));
  const [historyFor, setHistoryFor] = useState<string | null>(null);
  const [focusId, setFocusId] = useState<string | null>(null);
  const items = useRef(new Map<string, HTMLButtonElement>());
  const feedback = useActionFeedback();
  // A bare #knowledge (the sidebar link) reads the first project.
  const project = route.project || projects[0]?.id || null;

  useEffect(() => {
    const onHash = () => setRoute(knowledgeRoute(window.location.hash));
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);
  useEffect(() => {
    void request<{ id: string; name: string }[]>(`/api/v1/projects${orgId ? `?orgId=${encodeURIComponent(orgId)}` : ""}`)
      .then(items => {
        setProjects(items);
      })
      .catch(failure => setError(failure instanceof Error ? failure.message : "Projects are unavailable."));
  }, [orgId]);
  useEffect(() => {
    if (!project) return;
    const controller = new AbortController();
    const base = `/api/v1/projects/${project}/knowledge`;
    const path = query.trim()
      ? `${base}/search?q=${encodeURIComponent(query)}${standing ? `&standing=${standing}` : ""}`
      : `${base}/documents${standing ? `?standing=${standing}` : ""}`;
    const timer = setTimeout(() => {
      void request<{ revision: string | null; results?: Summary[]; documents?: Summary[] }>(path, { signal: controller.signal })
        .then(value => { setResults(value.results ?? value.documents ?? []); setResultsFor({ query, standing }); setCorpusRevision(value.revision); setError(""); })
        .catch(failure => { if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : "Search failed."); });
    }, 200);
    return () => { clearTimeout(timer); controller.abort(); };
  }, [project, query, standing, reload]);
  useEffect(() => {
    if (!project || !route.doc) { setView(null); return; }
    const controller = new AbortController();
    const revision = route.revision ? `?revision=${route.revision}` : "";
    void request<DocumentView>(`/api/v1/projects/${project}/knowledge/documents/${route.doc}${revision}`, { signal: controller.signal })
      .then(value => { setView(value); setError(""); })
      .catch(failure => { if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : "The document is unavailable."); });
    return () => controller.abort();
  }, [project, route.doc, route.revision, reload]);

  const open = (doc: string, revision?: string) => { window.location.hash = knowledgeHash({ project: project, doc, revision }); };
  /** Closing returns focus to the item that was open, so the keyboard picks up where it left off. */
  function close() {
    const doc = route.doc;
    window.location.hash = knowledgeHash({ project: project });
    // Render the closed route now: when panes stack, the row being focused is in the pane this unhides.
    flushSync(() => setRoute(knowledgeRoute(window.location.hash)));
    if (doc) items.current.get(doc)?.focus({ preventScroll: true });
  }
  useEffect(() => {
    if (!route.doc) return;
    const escape = (event: globalThis.KeyboardEvent) => {
      // Panel drags and popovers handle their own Escape; text fields keep theirs.
      if (event.key !== "Escape" || event.defaultPrevented) return;
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest("input, textarea, select, [role='dialog'], [data-base-ui-popup], .list-display-popup")) return;
      event.preventDefault();
      close();
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [project, route.doc]);
  function changeDisplay(next: string) {
    if (next !== "list" && next !== "cards") return;
    setDisplay(next);
    if (!saveKnowledgeView(storage, next)) feedback("Your display preference could not be saved.");
  }
  async function copyLink() {
    const url = `${window.location.origin}${window.location.pathname}#${knowledgeHash({ ...route, project })}`;
    try { await navigator.clipboard.writeText(url); feedback("Link copied."); }
    catch { feedback("The link could not be copied."); }
  }
  /** One tab stop for the collection; arrows move it, by row in a list and by column in cards. */
  const tabId = results.some(item => item.id === focusId) ? focusId : results.find(item => item.id === route.doc)?.id ?? results[0]?.id;
  function rove(event: KeyboardEvent<HTMLUListElement>) {
    const index = results.findIndex(item => item.id === tabId);
    const buttons = results.map(item => items.current.get(item.id));
    const tops = buttons.map(button => button?.offsetTop);
    const columns = display === "cards" ? Math.max(1, tops.filter(top => top === tops[0]).length) : 1;
    const next = moveIndex(event.key, index, results.length, columns);
    if (next === null) return;
    event.preventDefault();
    setFocusId(results[next].id);
    buttons[next]?.focus();
  }
  async function decide(action: "accept" | "reject" | "retire") {
    if (!view || !project) return;
    if (!withinTextLimit(rationale)) { setNoteError("Keep the note to 4,000 bytes or fewer."); return; }
    setPending(true); setError(""); setNoteError("");
    try {
      await post(`/api/v1/projects/${project}/knowledge/decisions`, { operationId: operationId(), fileId: view.document.id, revision: view.revision, action, rationale });
      setRationale("");
      window.location.hash = knowledgeHash({ project: project, doc: view.document.id });
      setReload(value => value + 1);
    } catch (failure) { setError(failure instanceof Error ? failure.message : "The decision was not recorded."); }
    finally { setPending(false); }
  }

  const atHead = view !== null && view.revision === view.head;
  const decidable = view !== null && atHead && view.canDecide && view.document.standing !== "accepted" && view.document.standing !== "historical";
  const retirable = view !== null && atHead && view.canDecide && view.document.standing === "accepted";
  const showingHistory = view !== null && historyFor === view.document.id;
  const reading = view && view.document.id === route.doc ? view : null;
  return <ReorderablePanels scope="knowledge-panes" className="workspace-panes knowledge-page">
    {/* Stacked panes give the reader the whole screen; close (X or Escape) returns to the list. */}
    <Panel id="collection" label="Knowledge" minWidth={320} surface="page" hidden={stacked && !!route.doc}>
      <PageHeader title="Knowledge" />
      <ListToolbar
        filters={<>
          {projects.length > 0 && <PillPicker ariaLabel="Project" value={project || ""} onChange={next => { window.location.hash = knowledgeHash({ project: next }); }} options={projects.map(p => ({ value: p.id, label: p.name }))} />}
          <PillPicker ariaLabel="Standing" value={standing} onChange={setStanding} options={standings.map(([value, label]) => ({ value, label }))} />
        </>}
        search={<SearchInput label="Search knowledge" value={query} onChange={setQuery} />}
        actions={<ListDisplay view={display} onView={changeDisplay} views={cardViews} viewLabel="Knowledge view" />}
      />
      {error && !route.doc
        ? <p role="alert">{error}</p>
        : <p className="knowledge-meta">{corpusRevision ? `Published revision ${corpusRevision.slice(0, 8)}` : "No published knowledge yet"}</p>}
      <ul className="knowledge-collection" data-view={display} aria-label="Knowledge documents" onKeyDown={rove}>
        {results.map(item => <li key={item.id}>
          <button type="button" className="knowledge-result" aria-current={route.doc === item.id || undefined}
            tabIndex={item.id === tabId ? 0 : -1}
            ref={button => { if (button) items.current.set(item.id, button); else items.current.delete(item.id); }}
            onFocus={() => setFocusId(item.id)} onClick={() => open(item.id)}>
            <span className="knowledge-title" dir="auto" title={display === "cards" ? displayTitle(item) : undefined}>{displayTitle(item)}</span>
            <span className={`knowledge-standing standing-${item.standing}`}>{standingLabel(item.standing)}</span>
            {display === "cards" && item.snippet
              ? <span className="knowledge-snippet">{item.snippet}</span>
              : <>
                <span className="knowledge-path" title={item.path}>{item.type ? `${item.type} · ` : ""}{item.path}</span>
                {item.snippet && <span className="knowledge-snippet">{item.snippet}</span>}
              </>}
          </button>
        </li>)}
      </ul>
      {corpusRevision && results.length === 0 && !error && (query.trim() || standing) && resultsFor?.query === query && resultsFor.standing === standing &&
        <EmptyList message="No matching documents." action={{ label: "Reset filters", onClick: () => { setQuery(""); setStanding(""); } }} />}
    </Panel>
    <Panel id="reader" label="Document" minWidth={320} hidden={!route.doc}>
      {route.doc && <>
        <div className="docked-page-heading">
          <p className="knowledge-reader-meta">
            {reading && <>
              <span className={`knowledge-standing standing-${reading.document.standing}`}>{standingLabel(reading.document.standing)}</span>
              <span className="knowledge-reader-revision">Revision {reading.revision.slice(0, 8)}{atHead ? "" : " (historical)"}</span>
            </>}
          </p>
          <div className="panel-toolbar-actions">
            <Button variant="ghost" size="icon-sm" aria-label="Copy link" title="Copy link" onClick={() => void copyLink()}>
              <Link size={17} aria-hidden="true" />
            </Button>
            {reading && <PanelActions ariaLabel="Document context" items={[
              { label: "History", icon: History, active: showingHistory, onClick: () => setHistoryFor(showingHistory ? null : reading.document.id) },
            ]} />}
            <Button variant="ghost" size="icon-sm" aria-label="Close document" title="Close document" onClick={close}>
              <X size={16} />
            </Button>
          </div>
        </div>
        <section aria-label="Knowledge document" className="knowledge-document">
          {error && <p role="alert">{error}</p>}
          {reading && <>
            <PanelContentHeader title={showingHistory ? "History" : displayTitle(reading.document)} />
            {showingHistory ? <>
              <h3>Revisions</h3>
              <ul className="knowledge-history">
                {reading.history.map(entry => <li key={entry.revision}><button type="button" aria-current={entry.revision === reading.revision || undefined} onClick={() => { setHistoryFor(null); open(reading.document.id, entry.revision); }}>{entry.revision.slice(0, 8)}</button> {entry.actor} · {new Date(entry.at).toLocaleString()} · {entry.path}</li>)}
              </ul>
              {reading.receipts.length > 0 && <><h3>Decisions</h3>
                <ul className="knowledge-history">
                  {reading.receipts.map(receipt => <li key={receipt.id}>{receipt.actor} {receipt.action === "accept" ? "accepted" : receipt.action === "retire" ? "retired" : "rejected"} revision {receipt.reviewedRevision.slice(0, 8)} · {new Date(receipt.at).toLocaleString()}{receipt.rationale ? ` · “${receipt.rationale}”` : ""}</li>)}
                </ul></>}
            </> : <>
              <p className="knowledge-path" title={reading.document.path}>{reading.document.type ? `${reading.document.type} · ` : ""}{reading.document.path}</p>
              {!atHead && reading.head && <Button variant="outline" size="sm" onClick={() => open(reading.document.id)}>View current revision</Button>}
              {reading.document.rationale && <p className="knowledge-rationale"><strong>Rationale:</strong> {reading.document.rationale}</p>}
              <MarkdownView content={reading.document.content} omitTitle={reading.document.title ?? undefined} />
              {decidable && <div className="knowledge-decision" aria-label="Decision">
                <label>Decision note<textarea value={rationale} maxLength={TEXT_LIMIT_BYTES} aria-invalid={!!noteError || undefined} aria-describedby={noteError ? noteErrorId : undefined} onChange={event => { setRationale(event.target.value); setNoteError(""); }} /></label>
                {noteError && <p id={noteErrorId} className="field-error" role="alert">{noteError}</p>}
                <p>Deciding records your choice on revision {reading.revision.slice(0, 8)} exactly. Accepting supersedes any accepted record this proposal names.</p>
                <Button disabled={pending} onClick={() => void decide("accept")}>Accept this revision</Button>{" "}
                <Button variant="outline" disabled={pending} onClick={() => void decide("reject")}>Reject</Button>
              </div>}
              {retirable && <div className="knowledge-decision" aria-label="Retirement">
                <label>Retirement note<textarea value={rationale} maxLength={TEXT_LIMIT_BYTES} aria-invalid={!!noteError || undefined} aria-describedby={noteError ? noteErrorId : undefined} onChange={event => { setRationale(event.target.value); setNoteError(""); }} /></label>
                {noteError && <p id={noteErrorId} className="field-error" role="alert">{noteError}</p>}
                <p>Retiring withdraws this accepted revision {reading.revision.slice(0, 8)} from future guidance. Its text and decisions stay in history.</p>
                <Button variant="outline" disabled={pending} onClick={() => void decide("retire")}>Retire this revision</Button>
              </div>}
              <h3>Links</h3>
              <ul className="knowledge-links">
                {reading.links.outgoing.map(link => <li key={`o-${link.rel}-${link.document.id}`}>{link.rel} → <button type="button" onClick={() => open(link.document.id)}>{displayTitle(link.document)}</button> <em>{standingLabel(link.document.standing)}</em></li>)}
                {reading.links.backlinks.map(link => <li key={`b-${link.rel}-${link.document.id}`}><button type="button" onClick={() => open(link.document.id)}>{displayTitle(link.document)}</button> {link.rel} → this <em>{standingLabel(link.document.standing)}</em></li>)}
                {reading.links.unresolved.map(link => <li key={`u-${link.rel}-${link.target}`}>{link.rel} → {link.target} <em>unresolved</em></li>)}
                {reading.links.outgoing.length + reading.links.backlinks.length + reading.links.unresolved.length === 0 && <li>No links.</li>}
              </ul>
            </>}
          </>}
        </section>
      </>}
    </Panel>
  </ReorderablePanels>;
}

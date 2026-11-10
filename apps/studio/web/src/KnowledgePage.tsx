import { useProjectSelection } from "./components/useProjectSelection";
import { useMemo, useEffect, useState, useRef } from "react";
import { ApiError, apiSession, request, post, operationId } from "./api";
import { ListPanel } from "./components/ListPanel";
import { SearchInput } from "./components/SearchInput";
import { Button } from "./components/ui/button";
import { knowledgeRoute, knowledgeHash, isKnowledgeHash, standingLabel, knowledgeListPaths, mergeKnowledgeResults, STANDING_GROUPS } from "./knowledge.mjs";
import { Grid2X2, History, Plus, Table2, X } from "lucide-react";
import { VocabularyChanges } from "./VocabularyChanges";
import { ListDisplay } from "./components/ListDisplay";
import { FileList } from "./components/FileList";
import { Panel, ReorderablePanels, useStackedPanes } from "./components/ReorderablePanels";
import { useListLayout } from "./components/useListLayout";
import { LoadingPulse } from "./components/LoadingPulse";
import { KnowledgeDocument } from "./KnowledgeDocument";
import { KnowledgeEditor } from "./KnowledgeEditor";
import type { Summary, DocumentView } from "./knowledge-types";
import { displayTitle } from "./display-title.mjs";
import { withinTextLimit } from "./text-limit.mjs";
import "./knowledge.css";
import { userMessage } from "./api-errors.mjs";


/** Vocabulary is the project's `type: term` documents; everything else is other knowledge. */
function kindMatches(item: Summary, kinds: string[]) {
  if (!kinds.length) return true;
  return kinds.includes(item.type === "term" ? "vocabulary" : "other");
}

const standings = [["", "All"], ...STANDING_GROUPS];

/** Browse canonical OKF documents and open their content in the shared panels. */
export function KnowledgePage({ orgId, active = true }: { orgId?: string; active?: boolean }) {
  const [route, setRoute] = useState(() => knowledgeRoute(window.location.hash));
  const [projects, setProjects] = useState<{ id: string; name: string; archived?: boolean }[]>(() =>
    (apiSession()?.projects || []).filter(project => !orgId || project.orgId === orgId));
  const activeProjects = useMemo(() => projects.filter(project => !project.archived), [projects]);
  const [selectedProject, selectProject] = useProjectSelection(orgId || "", activeProjects);
  const archived = projects.some(project => project.id === route.project && project.archived);
  const stacked = useStackedPanes();
  const lastRouteProject = useRef<string | null>(null);
  const [query, setQuery] = useState("");
  const [standing, setStanding] = useState<string[]>([]);
  const [kinds, setKinds] = useState<string[]>([]);
  const [results, setResults] = useState<Summary[]>([]);
  const [creating, setCreating] = useState(false);
  const [feed, setFeed] = useState(false);
  const [layout, setLayout] = useListLayout("studio.knowledge-layout", "grid");
  const [view, setView] = useState<DocumentView | null>(null);
  const [rationale, setRationale] = useState("");
  const [listError, setListError] = useState("");
  const [docError, setDocError] = useState("");
  const [pending, setPending] = useState(false);
  const [reload, setReload] = useState(0);
  const loadedDocument = useRef("");
  const current = useRef({ active, route });
  current.current = { active, route };
  useEffect(() => {
    current.current = { ...current.current, active };
    return () => { current.current = { ...current.current, active: false }; };
  }, [active]);

  useEffect(() => {
    if (!active) return;
    const onHash = () => { if (isKnowledgeHash(window.location.hash)) setRoute(knowledgeRoute(window.location.hash)); };
    onHash();
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, [active]);
  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    void request<{ id: string; name: string; archived?: boolean }[]>(`/api/v1/projects${orgId ? `?orgId=${encodeURIComponent(orgId)}` : ""}`, { signal: controller.signal })
      .then(items => { if (!controller.signal.aborted) setProjects(items); })
      .catch(failure => {
        if (controller.signal.aborted) return;
        if (failure instanceof ApiError && [401, 403].includes(failure.status)) { setProjects([]); setResults([]); setView(null); }
        setListError(userMessage(failure, "Projects are unavailable. Refresh the page."));
      });
    return () => controller.abort();
  }, [orgId, active]);
  useEffect(() => {
    if (!active || !isKnowledgeHash(window.location.hash) || knowledgeRoute(window.location.hash).project !== route.project || !projects.length) return;
    if (route.project && projects.some(project => project.id === route.project)) {
      if (lastRouteProject.current !== route.project) {
        lastRouteProject.current = route.project;
        selectProject(route.project);
      }
    } else if (selectedProject) {
      lastRouteProject.current = null;
      window.location.hash = knowledgeHash({ project: selectedProject });
    }
  }, [active, route.project, projects, selectedProject, selectProject]);
  useEffect(() => {
    if (!active || !route.project) return;
    const controller = new AbortController();
    const paths = knowledgeListPaths(route.project, query, standing);
    void Promise.all(paths.map(path => request<{ results?: Summary[]; documents?: Summary[] }>(path, { signal: controller.signal })))
        .then(values => { if (!controller.signal.aborted) { setResults(mergeKnowledgeResults(values, !!query.trim())); setListError(""); } })
        .catch(failure => {
          if (controller.signal.aborted) return;
          if (failure instanceof ApiError && [401, 403].includes(failure.status)) { setResults([]); setView(null); }
          setListError(userMessage(failure, "Search failed. Refresh the page."));
        });
    return () => controller.abort();
  }, [active, route.project, query, standing, reload]);
  useEffect(() => {
    if (!active) return;
    const documentKey = `${route.project}:${route.doc}:${route.revision || "current"}`;
    if (loadedDocument.current !== documentKey) { setView(null); setRationale(""); }
    setDocError("");
    if (!route.project || !route.doc) return;
    const controller = new AbortController();
    const revision = route.revision ? `?revision=${route.revision}` : "";
    void request<DocumentView>(`/api/v1/projects/${route.project}/knowledge/documents/${route.doc}${revision}`, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) { loadedDocument.current = documentKey; setView(value); setDocError(""); } })
      .catch(failure => {
        if (controller.signal.aborted) return;
        if (failure instanceof ApiError && [401, 403].includes(failure.status)) setView(null);
        setDocError(userMessage(failure, "The document is unavailable. Refresh the page."));
      });
    return () => controller.abort();
  }, [active, route.project, route.doc, route.revision, reload]);

  const open = (doc: string, revision?: string) => { if (!current.current.active || current.current.route !== route || !isKnowledgeHash(window.location.hash)) return; window.location.hash = knowledgeHash({ project: route.project, doc, revision }); };
  async function decide(action: "accept" | "reject" | "retire") {
    if (!view || !route.project) return;
    if (!withinTextLimit(rationale)) { setDocError("Keep the reason to 4,000 bytes or fewer."); return; }
    setPending(true); setDocError("");
    try {
      await post(`/api/v1/projects/${route.project}/knowledge/decisions`, { operationId: operationId(), fileId: view.document.id, revision: view.revision, action, rationale });
      setRationale("");
      if (current.current.active && current.current.route === route && isKnowledgeHash(window.location.hash)) window.location.hash = knowledgeHash({ project: route.project, doc: view.document.id });
      setReload(value => value + 1);
    } catch (failure) { setDocError(userMessage(failure, "The decision was not recorded. Refresh the page.")); }
    finally { setPending(false); }
  }

  const close = () => { setCreating(false); window.location.hash = knowledgeHash({ project: route.project }); };
  return <ReorderablePanels hidden={!active} scope={`knowledge:${orgId || "personal"}`} className="knowledge-panels">
    <Panel id="library" label="Knowledge" hidden={stacked && (creating || !!route.doc)} surface="plain" contentWidth="standard" minWidth={320}>
      <ListPanel className="knowledge-page" title="Knowledge"
        actions={<>
          <Button variant="ghost" size="icon" aria-label="Vocabulary changed" aria-pressed={feed} disabled={!route.project} onClick={() => setFeed(value => !value)}><History size={18} /></Button>
          <Button variant="ghost" size="icon" aria-label="Add knowledge" disabled={!route.project || archived} onClick={() => { setCreating(true); window.location.hash = knowledgeHash({ project: route.project }); }}><Plus size={18} /></Button>
        </>}
        search={<SearchInput label="Search knowledge" value={query} onChange={setQuery} />}
        filters={[{ ariaLabel: "Filter knowledge status", singularLabel: "Status", pluralLabel: "Statuses", values: standing, onChange: setStanding,
          options: standings.filter(([value]) => value).map(([value, label]) => ({ value, label })) },
          { ariaLabel: "Filter knowledge kind", singularLabel: "Kind", pluralLabel: "Kinds", values: kinds, onChange: setKinds,
            options: [{ value: "vocabulary", label: "Vocabulary" }, { value: "other", label: "Other knowledge" }] }]}
        toolbarActions={<ListDisplay view={layout === "table" ? "table" : "grid"} onView={value => setLayout(value === "table" ? "table" : "grid")}
          viewLabel="Knowledge view" views={[{ value: "grid", label: "Grid", icon: Grid2X2 }, { value: "table", label: "Table", icon: Table2 }]} />}>
        {listError && <p role="alert">{listError}</p>}
        <FileList label="Knowledge items" view={layout === "table" ? "table" : "grid"} selectedId={route.doc || undefined}
          files={results.filter(item => kindMatches(item, kinds)).map(item => ({ id: item.id, title: displayTitle(item), type: item.type || "", status: standingLabel(item.standing) }))}
          onOpen={id => { setCreating(false); open(id); }} />
      </ListPanel>
    </Panel>
    <Panel id="vocabulary" label="Vocabulary changed" hidden={!feed || !route.project} minWidth={320}>
      {feed && route.project && <VocabularyChanges active={active} key={route.project} projectId={route.project} onClose={() => setFeed(false)} onOpenTerm={id => { setCreating(false); open(id); }} />}
    </Panel>
    <Panel id="document" label={creating ? "New knowledge" : "Knowledge document"} hidden={!creating && !route.doc} minWidth={320}>
      {creating && route.project ? <KnowledgeEditor key={route.project} projectId={route.project} onClose={close} onCreated={id => { setCreating(false); setStanding([]); setQuery(""); setReload(value => value + 1); open(id); }} />
        : view && view.document.id === route.doc && route.project ? <><KnowledgeDocument active={active} key={`${route.project}:${route.doc}:${route.revision || "current"}`} projectId={route.project} view={view} onClose={close}
          onSaved={updated => { setView(updated); setResults(items => items.map(item => item.id === updated.document.id ? { ...item, title: updated.document.title, revision: updated.revision } : item)); }}
          rationale={rationale} setRationale={setRationale} pending={pending} open={open} decide={decide} />
          {docError && <p role="alert">{docError}</p>}</>
        : route.doc ? <><div className="docked-page-heading"><div /><Button variant="ghost" size="icon-sm" aria-label="Close knowledge" onClick={close}><X size={16} /></Button></div>
          {docError ? <p role="alert">{docError}</p> : <LoadingPulse label="Loading…" />}</> : null}
    </Panel>
  </ReorderablePanels>;
}

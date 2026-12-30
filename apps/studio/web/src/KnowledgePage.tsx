import { useProjectSelection } from "./components/useProjectSelection";
import { useMemo, useEffect, useState, useRef } from "react";
import { useInfiniteQuery, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiSession, request, post, operationId } from "./api";
import { ListPanel } from "./components/ListPanel";
import { BusyLabel } from "./components/BusyLabel";
import { SearchInput } from "./components/SearchInput";
import { Button } from "./components/ui/button";
import { EmptyList } from "./components/EmptyList";
import { toast } from "./components/ui/sonner";
import { projectOrganization } from "./project-selection.mjs";
import { knowledgeRoute, isKnowledgeHash, knowledgeFilters, knowledgeListPath, knowledgeTypeLabel, decidedFacts, listedDocuments, neighborDocument, normalizeDisplay, KNOWLEDGE_GROUPS, LIST_STANDINGS, KNOWLEDGE_LIST_STALE_TIME_MS, KNOWLEDGE_DOCUMENT_STALE_TIME_MS, type KnowledgeFilters, type KnowledgeDisplay } from "./knowledge.mjs";
import { effectiveHash, knowledgeUrl, navigate, subscribeNavigation } from "./navigation.mjs";
import { ArrowLeft, X } from "lucide-react";
import { PageAddAction } from "./components/PageAddAction";
import { DocumentPaneToolbar } from "./components/DocumentPaneToolbar";
import { ListDisplay } from "./components/ListDisplay";
import { Skeleton } from "./components/ui/skeleton";
import { StatusRegion } from "./components/StatusRegion";
import { KnowledgeList } from "./KnowledgeList";
import { displayTitle } from "./display-title.mjs";
import { Panel, ReorderablePanels, useStackedPanes } from "./components/ReorderablePanels";
import { LoadingPulse } from "./components/LoadingPulse";
import { KnowledgeDocument } from "./KnowledgeDocument";
import { KnowledgeEditor } from "./KnowledgeEditor";
import type { Summary, BuildRequest, DocumentView } from "./knowledge-types";
import { withinTextLimit } from "./text-limit.mjs";
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { awaitsDecision, DECISION_REFRESH_MS } from "./decision-freshness.mjs";

type Props = { orgId?: string; active?: boolean };
type KnowledgePageResult = { revision: string | null; documents?: Summary[]; results?: Summary[]; types: string[]; total: number; nextOffset: number | null };
type PageCursor = { offset: number; revision?: string | null };
const DISPLAY_KEY = "studio.knowledge-display";
/** How the list reads (sort, grouping, excerpts) is a per-person preference, kept in this browser when it can be. */
function useDisplay() {
  const [display, set] = useState<KnowledgeDisplay>(() => {
    try { return normalizeDisplay(JSON.parse(window.localStorage.getItem(DISPLAY_KEY) || "null")); } catch { return normalizeDisplay(null); }
  });
  const change = (next: KnowledgeDisplay) => {
    set(next);
    try { window.localStorage.setItem(DISPLAY_KEY, JSON.stringify(next)); } catch { /* the choice still applies until the page closes */ }
  };
  return [display, change] as const;
}

/** Uses the shared WorkspaceApp QueryClient so Knowledge and thread documents share one cache. */
export function KnowledgePage(props: Props) {
  return <KnowledgeLibrary key={`${apiSession()?.user.id}:${props.orgId}`} {...props} />;
}
function KnowledgeLibrary({ orgId, active = true }: Props) {
  const client = useQueryClient();
  const [route, setRoute] = useState(() => knowledgeRoute(effectiveHash()));
  const [filters, setFilters] = useState(() => knowledgeFilters(effectiveHash()));
  const [search, setSearch] = useState(filters.query.trim());
  const [projects, setProjects] = useState<{ id: string; name: string; archived?: boolean }[]>(() =>
    (apiSession()?.projects || []).filter(project => !orgId || project.orgId === orgId));
  const activeProjects = useMemo(() => projects.filter(project => !project.archived), [projects]);
  const [selectedProject, selectProject] = useProjectSelection(orgId || "", activeProjects);
  const archived = projects.some(project => project.id === route.project && project.archived);
  const allowed = projects.some(project => project.id === route.project);
  const stacked = useStackedPanes();
  const lastRouteProject = useRef<string | null>(null);
  const [creating, setCreating] = useState(false);
  const returnDocumentId = useRef<string | null>(route.doc);
  const returnToAdd = useRef(false);
  if (route.doc) returnDocumentId.current = route.doc;
  const [display, setDisplay] = useDisplay();
  const [rationale, setRationale] = useState("");
  const [projectError, setProjectError] = useState("");
  const [decisionError, setDecisionError] = useState("");
  const [pending, setPending] = useState(false);
  const shownProjects = useRef(projects);
  shownProjects.current = projects;
  const current = useRef({ active, route, stacked });
  current.current = { active, route, stacked };
  useEffect(() => () => { current.current = { ...current.current, active: false }; }, []);
  useEffect(() => { const timer = setTimeout(() => setSearch(filters.query.trim()), 250); return () => clearTimeout(timer); }, [filters.query]);
  useEffect(() => { setRationale(""); setDecisionError(""); }, [route.project, route.doc]);
  useEffect(() => { setCreating(false); returnDocumentId.current = null; }, [route.project]);
  useEffect(() => {
    if (!active) return;
    const onHash = () => {
      const hash = effectiveHash();
      if (!isKnowledgeHash(hash)) return;
      setRoute(knowledgeRoute(hash)); setFilters(knowledgeFilters(hash));
    };
    onHash();
    return subscribeNavigation(onHash);
  }, [active]);
  useEffect(() => {
    if (!active) return;
    const controller = new AbortController();
    void request<{ id: string; name: string; archived?: boolean }[]>(`/api/v1/projects${orgId ? `?orgId=${encodeURIComponent(orgId)}` : ""}`, { signal: controller.signal })
      .then(items => { if (!controller.signal.aborted) { setProjects(items); setProjectError(""); } })
      .catch(failure => {
        if (controller.signal.aborted) return;
        const outcome = failedReadOutcome(failure, { shown: shownProjects.current.length > 0, started: false });
        if (outcome === "refused") { setProjects([]); client.clear(); setProjectError(userMessage(failure, "Projects are unavailable. Refresh the page.")); }
        else if (outcome === "in-place") setProjectError(userMessage(failure, "Projects are unavailable. Refresh the page."));
      });
    return () => controller.abort();
  }, [orgId, active, client]);
  // A link for another organization's project is the workspace's to open: it switches organization, which remounts this page.
  const isInOtherOrganization = (project: string | null) => { const organization = projectOrganization(apiSession()?.projects ?? [], project); return !!organization && organization !== orgId; };
  useEffect(() => {
    const hash = effectiveHash();
    if (!active || !isKnowledgeHash(hash) || knowledgeRoute(hash).project !== route.project || !projects.length) return;
    if (route.project && allowed) {
      if (lastRouteProject.current !== route.project) { lastRouteProject.current = route.project; selectProject(route.project); }
    } else if (selectedProject && !isInOtherOrganization(route.project)) {
      lastRouteProject.current = null; navigate(knowledgeUrl({ project: selectedProject, filters }));
    }
  }, [active, route.project, projects, selectedProject, selectProject, allowed, filters]);

  const scope = ["knowledge", apiSession()?.user.id, orgId, route.project] as const;
  const listKey = [...scope, "list", { ...filters, query: search }, display.sort];
  const list = useInfiniteQuery({ queryKey: listKey, enabled: active && allowed && !!route.project,
    staleTime: KNOWLEDGE_LIST_STALE_TIME_MS,
    initialPageParam: { offset: 0 } as PageCursor,
    queryFn: ({ signal, pageParam }) => request<KnowledgePageResult>(knowledgeListPath(route.project!, { ...filters, query: search }, pageParam, display.sort), { signal }),
    getNextPageParam: (page): PageCursor | undefined => page.nextOffset === null ? undefined : { offset: page.nextOffset, revision: page.revision },
  });
  // A document always opens on its current version; old versions are read in its version history.
  const documentOptions = (id: string) => ({
    queryKey: [...scope, "document", id, "current"],
    queryFn: ({ signal }: { signal: AbortSignal }) => request<DocumentView>(`/api/v1/projects/${route.project}/knowledge/documents/${id}`, { signal }),
    staleTime: KNOWLEDGE_DOCUMENT_STALE_TIME_MS,
  });
  // While it waits for a decision, the open document is read again, so a decision or revision by someone else shows.
  const document = useQuery({ ...documentOptions(route.doc || ""), enabled: active && allowed && !!route.doc,
    refetchInterval: query => awaitsDecision(query.state.data) ? DECISION_REFRESH_MS : false });
  const documentOutcome = document.error ? failedReadOutcome(document.error, { shown: !!document.data, started: false }) : "silent";
  const listOutcome = list.error ? failedReadOutcome(list.error, { shown: !!list.data, started: false }) : "silent";
  const documentFailed = documentOutcome === "refused" || documentOutcome === "in-place";
  const listFailed = listOutcome === "refused" || listOutcome === "in-place";
  const view = allowed && !documentFailed ? document.data : undefined;
  const results = allowed && !listFailed ? list.data?.pages.flatMap(page => page.documents ?? page.results ?? []) ?? [] : [];
  const types = list.data?.pages[0]?.types ?? [];
  // A new version of the open document (a decision or edit, read again in the background) also changes its list row.
  const shownVersion = useRef<{ id?: string; revision?: string }>({});
  useEffect(() => {
    const shown = view?.document;
    if (!shown) return;
    const before = shownVersion.current;
    shownVersion.current = { id: shown.id, revision: shown.revision };
    if (before.id === shown.id && before.revision !== shown.revision) void client.invalidateQueries({ queryKey: [...scope, "list"] });
  }, [view?.document.id, view?.document.revision]);
  const listError = projectError || (listFailed ? userMessage(list.error, "Knowledge is unavailable. Refresh the page.") : "");
  const docError = documentFailed ? userMessage(document.error, "The document is unavailable. Refresh the page.") : "";
  useEffect(() => {
    if (documentOutcome === "refused" || listOutcome === "refused") {
      // Discard inactive protected content too; an error must not reveal a stale cached document.
      client.removeQueries({ type: "inactive" });
    }
  }, [documentOutcome, listOutcome, list.error, document.error, client]);
  function changeFilters(next: KnowledgeFilters) {
    setFilters(next);
    // Read the route from the address: a document opened just before has not reached `route` until its navigation event.
    navigate(knowledgeUrl({ ...knowledgeRoute(effectiveHash()), filters: next }), { replace: true });
  }
  const show = (doc: string) => {
    if (!current.current.active || current.current.route !== route || !isKnowledgeHash(effectiveHash())) return false;
    setCreating(false); navigate(knowledgeUrl({ project: route.project, doc, filters }));
    return true;
  };
  const open = (doc: string) => {
    if (!show(doc)) return;
    // Opening is the person's read: a stale cached document shows at once while this refetch runs.
    const options = documentOptions(doc);
    void client.fetchQuery(options).catch(failure => {
      const outcome = failedReadOutcome(failure, { shown: client.getQueryData(options.queryKey) !== undefined, started: true });
      if (outcome === "toast") toast.error(userMessage(failure, "The document is unavailable. Refresh the page."), { id: "knowledge:document" });
    });
  };
  // Every refresh follows the person's own change: when it fails, the change stands and the screen may be out of date.
  const refresh = () => client.invalidateQueries({ queryKey: scope }, { throwOnError: true }).catch(failure => {
    const outcome = failedReadOutcome(failure, { shown: true, started: true });
    if (outcome === "toast") toast.warning("Changes saved, but the latest knowledge could not be loaded. Refresh to see it.", { id: "knowledge:reload", description: userMessage(failure, "Knowledge is unavailable. Refresh the page.") });
  });
  /** `file` decides a pending version of the open document instead of the document itself. */
  async function decide(action: "accept" | "reject" | "retire", file?: string, build?: BuildRequest) {
    if (!view || !route.project) return;
    if (!withinTextLimit(rationale)) { setDecisionError("Keep the reason to 4,000 bytes or fewer."); return; }
    setPending(true); setDecisionError("");
    try {
      const decided = await post<{ revision: string | null; action?: string; buildStatus?: string }>(`/api/v1/projects/${route.project}/knowledge/decisions`, { operationId: operationId(), fileId: file ?? view.document.id, revision: view.revision, action, rationale, build });
      setRationale("");
      const revision = decided.revision ?? view.revision;
      // The action is the decision the server just confirmed, so this status is the one it recorded.
      if (!file) client.setQueryData(documentOptions(view.document.id).queryKey, { ...view, revision, head: revision, document: { ...view.document, revision, ...decidedFacts(decided.action ?? action) } });
      // The refresh below rereads the document; a read of its own here would report the same failure beside the refresh warning.
      show(view.document.id);
      await refresh();
      return decided.buildStatus;
    } catch (failure) {
      if ((failure as { status?: number })?.status !== 409) { setDecisionError(userMessage(failure, "The decision was not recorded. Refresh the page.")); return; }
      // Someone else decided or changed it first: show the latest. The page says what changed, and the reason stays.
      await client.refetchQueries({ queryKey: documentOptions(view.document.id).queryKey, exact: true }, { throwOnError: true })
        .catch(() => setDecisionError("The decision was not recorded. Refresh the page."));
    }
    finally { setPending(false); }
  }
  const close = () => { setCreating(false); navigate(knowledgeUrl({ project: route.project, filters })); };
  const shownIds = useMemo(() => listedDocuments(results, display.group === "Type").flatMap(group => group.items.map(item => item.id)), [results, display.group]);
  // j and k step through the shown rows; Esc closes the open document, also from its title or text. Typing in a field or an open menu keeps its keys.
  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      if (target?.closest("input, textarea, select, [role='dialog'], [role='menu'], [role='listbox']")) return;
      // The address is the truth: a key pressed right after a move may come before the page has caught up.
      const shown = knowledgeRoute(effectiveHash()).doc;
      if (event.key === "Escape" && shown && !creating) { event.preventDefault(); close(); return; }
      const step = event.key === "j" ? 1 : event.key === "k" ? -1 : 0;
      if (!step || creating || target?.closest("[contenteditable]")) return;
      const next = neighborDocument(shownIds, shown, step);
      if (next && next !== shown) { event.preventDefault(); open(next); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  // Coming back from a full-screen document puts focus on its row again, and from a new document on the Add button.
  useEffect(() => {
    if (!stacked || !active || route.doc || creating) return;
    const target = returnDocumentId.current ? `button[data-document-id="${CSS.escape(returnDocumentId.current)}"]` : returnToAdd.current ? "[data-new-action]" : null;
    returnToAdd.current = false;
    if (target) window.document.querySelector<HTMLButtonElement>(`.knowledge-page ${target}`)?.focus();
  }, [stacked, active, route.doc, creating]);
  const documentPanel = <>
      {creating && allowed && route.project ? <div className="min-h-0 flex-1 overflow-y-auto"><KnowledgeEditor key={route.project} projectId={route.project} onClose={close} onCreated={(id, show) => { void refresh(); if (show) open(id); }} /></div>
        : view && view.document.id === route.doc && route.project ? <KnowledgeDocument active={active} key={`${route.project}:${route.doc}`} version={route.version} pinned={route.pinned} projectId={route.project} view={view} onClose={close} closable={!stacked}
          orgId={orgId ?? ""} currentUserId={apiSession()?.user.id ?? ""} onShared={() => void client.invalidateQueries({ queryKey: documentOptions(view.document.id).queryKey })}
          onSaved={updated => { client.setQueryData(documentOptions(updated.document.id).queryKey, updated); void refresh(); }}
          rationale={rationale} setRationale={setRationale} decisionError={decisionError} pending={pending} open={open} decide={decide} />
        : route.doc ? <section className="knowledge-document flex h-full min-h-0 w-full flex-col">
          <DocumentPaneToolbar className="knowledge-document-toolbar" title={
            !docError && !projectError && allowed ? <div className="flex items-center gap-2" aria-hidden="true">
              <Skeleton className="h-6 w-20 rounded-full" />
              <Skeleton className="h-6 w-14 rounded-full" />
              <Skeleton className="h-6 w-16 rounded-full" />
            </div> : null
          } actions={!stacked && <Button variant="ghost" size="icon-sm" aria-label="Close knowledge" onClick={close}><X size={16} /></Button>} />
          <div className="knowledge-document-body relative -me-(--pane-content-inset) flex min-h-0 flex-1 flex-col overflow-y-auto overscroll-contain pe-(--pane-content-inset)" aria-busy={!docError && !projectError && allowed ? true : undefined}>
            {docError || projectError ? <p role="alert">{docError || projectError}</p>
              : !allowed ? <p role="alert">This project is unavailable. Select another project.</p>
              : <div className="flex flex-col gap-4 px-2 pt-2">
                  <StatusRegion className="sr-only">Loading…</StatusRegion>
                  <Skeleton className="h-7 w-2/3" />
                  <div className="flex items-center gap-2">
                    <Skeleton className="h-4 w-20" />
                    <Skeleton className="h-4 w-28" />
                  </div>
                  <div className="mt-2 flex flex-col gap-2.5">
                    <Skeleton className="h-4 w-full" />
                    <Skeleton className="h-4 w-11/12" />
                    <Skeleton className="h-4 w-4/5" />
                  </div>
                  <div className="mt-2 flex flex-col gap-2.5">
                    <Skeleton className="h-4 w-full" />
                    <Skeleton className="h-4 w-5/6" />
                  </div>
                </div>}
          </div>
        </section> : null}
  </>;
  // As tall as the page card, so a document scrolls inside it and its review footer stays in view, short or long.
  if (stacked && (creating || route.doc)) return <div className="knowledge-fullscreen flex h-[var(--page-content-height,100%)] flex-col" hidden={!active}>
    <div className="px-2 pt-2"><Button variant="ghost" size="sm" onClick={close}><ArrowLeft size={16} aria-hidden="true" />Back to knowledge</Button></div>
    <div className="flex min-h-0 flex-1 flex-col px-2">{documentPanel}</div>
  </div>;
  return <ReorderablePanels hidden={!active} scope={`knowledge:${orgId || "personal"}`} className="knowledge-panels h-full min-h-0">
    <Panel id="library" label="Knowledge" surface="page" fill contentWidth="wide" minWidth={320}>
      <ListPanel className="knowledge-page" title="Knowledge"
        actions={<PageAddAction label="Add knowledge" disabled={!allowed || archived} onClick={() => { returnDocumentId.current = null; returnToAdd.current = true; setCreating(true); navigate(knowledgeUrl({ project: route.project, filters })); }} />}
        search={<SearchInput label="Search knowledge" value={filters.query} onChange={query => changeFilters({ ...filters, query })} />}
        filters={[
          { ariaLabel: "Filter knowledge status", singularLabel: "Status", pluralLabel: "Statuses", values: filters.standings, onChange: standings => changeFilters({ ...filters, standings }), options: LIST_STANDINGS.map(([value, label]) => ({ value, label })) },
          { ariaLabel: "Filter knowledge type", singularLabel: "Type", pluralLabel: "Types", values: filters.types, onChange: types => changeFilters({ ...filters, types, includeSystem: filters.includeSystem || types.includes("term") }), options: [...new Set([...types, ...filters.types])].sort().map(value => ({ value, label: knowledgeTypeLabel(value) })) },
        ]}
        toolbarActions={<ListDisplay label="Group by" ariaLabel="Group knowledge" group={display.group} onGroup={value => setDisplay({ ...display, group: value === "Type" ? "Type" : "None" })} groups={KNOWLEDGE_GROUPS.map(value => ({ value, label: value }))} sections={[
          { label: "Sort by", ariaLabel: "Knowledge sort", value: display.sort, onChange: value => setDisplay({ ...display, sort: value === "title" ? "title" : "updated" }), options: [{ value: "updated", label: "Updated" }, { value: "title", label: "Title" }] },
          { label: "Excerpts", ariaLabel: "Show excerpts", value: display.excerpts ? "on" : "off", onChange: value => setDisplay({ ...display, excerpts: value === "on" }), options: [{ value: "on", label: "On" }, { value: "off", label: "Off" }] },
        ]} />}>
        {(filters.query || filters.standings.length > 0 || filters.types.length > 0) && <div className="knowledge-library-options -mt-1 mb-3 flex min-h-(--height-control) flex-wrap items-center justify-between gap-2">
          <Button variant="ghost" size="sm" onClick={() => changeFilters({ query: "", standings: [], types: [], includeSystem: false })}>Clear filters</Button>
        </div>}
        {listError && <p role="alert">{listError}</p>}
        {!listError && allowed && <>
          {list.isPending ? <LoadingPulse label="Loading knowledge…" /> : <>
            {!results.length ? <EmptyList className="knowledge-empty" message={filters.query || filters.standings.length || filters.types.length ? "No matching knowledge. Change or clear the filters." : "No knowledge here yet. Add a document to get started."} />
              : <KnowledgeList items={results} groupByType={display.group === "Type"} showExcerpts={display.excerpts} selectedId={route.doc} onOpen={open} onPrefetch={id => { if (active) void client.prefetchQuery(documentOptions(id)); }} />}
            {list.hasNextPage && <Button className="knowledge-load-more mx-auto my-5 flex" variant="outline" disabled={list.isFetchingNextPage} onClick={() => void list.fetchNextPage({ throwOnError: true }).catch(failure => {
              const outcome = failedReadOutcome(failure, { shown: true, started: true });
              if (outcome === "toast") toast.error(userMessage(failure, "Knowledge is unavailable. Refresh the page."), { id: "knowledge:load-more" });
            })}><BusyLabel busy={list.isFetchingNextPage} busyLabel="Loading…">Load more</BusyLabel></Button>}
          </>}
        </>}
      </ListPanel>
    </Panel>
    <Panel id="document" label={creating ? "New knowledge" : "Knowledge document"} hidden={stacked || (!creating && !route.doc)} minWidth={480}>
      {!stacked && documentPanel}
    </Panel>
  </ReorderablePanels>;
}

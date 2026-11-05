import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { request } from "./api";
import { useAuth } from "./auth/AuthBoundary";
import { ListPanel } from "./components/ListPanel";
import { SearchInput } from "./components/SearchInput";
import { EmptyList } from "./components/EmptyList";
import { Panel, ReorderablePanels, useStackedPanes } from "./components/ReorderablePanels";
import { useProjectSelection } from "./components/useProjectSelection";
import { Button } from "./components/ui/button";
import { SignalList } from "./SignalList";
import { SignalDetail } from "./SignalDetail";
import { signalsRoute, signalsHash, signalKey, signalLabel } from "./signals.mjs";
import type { SignalRecord, SignalView } from "./signals-types";
import { StatusRegion } from "./components/StatusRegion";
import "./signals.css";

export function SignalsPage({ orgId }: { orgId: string }) {
  const { session } = useAuth();
  const projects = session.projects.filter(project => project.orgId === orgId);
  const [project] = useProjectSelection(orgId, projects);
  const configured = !!projects.find(item => item.id === project)?.backendProjectId;
  const [route, setRoute] = useState(() => signalsRoute(window.location.hash));
  const view = route.view as SignalView;
  const [loaded, setLoaded] = useState<{ key: string; items: SignalRecord[] } | null>(null);
  const [error, setError] = useState("");
  const [query, setQuery] = useState("");
  const [environments, setEnvironments] = useState<string[]>([]);
  const [sources, setSources] = useState<string[]>([]);
  const [retry, setRetry] = useState(0);
  const stacked = useStackedPanes();
  const previousProject = useRef(project);
  const base = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(project)}/telemetry`;
  const key = `${base}?view=${view}`;
  const currentKey = useRef(key); currentKey.current = key;
  const data = configured && loaded?.key === key ? loaded.items : null;
  useEffect(() => {
    const onHash = () => setRoute(signalsRoute(window.location.hash));
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);
  useEffect(() => {
    if (project !== previousProject.current) {
      previousProject.current = project;
      window.location.hash = signalsHash(view);
    }
  }, [project, view]);
  useEffect(() => {
    setError("");
    if (!project || !configured) return;
    const controller = new AbortController();
    void request<{ items: SignalRecord[] }>(key, { signal: controller.signal })
      .then(result => { if (!controller.signal.aborted) setLoaded({ key, items: result.items }); })
      .catch(failure => { if (!controller.signal.aborted) setError(failure.message); });
    return () => controller.abort();
  }, [key, configured, project, retry]);
  async function refresh() {
    const result = await request<{ items: SignalRecord[] }>(key);
    if (currentKey.current === key) setLoaded({ key, items: result.items });
  }
  const selected = data?.find(item => signalKey(item) === route.signal);
  const search = query.trim().toLocaleLowerCase();
  const visible = (data || []).filter(item => (!environments.length || environments.includes(item.environment || ""))
    && (!sources.length || sources.includes(item.scope || ""))
    && (!search || [item.model, item.provider, item.service, item.summary, item.kind, item.environment, item.status, item.outcome].filter(Boolean).join(" ").toLocaleLowerCase().includes(search)));
  const environmentOptions = [...new Set([...environments, ...(data || []).map(item => item.environment).filter((value): value is string => !!value)])];
  const loading = !!project && configured && !data && !error;
  const empty = !project ? "Select a project to view Signals." : !configured ? "Telemetry isn’t configured for this project." : data && !visible.length ? search || environments.length || sources.length ? "No matching signals." : `No ${view} yet.` : "";
  const navigate = (nextView: SignalView, signal = "") => { window.location.hash = signalsHash(nextView, signal); };
  const close = () => navigate(view);
  return <ReorderablePanels scope={`signals:${orgId}`} className="signals-panels">
    <Panel id="list" label="Signals" surface="plain" hidden={stacked && !!route.signal} minWidth={320}>
      <ListPanel title="Signals" className="signals-list" search={<SearchInput label="Search signals" value={query} onChange={setQuery} />}
        filters={[
          { ariaLabel: "Signals view", singularLabel: "View", pluralLabel: "Views", multiple: false, values: [view], onChange: values => { if (values[0]) navigate(values[0] as SignalView); }, options: ["issues", "incidents", "inference"].map(value => ({ value, label: signalLabel(value) })) },
          { ariaLabel: "Environment", singularLabel: "Environment", pluralLabel: "Environments", values: environments, onChange: setEnvironments, options: environmentOptions.map(value => ({ value, label: value })) },
          { ariaLabel: "Telemetry source", singularLabel: "Source", pluralLabel: "Sources", values: sources, onChange: setSources, options: ["system", "delivery", "product"].map(value => ({ value, label: signalLabel(value) })) },
        ]}>
        <div className="signals-results" aria-busy={loading}>
          {error && <div className="signals-feedback" role="alert"><p>{error}</p><Button variant="outline" onClick={() => setRetry(value => value + 1)}>Retry</Button></div>}
          {loading && <div className="signals-feedback" role="status">Loading…</div>}
          {empty && <EmptyList message={empty} action={data?.length && (search || environments.length || sources.length) ? { label: "Clear filters", onClick: () => { setQuery(""); setEnvironments([]); setSources([]); } } : undefined} />}
          {visible.length > 0 && <SignalList items={visible} view={view} selected={route.signal} onOpen={id => navigate(view, id)} />}
        </div>
      </ListPanel>
    </Panel>
    <Panel id="detail" label="Signal details" hidden={!route.signal} minWidth={320}>
      {selected ? <SignalDetail key={`${base}:${view}:${route.signal}`} item={selected} view={view} base={base} onClose={close} onInference={id => navigate("inference", id)} onChanged={refresh} /> : <>
        <div className="docked-page-heading"><div /><Button variant="ghost" size="icon-sm" aria-label="Close signal" onClick={close}><X size={16} /></Button></div>
        <StatusRegion className={loading ? "signals-feedback" : "sr-only"}>{loading && "Loading…"}</StatusRegion>
        {!loading && <div className="signals-feedback" role="alert">This signal is unavailable for this project.</div>}
      </>}
    </Panel>
  </ReorderablePanels>;
}

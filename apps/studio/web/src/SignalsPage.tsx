import { useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { ListFilter, X } from "lucide-react";
import { useAuth } from "./auth/AuthBoundary";
import { ListPanel } from "./components/ListPanel";
import { EmptyList } from "./components/EmptyList";
import { PageAddAction } from "./components/PageAddAction";
import { ListToolbar } from "./components/ListToolbar";
import { ListDisplay } from "./components/ListDisplay";
import { PillPicker } from "./components/PillPicker";
import { SearchInput } from "./components/SearchInput";
import { Panel, ReorderablePanels, useStackedPanes } from "./components/ReorderablePanels";
import { useProjectSelection } from "./components/useProjectSelection";
import { Button } from "./components/ui/button";
import { Field, FieldLabel } from "./components/ui/field";
import { Input } from "./components/ui/input";
import { Alerts } from "./Alerts";
import { loadAlerts, type AlertInput, type AlertSettings } from "./alert-settings";
import { SignalErrors, SignalErrorDetail, type SignalError } from "./SignalErrors";
import { SignalList } from "./SignalList";
import { SignalDetail } from "./SignalDetail";
import { SignalMetrics, SignalMetricDetail } from "./SignalMetrics";
import { SignalTraceDetail, SignalTraces } from "./SignalTraces";
import { SignalSuggestions, signalMutation } from "./SignalSuggestions";
import { SignalMore, SignalResults } from "./SignalResults";
import { SignalActivity, SignalScope, useSignalPages, useSignalRead, useSignalSearch } from "./signals-requests";
import { metricKey, metricSelection, signalKey, signalLabel, signalQuery, isSignalsHash, signalsRoute, signalWindow, sourceChoices, traceSpanKey, traceWindow } from "./signals.mjs";
import { effectiveHash, hashUrl, navigate as navigateUrl, signalsUrl, subscribeNavigation } from "./navigation.mjs";
import type { LegacySignalView, MetricDescriptor, SignalInvestigation, SignalIssue, SignalRecord, SignalSources, SignalSuggestion, SignalTab, SignalView, SignalWindow, TraceSummary } from "./signals-types";
import "./signals.css";
import "./uncertain-line.css";
import { runAction } from "./run-action";
import { settingsQueryKey } from "./workspace-query-keys.mjs";

type Route = ReturnType<typeof signalsRoute> & Partial<Record<"project" | "start" | "end" | "scope" | "environment" | "span" | "service" | "aggregation" | "attribute" | "attribute_value" | "group_by", string>>;
const tabs: { value: SignalTab; label: string }[] = [
  { value: "traces", label: "Traces" }, { value: "metrics", label: "Metrics" }, { value: "errors", label: "Errors" }, { value: "incidents", label: "Incidents" }, { value: "alerts", label: "Alerts" },
];
const ranges = [
  { value: "0.25", label: "Last 15 minutes" }, { value: "1", label: "Last hour" }, { value: "6", label: "Last 6 hours" },
  { value: "24", label: "Last 24 hours" }, { value: "168", label: "Last 7 days" }, { value: "720", label: "Last 30 days" },
];
const durationOptions = [
  { value: "", label: "Any" }, { value: "10", label: "10 ms+" }, { value: "100", label: "100 ms+" },
  { value: "1000", label: "1 s+" }, { value: "10000", label: "10 s+" },
];
const statusOptions = {
  traces: [{ value: "", label: "All" }, { value: "error", label: "Error" }, { value: "ok", label: "OK" }, { value: "unset", label: "No status" }],
  incidents: [{ value: "", label: "All" }, { value: "open", label: "Open" }, { value: "recovered", label: "Recovered" }, { value: "closed", label: "Closed" }],
};
const tabOf = (view: string): SignalTab => view === "issues" ? "incidents" : view === "inference" ? "traces" : view as SignalTab;

export function SignalsPage({ orgId, active = true }: { orgId: string; active?: boolean }) {
  const { session } = useAuth();
  const projects = useMemo(() => session.projects.filter(project => project.orgId === orgId && !project.archived), [orgId, session.projects]);
  const [project, setProject] = useProjectSelection(orgId, projects);
  const [route, setRoute] = useState<Route>(() => signalsRoute(effectiveHash()));
  const previousProject = useRef(project);
  const activeProject = route.project || project;
  const config = projects.find(item => item.id === activeProject);

  useEffect(() => {
    if (!active) return;
    const onHash = () => { const hash = effectiveHash(); if (isSignalsHash(hash)) setRoute(signalsRoute(hash)); };
    onHash();
    return subscribeNavigation(onHash);
  }, [active]);
  useEffect(() => {
    const hash = effectiveHash();
    if (!active || !isSignalsHash(hash) || signalsRoute(hash).project !== route.project) return;
    if (route.project && config) setProject(route.project);
  }, [active, route.project, config, setProject]);
  useEffect(() => {
    if (!active || !isSignalsHash(effectiveHash())) return;
    if (project === previousProject.current) return;
    previousProject.current = project;
    if (project !== route.project) navigateUrl(signalsUrl(tabOf(route.view), "", { project }));
  }, [active, project, route.project, route.view]);

  const signalScope = useMemo(
    () => ({ orgId, projectId: activeProject, userId: session.user.id }),
    [orgId, activeProject, session.user.id],
  );
  return <SignalScope.Provider value={signalScope}><SignalActivity.Provider value={active}><ProjectSignals active={active} key={activeProject} orgId={orgId}
    project={activeProject} route={route} configured={!!config?.telemetryConfigured}
    maintenance={!!config?.maintenanceFeedback} accessible={!!config} /></SignalActivity.Provider></SignalScope.Provider>;
}

function ProjectSignals({ orgId, project, route, configured, maintenance, accessible, active }: {
  orgId: string;
  project: string;
  route: Route;
  configured: boolean;
  maintenance: boolean;
  accessible: boolean;
  active: boolean;
}) {
  const current = useRef({ active, route });
  current.current = { active, route };
  useEffect(() => {
    current.current = { ...current.current, active };
    return () => { current.current = { ...current.current, active: false }; };
  }, [active]);
  const view = tabOf(route.view);
  const stacked = useStackedPanes();
  const [range, setRange] = useState("1");
  const [detailTimes, setDetailTimes] = useState(() => signalWindow(1));
  const [scope, setScope] = useState("");
  const [environment, setEnvironment] = useState("");
  const [service, setService] = useState("");
  const [duration, setDuration] = useState("");
  const [statuses, setStatuses] = useState({ traces: "", incidents: "" });
  const [queries, setQueries] = useState({ traces: "", metrics: "", incidents: "", errors: "" });
  const [suggestions, setSuggestions] = useState(false);
  const [queued, setQueued] = useState<SignalSuggestion>();
  const [alertDraft, setAlertDraft] = useState<AlertInput>();
  const [alertActionTarget, setAlertActionTarget] = useState<HTMLDivElement | null>(null);
  const [busy, setBusy] = useState(false);
  // An investigation request whose outcome is not known: said in the detail panel until the next request or another signal.
  const [investigationUncertain, setInvestigationUncertain] = useState("");
  const suggesting = useRef(false);
  const suggestButton = useRef<HTMLButtonElement>(null);
  const filtersButton = useRef<HTMLButtonElement>(null);
  const focusSuggestions = useRef(false);
  const continuedError = useRef<{ id: string; button: HTMLElement } | null>(null);
  const base = `/api/v1/organizations/${encodeURIComponent(orgId)}/projects/${encodeURIComponent(project)}/telemetry`;
  const canOpenSuggestions = configured || maintenance;
  const sourceList = useSignalRead<SignalSources>(configured ? `${base}/sources` : null);
  // The alert settings list only projects this member can add alerts to, and which records those alerts count.
  const { userId } = useContext(SignalScope);
  const alertSettings = useQuery<AlertSettings | null>({
    queryKey: settingsQueryKey("", "", userId, "alerts"),
    queryFn: ({ signal }) => loadAlerts(signal),
    staleTime: 30_000,
    retry: false,
    enabled: configured && active && !!route.signal && (route.view === "traces" || route.view === "errors"),
  });
  const alertProject = alertSettings.data?.projects?.find(entry => entry.id === project);
  const alertScope = alertProject && (alertProject.platform ? "system" : "product");
  const rawQuery = view === "alerts" ? "" : queries[view];
  const query = useSignalSearch(rawQuery);
  const serviceQuery = useSignalSearch(service);
  const filtering = rawQuery !== query || service !== serviceQuery;
  const hours = Number(range);
  const selectedWindow: SignalWindow = { ...detailTimes, scope, environment };
  const listQuery = { scope, environment, service: serviceQuery.trim(), q: query.trim() };
  const hasRows = (items: unknown[]) => items.length > 0;
  const traces = useSignalPages<TraceSummary>(configured && view === "traces" && !filtering
    ? signalQuery(`${base}/traces`, { ...listQuery, status: statuses.traces, min_duration_ms: duration }) : null, "items", hours, hasRows);
  const metrics = useSignalPages<MetricDescriptor>(configured && view === "metrics" && !filtering
    ? signalQuery(`${base}/metrics`, listQuery) : null, "items", hours, hasRows);
  const errorSearch = query.trim().toLocaleLowerCase();
  const matchesError = (item: SignalError) => !errorSearch || [item.message, item.component, item.error_code, item.operation]
    .join(" ").toLocaleLowerCase().includes(errorSearch);

  const errorId = view === "errors" && !suggestions ? route.signal : "";
  const isSelectedError = (item: SignalError) => item.event_id === errorId;
  const resolvingErrorIn = (items: SignalError[]) => !!errorId && !items.some(isSelectedError);
  const errorUrl = configured && view === "errors" && !filtering
    ? signalQuery(`${base}/errors`, { scope, environment, service: serviceQuery.trim() }) : null;
  const errors = useSignalPages<SignalError>(
    errorUrl, "items", hours,
    items => !resolvingErrorIn(items) && items.some(matchesError), resolvingErrorIn,
  );
  const visibleErrors = errors.items.filter(matchesError);
  const incidents = useSignalRead<{ items: SignalRecord[] }>(configured && view === "incidents" ? `${base}?view=incidents` : null, 10000);
  const incidentItems = incidents.data?.items ?? [];
  const incidentSearch = rawQuery.trim().toLocaleLowerCase();
  const visibleIncidents = incidentItems.filter(item => (!environment || item.environment === environment)
    && (!scope || item.scope === scope) && (!statuses.incidents || item.status === statuses.incidents)
    && (!service.trim() || item.service?.toLocaleLowerCase().includes(service.trim().toLocaleLowerCase()))
    && (!incidentSearch || [item.summary, item.kind, item.service, item.model, item.provider, item.environment, item.status]
      .filter(Boolean).join(" ").toLocaleLowerCase().includes(incidentSearch)));
  const traceItems = traces.items;
  const sourceOptions = sourceChoices(sourceList.data);
  const environmentOptions = [...new Set([
    ...(sourceList.data?.items ?? []).filter(item => !scope || item.scope === scope).map(item => item.environment),
    ...incidentItems.map(item => item.environment ?? ""), ...traceItems.map(item => item.environment), ...errors.items.map(item => item.environment), environment,
  ])].filter(Boolean).sort();

  useEffect(() => {
    setSuggestions(false);
    setInvestigationUncertain("");
    continuedError.current = null;
  }, [route.view, route.signal]);

  const navigate = (nextView: SignalView, signal = "", context = {}) => {
    if (!current.current.active || !isSignalsHash(effectiveHash())) return;
    setSuggestions(false);
    if (nextView !== "alerts") setAlertDraft(undefined);
    navigateUrl(signalsUrl(nextView, signal, { ...context, project }));
  };
  const close = () => navigate(view);

  function openSuggestions() {
    if (!current.current.active || !isSignalsHash(effectiveHash())) return;
    focusSuggestions.current = true;
    setSuggestions(true);
  }

  function closeSuggestions() {
    setSuggestions(false);
    requestAnimationFrame(() => { if (current.current.active) suggestButton.current?.focus({ preventScroll: true }); });
  }

  async function investigate(input: SignalInvestigation) {
    if (suggesting.current) return;
    suggesting.current = true;
    setBusy(true);
    setInvestigationUncertain("");
    try {
      let suggestion: SignalSuggestion | undefined;
      if (await runAction(async () => { suggestion = await signalMutation<SignalSuggestion>(`${base}/investigate`, input); },
        { toastId: "signals:investigate", onUncertain: setInvestigationUncertain }) !== "ok") return;
      setQueued(suggestion);
      if (current.current.route === route) openSuggestions();
    } finally {
      suggesting.current = false;
      setBusy(false);
    }
  }

  function openHistoricalTrace(key: string, record?: SignalRecord) {
    const [traceId, span] = key.split(":");
    const times = record?.timestamp
      ? traceWindow(record.timestamp, signalWindow(720))
      : signalWindow(720);
    navigate("traces", traceId, { ...times, scope: record?.scope, environment: record?.environment, span });
  }

  const traceDetails = route.signal && route.view === "traces";
  const metric = route.view === "metrics" && route.signal
    ? metrics.items.find(item => metricKey(item) === route.signal) ?? metricSelection(route.signal) as MetricDescriptor | null
    : null;
  const windowForDetail: SignalWindow = route.start && route.end
    ? { start: route.start, end: route.end, scope: route.scope, environment: route.environment } : selectedWindow;
  const selectedError = errorId ? errors.items.find(isSelectedError) : undefined;
  const resolvingError = !!errorId && !selectedError;
  const continuingError = continuedError.current?.id === errorId;
  const showErrorPager = !filtering && !errors.error && (!errors.checkingMore || continuingError);

  function focusAfterContinuation(element: HTMLElement | null) {
    const pending = continuedError.current;
    if (!element || !pending || pending.id !== errorId) return;
    continuedError.current = null;
    if (document.activeElement === pending.button || document.activeElement === document.body) {
      element.focus({ preventScroll: true });
    }
  }

  function continueError() {
    const button = document.activeElement;
    if (button instanceof HTMLElement && button.closest(".signal-more")) {
      continuedError.current = { id: errorId, button };
    }
    return errors.next();
  }
  const selectedIncident = route.view === "incidents" ? incidentItems.find(item => signalKey(item) === route.signal) : undefined;
  const detailKey = [route.view, route.signal, windowForDetail.start, windowForDetail.end, windowForDetail.scope, windowForDetail.environment].join(":");
  const record = route.signal && (route.view === "issues" || route.view === "incidents" || route.view === "inference");
  const unconfigured = !project ? "Select a project to view Signals."
    : !accessible ? "This project is unavailable." : !configured ? "Telemetry isn’t configured for this project." : "";
  const list = view === "traces" ? traces : view === "metrics" ? metrics : view === "errors" ? errors : incidents;
  const filters = [
    { label: "Source", ariaLabel: "Telemetry source", value: scope, options: [{ value: "", label: "All" }, ...sourceOptions.map(value => ({ value, label: signalLabel(value) }))], onChange: setScope, picker: true },
    { label: "Environment", ariaLabel: "Environment", value: environment, options: [{ value: "", label: "All" }, ...environmentOptions.map(value => ({ value, label: value }))], onChange: setEnvironment, picker: true },
    ...((view === "traces" || view === "incidents") ? [{
      label: "Status", ariaLabel: "Status", value: statuses[view], options: statusOptions[view],
      onChange: (value: string) => setStatuses(previous => ({ ...previous, [view]: value })),
    }] : []),
    ...(view === "traces" ? [{ label: "Duration", ariaLabel: "Minimum duration", value: duration, options: durationOptions, onChange: setDuration }] : []),
  ];
  // Incidents are filtered here as the service is typed; the other lists ask once typing stops.
  const appliedService = (view === "incidents" ? service : serviceQuery).trim();
  const byChoice = filters.some(filter => filter.value);
  const bySearch = !!rawQuery.trim();
  const nothing = (rows: string) => !appliedService && !byChoice && !bySearch ? `No ${rows}${view === "incidents" ? "" : " in this time range"}.`
    : `No matching ${rows}.${appliedService && !byChoice && !bySearch && view !== "incidents" ? " Service matches full names only." : ""}`;
  const empty = unconfigured || (view === "traces" && traces.data && !traceItems.length ? nothing("traces")
    : view === "metrics" && metrics.data && !metrics.items.length ? nothing("metrics")
      : view === "incidents" && incidents.data && !visibleIncidents.length ? nothing("incidents")
        : view === "errors" && errors.data && !visibleErrors.length ? <>{nothing("errors")} For app failures, check <a href={signalsUrl("traces", "", { project })}>Traces</a> or <a href={signalsUrl("incidents", "", { project })}>Incidents</a>.</> : undefined);
  const moreWithoutRows = (view === "traces" && traces.hasMore && !traceItems.length)
    || (view === "metrics" && metrics.hasMore && !metrics.items.length)
    || (view === "errors" && errors.hasMore && !visibleErrors.length);
  const paged = view === "traces" ? traces : view === "metrics" ? metrics : view === "errors" ? errors : null;
  const checkingMore = !!paged?.checkingMore;
  // A set filter joins the row as its own picker; clearing it there removes the picker, so focus moves to Filters.
  const setFilters = [...filters, { label: "Service", ariaLabel: "Service", value: appliedService, onChange: setService,
    options: [{ value: "", label: "Any" }, { value: appliedService, label: appliedService }] }]
    .filter(filter => filter.value).map(filter => ({ ...filter, variant: "filter" as const, onChange: (value: string) => {
      filter.onChange(value);
      if (!value) requestAnimationFrame(() => filtersButton.current?.focus({ preventScroll: true }));
    } }));
  const fixedWindow = !!(route.start && route.end);

  return <ReorderablePanels hidden={!active} scope={`signals:${orgId}`} className="signals-panels">
    <Panel id="list" label="Signals" surface="page" fill contentWidth="wide" hidden={stacked && (suggestions || !!route.signal)} minWidth={320}>
      <ListPanel title="Signals" className="signals-list"
        actions={view === "alerts" ? accessible && project ? <div ref={setAlertActionTarget} /> : <PageAddAction label="Add alert" disabled onClick={() => {}} />
          : canOpenSuggestions && <Button ref={suggestButton} variant="outline" size="sm" aria-expanded={suggestions} onClick={suggestions ? closeSuggestions : openSuggestions}>Suggested Threads</Button>}
        views={{ ariaLabel: "Signals views", value: view, items: tabs, onChange: nextView => navigate(nextView),
          toolbar: configured && view !== "alerts" && <ListToolbar
              search={<SearchInput label={`Search ${view}`}
                value={rawQuery} onChange={value => setQueries(previous => ({ ...previous, [view]: value }))} inputProps={{ maxLength: 256 }} />}
              leading={<>
                {view !== "incidents" && <PillPicker ariaLabel="Time range" value={range} options={ranges} onChange={value => {
                  setRange(value); setDetailTimes(signalWindow(Number(value)));
                }} />}
                <ListDisplay title="Filters" icon={ListFilter} align="start" triggerRef={filtersButton} sections={filters}>
                <Field><FieldLabel htmlFor="signal-service">Service</FieldLabel>
                  <Input id="signal-service" value={service} placeholder={view === "incidents" ? undefined : "Full service name"} maxLength={128} onChange={event => setService(event.target.value)} /></Field>
              </ListDisplay></>}
              pickers={setFilters}
            />,
        }}>
          {view === "alerts" ? accessible && project ? <Alerts projectId={project} initial={alertDraft}
            onCreated={() => setAlertDraft(undefined)} onOpenAgents={() => { navigateUrl(hashUrl("settings/agents")); }}
            showDestinations={false} showHeading={false} actionTarget={alertActionTarget} /> : <EmptyList message={unconfigured} /> : <SignalResults {...list} loading={list.loading || checkingMore} empty={moreWithoutRows ? undefined : empty}>
            {view === "traces" && traceItems.length > 0 && <SignalTraces items={traceItems} selected={route.signal} onOpen={trace =>
              navigate("traces", trace.trace_id, { ...traceWindow(trace.timestamp, signalWindow(hours)), scope: trace.scope, environment: trace.environment, span: traceSpanKey(trace) })} />}
            {view === "metrics" && metrics.items.length > 0 && <SignalMetrics items={metrics.items} selected={route.signal} onOpen={item => navigate("metrics", metricKey(item))} />}
            {view === "errors" && visibleErrors.length > 0 && <SignalErrors items={visibleErrors} selected={route.signal} onOpen={item => navigate("errors", item.event_id)} />}
            {view === "incidents" && visibleIncidents.length > 0 && <SignalList items={visibleIncidents} view="incidents" selected={route.signal} onOpen={id => navigate("incidents", id)} />}
            {view === "traces" && !checkingMore && <SignalMore {...traces} />}
            {view === "metrics" && !checkingMore && <SignalMore {...metrics} />}
            {view === "errors" && !resolvingError && !checkingMore && <SignalMore {...errors} />}
          </SignalResults>}
      </ListPanel>
    </Panel>
    <Panel id="detail" label="Signal details" hidden={!suggestions && !route.signal} minWidth={320}>
      {busy && <p className="signal-evidence" role="status">Requesting investigation…</p>}
      {investigationUncertain && <p className="uncertain-line" role="alert">{investigationUncertain}</p>}
      {suggestions ? <SignalSuggestions base={base} project={project} queued={queued}
        configured={configured} maintenance={maintenance} onClose={closeSuggestions}
        onFocus={active && focusSuggestions.current ? () => { focusSuggestions.current = false; } : undefined} />
        : configured && traceDetails ? <SignalTraceDetail key={detailKey} base={base} traceId={route.signal} window={windowForDetail} selected={route.span}
          onSelect={span => { navigateUrl(signalsUrl("traces", route.signal, { ...windowForDetail, project, span: traceSpanKey(span) })); }}
          onClose={close} onInvestigate={input => void investigate(input)} alertScope={alertScope} onCreateAlert={span => {
            const status = Number(span.attributes?.["http.response.status_code"] ?? span.attributes?.["http.status_code"]);
            setAlertDraft({ name: `HTTP ${status} on ${span.service}`, projectId: project, environment: span.environment,
              service: span.service, kind: "http_status_count", statusCode: status, threshold: 0, windowSeconds: 60,
              durationSeconds: 0, enabled: true });
            navigate("alerts");
          }} />
          : configured && selectedError ? <SignalErrorDetail item={selectedError} project={project} onClose={close} detailRef={focusAfterContinuation}
            alertScope={alertScope} onCreateAlert={input => { setAlertDraft(input); navigate("alerts"); }} />
          : configured && resolvingError ? <UnavailableDetail close={close}
            loading={errors.loading || (errors.checkingMore && !continuingError) || filtering}
            message={errors.error} retry={errors.refresh}
            empty={errors.data && !errors.hasMore ? "Error not in these results." : undefined}
            showList={stacked} closeRef={!errors.hasMore && !errors.loading ? focusAfterContinuation : undefined}>
            {showErrorPager &&
              <SignalMore {...errors} loadingMore={errors.loadingMore || errors.checkingMore}
                next={continueError} inlineError />}
          </UnavailableDetail>
          : configured && metric ? <SignalMetricDetail key={detailKey} base={base} metric={metric} window={windowForDetail} hours={fixedWindow ? undefined : hours}
            service={route.service ?? serviceQuery.trim()} initialFilters={route} onClose={close} onInvestigate={input => void investigate(input)} />
            : configured && record ? <RecordDetail key={`${route.view}:${route.signal}`} base={base} project={project} route={route} item={selectedIncident} close={close}
              onChanged={async after => incidents.refreshAfter(after)} onInvestigate={input => void investigate(input)} onTrace={openHistoricalTrace} onIncident={id => navigate("incidents", id)} />
              : route.signal && <UnavailableDetail message={unconfigured || "This signal is unavailable for this project."} close={close} />}
    </Panel>
  </ReorderablePanels>;
}

function UnavailableDetail({ message, close, loading = false, retry = () => {}, empty, showList, children, closeRef }: {
  message?: string; close: () => void; loading?: boolean; retry?: () => void; empty?: string; showList?: boolean; children?: ReactNode; closeRef?: (element: HTMLButtonElement | null) => void;
}) {
  return <>
    <div className="docked-page-heading"><div /><Button variant="ghost" size="icon-sm" aria-label="Close signal" onClick={close} ref={closeRef}><X size={16} /></Button></div>
    <SignalResults loading={loading} error={message ?? ""} refresh={retry} empty={empty}
      emptyAction={showList ? { label: "Show list", onClick: close } : undefined}>{children}</SignalResults>
  </>;
}

function RecordDetail({ base, project, route, item, close, onChanged, onTrace, onIncident, onInvestigate }: {
  base: string; project: string; route: Route; item?: SignalRecord; close: () => void; onChanged: (after: string) => Promise<void>;
  onTrace: (key: string, record?: SignalRecord) => void; onIncident: (id: string) => void;
  onInvestigate: (input: SignalInvestigation) => void;
}) {
  const encodedId = encodeURIComponent(route.signal);
  const [fallbackWindow] = useState(() => signalWindow(720));
  const issue = useSignalRead<SignalIssue>(route.view === "issues" ? `${base}/issues/${encodedId}` : null);
  const incident = useSignalRead<SignalRecord>(route.view === "incidents" && !item ? `${base}/incidents/${encodedId}` : null, 10000);
  const inference = useSignalRead<{ items: SignalRecord[] }>(route.view === "inference" ? `${base}?view=inference` : null);
  const record = item ?? incident.data ?? issue.data?.issue ?? inference.data?.items.find(row => signalKey(row) === route.signal);
  const status = route.view === "issues" ? issue : route.view === "incidents" ? incident : inference;
  if (!record && route.view === "inference" && !inference.loading && /^[a-f0-9]{32}(?::[a-f0-9]{16})?$/i.test(route.signal)) {
    const [traceId, span] = route.signal.split(":");
    return <SignalTraceDetail base={base} traceId={traceId} window={fallbackWindow} selected={span} onClose={close}
      onSelect={selected => onTrace(`${traceId}:${selected.span_id}`, selected)}
      onInvestigate={onInvestigate} />;
  }
  return record
    ? <SignalDetail item={record} view={route.view as LegacySignalView} base={base} project={project} initialDetail={issue.data}
      onClose={close} onInference={onTrace} onIncident={onIncident} onChanged={async after => { incident.refreshAfter(after); await onChanged(after); }} />
    : <UnavailableDetail close={close} loading={status.loading} message={status.error || (status.loading ? undefined : "This signal is unavailable for this project.")} retry={status.refresh} />;
}

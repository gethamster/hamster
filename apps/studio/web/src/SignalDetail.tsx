import { useRef, useState, type ReactNode } from "react";
import { Activity, ArrowUpRight, CircleAlert, Copy, GitPullRequest, History, SearchCheck } from "lucide-react";
import { useAuth } from "./auth/AuthBoundary";
import { apiSession, canOpenProjectSource, post } from "./api";
import { TimelineRun, TimelineRow } from "./components/TimelineRail";
import { formatHistoryDate } from "./history-timeline.mjs";
import { DocumentToolbar } from "./components/DocumentToolbar";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { toast } from "./components/ui/sonner";
import { Button, buttonVariants } from "./components/ui/button";
import { Input } from "./components/ui/input";
import { IncidentErrorMute } from "./ErrorMutes";
import { SignalStatus, SignalTime } from "./SignalList";
import { useSignalRead } from "./signals-requests";
import { errorRowKey, evidenceTitle, inferenceReference, metricKey, productFailure, signalDuration, signalKey, signalLabel, signalsHash, thresholdComparison } from "./signals.mjs";
import type { IncidentWork, LegacySignalView, MetricEvidence, ProductEvidence, SignalIssue, SignalRecord } from "./signals-types";
import { userMessage } from "./api-errors.mjs";
import { threadUrl } from "./navigation.mjs";

type Section = "overview" | "activity" | "investigations" | "fixes";
const timings = [
  ["admission_ms", "Admission"], ["credentials_ms", "Credentials"],
  ["upstream_headers_ms", "Upstream headers"], ["first_byte_ms", "First byte"],
  ["max_chunk_gap_ms", "Longest stream gap"], ["downstream_wait_ms", "Downstream wait"],
] as const;

export function SignalDetail({ item, view, base, project, initialDetail, onClose, onInference, onIncident, onChanged }: {
  item: SignalRecord; view: LegacySignalView; base: string; project: string; initialDetail?: SignalIssue | null; onClose: () => void;
  onInference: (key: string, record?: SignalRecord) => void; onIncident: (id: string) => void; onChanged: (after: string) => Promise<void>;
}) {
  const { session } = useAuth();
  const [section, setSection] = useState<Section>("overview");
  const [error, setError] = useState("");
  const [closing, setClosing] = useState(false);
  const [closed, setClosed] = useState(false);
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const operation = useRef("");
  const inference = view === "inference";
  const incident = view === "incidents";
  const issueId = item.issue_id || item.id;
  const title = inference ? item.model || "Inference" : item.summary || evidenceTitle(item) || signalLabel(item.kind) || (incident ? "Incident" : "Issue");
  const issue = useSignalRead<SignalIssue>(!inference && issueId && !initialDetail ? `${base}/issues/${encodeURIComponent(issueId)}` : null);
  const work = useSignalRead<IncidentWork>(incident && item.id ? `${base}/incidents/${encodeURIComponent(item.id)}/work` : null, 10000);
  const detail = initialDetail ?? issue.data;
  // A failed reload after a close leaves the old record; the close still took effect.
  const status = closed ? "closed" : item.status;
  const canClose = incident && status === "open" && session.projects.some(entry => entry.id === project && entry.canManageAccess);

  async function copyId() {
    try { await navigator.clipboard.writeText(item.trace_id || item.id || ""); toast.success("ID copied.", { id: "signals:copy-id" }); }
    catch { toast.error("The ID could not be copied.", { id: "signals:copy-id" }); }
  }

  async function closeIncident() {
    if (!canClose || busy || !item.id) return;
    setBusy(true);
    setError("");
    operation.current ||= crypto.randomUUID();
    try {
      await post(`${base}/incidents/${encodeURIComponent(item.id)}/close`, { operationId: operation.current, reason });
      setClosed(true);
      setClosing(false);
      const after = "Incident closed, but the latest incident could not be loaded. Refresh to see it.";
      await onChanged(after);
      issue.refreshAfter(after);
      work.refreshAfter(after);
    } catch (cause) {
      setError(userMessage(cause));
    } finally {
      setBusy(false);
    }
  }

  const observations = [...(detail?.occurrences || [])]
    .filter(observation => !incident || ((!item.opened_at || Date.parse(observation.observed_at) >= Date.parse(item.opened_at))
      && (!(item.closed_at || item.recovered_at) || Date.parse(observation.observed_at) <= Date.parse(item.closed_at ?? item.recovered_at!))))
    .sort((left, right) => Date.parse(right.observed_at) - Date.parse(left.observed_at));
  const lastFailure = item.last_failure_at ?? observations.find(observation => observation.failed)?.observed_at;
  const summary = detail?.finding.summary;
  const overviewSummary = summary && summary !== `${item.service}: ${item.kind}` && summary !== title && <p>{summary}</p>;
  const context = [signalLabel(item.provider), item.service, item.environment].filter(Boolean).join(" · ");
  const canReadLegacyFixes = view === "issues" && !!detail?.resolutions.length;
  const nextAction = incident && work.data && <IncidentNextAction data={work.data} project={project} />;
  const issueNotice = <>
    {issue.error && <div role="alert" className="grid justify-items-start gap-2">
      <p className="text-sm text-destructive">{issue.error}</p>
      <Button variant="outline" size="sm" onClick={issue.refresh}>Retry evidence</Button>
    </div>}
    {issue.loading && <p role="status" className="text-sm text-muted-foreground">Loading evidence…</p>}
  </>;

  return <section className="signal-detail" aria-label={`${title} details`}>
    <DocumentToolbar documentLabel="Overview" documentIcon={inference ? Activity : CircleAlert} documentActive={section === "overview"}
      onDocument={() => setSection("overview")} onClose={onClose} closeLabel="Close signal"
      leading={inference ? [] : [
        { label: "Activity", icon: History, active: section === "activity", onClick: () => setSection("activity") },
        { label: "Investigations", icon: SearchCheck, active: section === "investigations", onClick: () => setSection("investigations") },
        ...(canReadLegacyFixes ? [{ label: "Verified fixes", icon: GitPullRequest, active: section === "fixes", onClick: () => setSection("fixes") }] : []),
      ]}
      trailing={[{ label: inference ? "Copy trace ID" : "Copy signal ID", icon: Copy, onClick: () => void copyId() }]} />
    <PanelContentHeader title={title} titleAccessory={<SignalStatus value={item.outcome || status} />} />
    {context && <p className="signal-context">{context}</p>}
    {(!incident || section !== "overview") && issueNotice}
    {section === "overview" && (inference ? <>
      <dl className="signal-metrics"><div><dt>First token</dt><dd>{signalDuration(item.first_token_ms)}</dd></div><div><dt>Total duration</dt><dd>{signalDuration(item.duration_ms)}</dd></div></dl>
      <dl className="signal-properties">
        <div><dt>Time</dt><dd><SignalTime value={item.timestamp} /></dd></div>
        {timings.filter(([key]) => item[key] != null).map(([key, label]) => <div key={key}><dt>{label}</dt><dd>{signalDuration(item[key])}</dd></div>)}
        {item.scope && <div><dt>Source</dt><dd>{signalLabel(item.scope)}</dd></div>}
      </dl>
      {item.trace_id && <Button className="self-start" size="sm" variant="outline" onClick={() => onInference(signalKey(item), item)}>View trace <ArrowUpRight aria-hidden="true" /></Button>}
    </> : <>
      {(!incident || !item.evidence) && overviewSummary}
      {item.evidence ? ("product" in item.evidence
        ? <ProductIncident evidence={item.evidence} nextAction={nextAction}
          onTrace={(trace, seen) => onInference(trace, { ...item, timestamp: seen })} />
        : <IncidentMetric evidence={item.evidence} project={project} nextAction={nextAction} />) : nextAction}
      {incident && item.evidence && overviewSummary}
      {incident && issueNotice}
      {incident && <IncidentMilestones item={item} status={status} work={work} />}
      <dl className="signal-properties">
        {item.model && <div><dt>Model</dt><dd>{item.model}</dd></div>}
        {detail?.finding.severity && <div><dt>Severity</dt><dd>{signalLabel(detail.finding.severity)}</dd></div>}
        {item.scope && <div><dt>Source</dt><dd>{signalLabel(item.scope)}</dd></div>}
        {!incident && detail?.finding.created_at && <div><dt>First seen</dt><dd><SignalTime value={detail.finding.created_at} /></dd></div>}
        {lastFailure && <div><dt>Last failure</dt><dd><SignalTime value={lastFailure} /></dd></div>}
        {observations[0] && <div><dt>Latest observation</dt><dd><span>{observations[0].failed ? "Failed" : "Successful"}</span><SignalTime value={observations[0].observed_at} /></dd></div>}
      </dl>
      {incident && item.scope === "product" && item.kind === "service.error_log" && item.id && item.affected_id &&
        <IncidentErrorMute key={item.id} base={base} incident={item} />}
      {canClose && !closing && <Button variant="outline" className="self-start" onClick={() => setClosing(true)}>Close incident</Button>}
      {canClose && closing && <form className="signal-close-form" onSubmit={event => { event.preventDefault(); void closeIncident(); }}>
        <label htmlFor="signal-closure-reason">Closure reason</label><Input id="signal-closure-reason" autoFocus required maxLength={2048} value={reason} aria-invalid={!!error || undefined} aria-describedby={error ? "signal-closure-error" : undefined} onChange={event => { setReason(event.target.value); operation.current = ""; }} />
        {error && <p id="signal-closure-error" role="alert" className="text-sm text-destructive">{error}</p>}
        <div className="flex gap-2"><Button disabled={busy} type="submit">{busy ? "Closing…" : "Close incident"}</Button><Button disabled={busy} variant="ghost" type="button" onClick={() => { setClosing(false); setError(""); }}>Cancel</Button></div>
      </form>}
    </>)}
    {section === "activity" && detail && <>
      {observations.length === 0 && <p className="signal-evidence">No observations for this incident.</p>}
      <TimelineRun dates role="list" aria-label="Signal activity" className="px-2">{observations.map(observation => {
        const trace = inferenceReference(observation.source_ref);
        return <TimelineRow key={`${observation.source_ref}:${observation.observed_at}`} role="listitem"
          icon={observation.failed ? <CircleAlert aria-hidden="true" /> : <SearchCheck aria-hidden="true" />}
          date={<time dateTime={observation.observed_at}>{formatHistoryDate(observation.observed_at)}</time>}>
          <strong className="font-medium">{observation.failed ? "Failed observation" : "Successful observation"}</strong>
          {trace && <Button variant="ghost" size="sm" className="justify-self-start" onClick={() => onInference(trace, { ...item, ...observation, timestamp: observation.observed_at })}>View trace <ArrowUpRight aria-hidden="true" /></Button>}
        </TimelineRow>;
      })}</TimelineRun>
      {detail.incidents.some(related => related.id !== item.id) && <><h3>Related incidents</h3><TimelineRun dates role="list" aria-label="Related incidents" className="px-2">{detail.incidents.filter(related => related.id && related.id !== item.id).map(related =>
        <TimelineRow key={related.id} role="listitem" icon={<CircleAlert aria-hidden="true" />}
          date={related.opened_at && <time dateTime={related.opened_at}>{formatHistoryDate(related.opened_at)}</time>}>
          <strong className="font-medium">{signalLabel(related.status)}</strong>
          <Button variant="ghost" size="sm" className="justify-self-start" onClick={() => onIncident(related.id!)}>Open incident <ArrowUpRight aria-hidden="true" /></Button>
        </TimelineRow>)}</TimelineRun></>}
    </>}
    {section === "investigations" && detail && <><h3>Investigations</h3>
      {detail.investigations.length === 0 ? <p className="signal-evidence">No investigations yet.</p> : detail.investigations.map(investigation => <article className="signal-investigation" key={investigation.id}>
        <SignalStatus value={investigation.status} />{investigation.summary && <p>{investigation.summary}</p>}
        {!investigation.summary && investigation.status === "queued" && <p className="signal-evidence">Awaiting diagnosis</p>}
        {!!investigation.hypotheses?.length && <><h4>Hypotheses</h4><ul>{investigation.hypotheses.map(value => <li key={value}>{value}</li>)}</ul></>}
        {!!investigation.limitations?.length && <><h4>Limitations</h4><ul>{investigation.limitations.map(value => <li key={value}>{value}</li>)}</ul></>}
        {investigation.evidence?.map(value => {
          const trace = inferenceReference(value);
          return trace ? <Button key={value} variant="outline" size="sm" onClick={() => onInference(trace, item)}>View trace <ArrowUpRight aria-hidden="true" /></Button> : <p className="signal-evidence" key={value}>{value}</p>;
        })}
      </article>)}
    </>}
    {section === "fixes" && canReadLegacyFixes && <><h3>Verified fixes</h3>{detail?.resolutions.map(receipt =>
      <article key={receipt.id} className="signal-investigation"><p>{receipt.summary}</p><SignalTime value={receipt.verified_at} /><p className="signal-evidence">{receipt.release_id} · {receipt.commit_sha.slice(0, 8)}</p></article>)}</>}
  </section>;
}

function IncidentNextAction({ data, project }: { data: IncidentWork; project: string }) {
  const reason = data.no_start_reason;
  const explanation = reason && noStartNextStep(reason);
  const canOpenSource = reason === "no_repository" && canOpenProjectSource(apiSession(), project);
  if (!reason && !data.thread_id) return null;
  return <div className="grid justify-items-start gap-2">
    {reason && <div>
      <strong className="font-medium">Work did not start</strong>
      {explanation && <p className="m-0">{explanation}</p>}
    </div>}
    {canOpenSource && <a className={buttonVariants({ size: "sm", variant: "outline" })}
      href={`#settings/projects/${encodeURIComponent(project)}/source`}>
      Source <ArrowUpRight aria-hidden="true" />
    </a>}
    {data.thread_id && <div className="flex flex-wrap items-center gap-2">
      <a className={buttonVariants({ size: "sm", variant: canOpenSource ? "ghost" : "outline" })}
        href={threadUrl({ thread: data.thread_id })}>
        Open Thread <ArrowUpRight aria-hidden="true" />
      </a>
      {data.work_state && <span className="flex items-center gap-1">
        <span className="sr-only">Delivery status:</span><SignalStatus value={data.work_state} />
      </span>}
    </div>}
  </div>;
}

function IncidentMilestones({ item, status, work }: { item: SignalRecord; status?: string; work: ReturnType<typeof useSignalRead<IncidentWork>> }) {
  const { data, loading, error, refresh } = work;
  const releases = data?.releases ?? [];
  const route = item.kind === "service.http_5xx" && item.evidence && "product" in item.evidence && item.evidence.product.route?.trim();
  const verificationNotice = error || (data?.merge_verification_unavailable
    ? (data.status === "unavailable"
      ? "Merge and release verification are temporarily unavailable."
      : "Merge verification is temporarily unavailable.")
    : data?.status === "unavailable" && "Release verification is temporarily unavailable.");
  return <>
    {verificationNotice && <div className="flex flex-wrap items-center gap-2">
      <p className="signal-evidence" role={error ? "alert" : "status"}>{verificationNotice}</p>
      <Button size="sm" variant="outline" onClick={refresh}>Retry</Button>
    </div>}
    <section aria-label="Incident activity">
    <h3>Activity</h3>
    <TimelineRun dates role="list" aria-label="Incident activity" className="px-2">
      <TimelineRow role="listitem" icon={<CircleAlert aria-hidden="true" />} date={item.opened_at && <time dateTime={item.opened_at}>{formatHistoryDate(item.opened_at)}</time>}><strong className="font-medium">Opened</strong></TimelineRow>
      {data?.analysis_outcome && data.analysis_outcome !== "unknown" && <TimelineRow role="listitem" icon={<SearchCheck aria-hidden="true" />}><strong className="font-medium">{analysisLabel(data.analysis_outcome)}</strong>{data.analysis_summary && <p className="m-0">{data.analysis_summary}</p>}</TimelineRow>}
      {data?.shipping?.status === "verified" && <TimelineRow role="listitem" icon={<GitPullRequest aria-hidden="true" />}>
        <strong className="font-medium">Merge that shipped the failing revision</strong>
        {data.shipping.rationale && <p className="m-0">Merge thread brief: {data.shipping.rationale}</p>}
        {data.shipping.commit && <p className="signal-evidence">Revision <code>{data.shipping.commit}</code></p>}
        {data.shipping.thread_id && <a className={buttonVariants({ size: "sm", variant: "outline", className: "justify-self-start" })} href={threadUrl({ thread: data.shipping.thread_id })}>Open merge thread <ArrowUpRight aria-hidden="true" /></a>}
      </TimelineRow>}
      {data?.fix_merge_commit && <TimelineRow role="listitem" icon={<GitPullRequest aria-hidden="true" />}>
        <strong className="font-medium">Linked change merged</strong>
        <p className="signal-evidence">
          Revision <code className="break-all">{data.fix_merge_commit}</code>
        </p>
      </TimelineRow>}
      {releases.map(receipt => <TimelineRow key={`${receipt.stage}:${receipt.build_id}`} role="listitem" icon={<SearchCheck aria-hidden="true" />}
        date={receipt.verified_at && <time dateTime={receipt.verified_at}>{formatHistoryDate(receipt.verified_at)}</time>}>
        <strong className="font-medium">{receipt.stage === "deployed" ? "Deployment verified" : "Publication verified"}</strong>
        <details className="signal-chart-values">
          <summary>Release evidence</summary>
          <p className="signal-evidence">Revision <code>{receipt.commit_sha}</code></p>
          <p className="signal-evidence">Build <code>{receipt.build_id}</code></p>
          {receipt.artifacts.map(artifact => <p className="signal-evidence" key={artifact.name}>{artifact.name} <code>{artifact.sha256}</code></p>)}
        </details>
      </TimelineRow>)}
      {item.recovered_at && <TimelineRow role="listitem" icon={<SearchCheck aria-hidden="true" />} date={<time dateTime={item.recovered_at}>{formatHistoryDate(item.recovered_at)}</time>}><strong className="font-medium">Recovery observed</strong></TimelineRow>}
      {item.closed_at && <TimelineRow role="listitem" icon={<History aria-hidden="true" />} date={<time dateTime={item.closed_at}>{formatHistoryDate(item.closed_at)}</time>}>
        <strong className="font-medium">Closed by operator</strong>{item.closure_reason && <p className="m-0">{item.closure_reason}</p>}
      </TimelineRow>}
    </TimelineRun>
    {status === "open" && <p className="signal-evidence">Recovery is recorded after enough successful observations {route ? "on this route" : "in the affected scope"}.</p>}
    {loading && <p className="signal-evidence" role="status">Loading linked work…</p>}
    </section>
  </>;
}

function noStartNextStep(reason: NonNullable<IncidentWork["no_start_reason"]>) {
  switch (reason) {
    case "capacity":
      return "Start work keeps at most 3 incidents’ work open at once. Work can be started from this incident’s thread.";
    case "permission":
      return "The member who turned on Start work lacks the edit or approve permission it needs. A project admin can grant it.";
    case "timed_out":
      return "Work kept failing to start, so Start work stopped trying. It can be started from this incident’s thread.";
    case "no_repository":
      return "No repository was selected in Source.";
    case "blocked":
      return "Start work could not run for this incident. A project admin can look at why.";
  }
}

function analysisLabel(outcome: IncidentWork["analysis_outcome"]) {
  switch (outcome) {
    case "suggested":
      return "Analysis recommends work";
    case "insufficient_evidence":
      return "Analysis found insufficient evidence";
    case "failed":
      return "Analysis could not be completed";
  }
}

function IncidentMetric({ evidence, project, nextAction }: { evidence: MetricEvidence; project: string; nextAction: ReactNode }) {
  const { name, type, unit, service, aggregation, start, end, scope, environment, value, threshold, operator } = evidence;
  const href = `#${signalsHash("metrics", metricKey({ name, type, unit }), { project, start, end, scope, environment, service, aggregation })}`;
  const format = (number: number) => Intl.NumberFormat(undefined, { maximumSignificantDigits: 6 }).format(number);
  const displayUnit = aggregation === "rate" ? (unit ? `${unit}/s` : "per second") : unit;
  return <section className="signal-incident-metric" aria-label="Metric evidence">
    <h3>Metric evidence</h3>
    <p><code>{name}</code> · {signalLabel(aggregation)}</p>
    <p>{format(value)} {displayUnit} · {thresholdComparison(operator) || "Against"} threshold of {format(threshold)} {displayUnit}</p>
    {nextAction}
    <a className={buttonVariants({ size: "sm", variant: "outline" })} href={href}>View metric <ArrowUpRight aria-hidden="true" /></a>
  </section>;
}

/** A failing route or error logs in the project's own software: the failure and each error group Signals stored. */
function ProductIncident({ evidence, onTrace, nextAction }: { evidence: ProductEvidence; onTrace: (traceId: string, seen: string) => void; nextAction: ReactNode }) {
  const errors = evidence.product.errors ?? [];
  const target = evidence.product.route || errors.find(group => group.error_type)?.error_type;
  return <section className="signal-incident-metric" aria-label="Error evidence">
    <h3>Error evidence</h3>
    <p>{evidence.service}{target && <> · <code>{target}</code></>}</p>
    <p>{productFailure(evidence)}</p>
    {nextAction}
    {errors.length > 0 && <>
      <h4>Error groups</h4>
      <ul className="signal-timeline">{errors.map(group => {
        const { release, source_revision: revision, trace_id: trace } = group;
        return <li key={errorRowKey(group)}><span className="signal-event-dot is-failure" /><div>
          <strong>{group.error_type || "Unnamed error"} · {group.count === 1 ? "1 error" : `${group.count} errors`}</strong>
          {(release || revision) && <p className="signal-evidence">{release && `Release ${release}`}{release && revision && " · "}{revision && <>Revision <code>{revision.slice(0, 7)}</code></>}</p>}
          <p className="signal-evidence">First seen <SignalTime value={group.first_seen} /> · Last seen <SignalTime value={group.last_seen} /></p>
        </div>{trace && <Button variant="ghost" size="sm" onClick={() => onTrace(trace, group.last_seen)}>View trace <ArrowUpRight aria-hidden="true" /></Button>}</li>;
      })}</ul>
    </>}
    {evidence.product.errors_truncated && <p className="signal-evidence">{errors.length > 0 ? "Signals kept only some of this minute’s error groups." : "Signals kept none of this minute’s error groups."}</p>}
  </section>;
}

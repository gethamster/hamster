import { useEffect, useRef, useState } from "react";
import { Activity, ArrowUpRight, Check, CircleAlert, Copy, GitPullRequest, History, SearchCheck } from "lucide-react";
import { post, request } from "./api";
import { DocumentToolbar } from "./components/DocumentToolbar";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { useActionFeedback } from "./components/ActionFeedback";
import { Button } from "./components/ui/button";
import { Input } from "./components/ui/input";
import { LoadingPulse } from "./components/LoadingPulse";
import { SignalStatus, SignalTime } from "./SignalList";
import { inferenceReference, signalDuration, signalLabel } from "./signals.mjs";
import type { SignalIssue, SignalRecord, SignalView } from "./signals-types";

type Section = "overview" | "history" | "investigations" | "fixes";
const timings = [
  ["admission_ms", "Admission"], ["credentials_ms", "Credentials"],
  ["upstream_headers_ms", "Upstream headers"], ["first_byte_ms", "First byte"],
  ["max_chunk_gap_ms", "Longest stream gap"], ["downstream_wait_ms", "Downstream wait"],
] as const;

export function SignalDetail({ item, view, base, onClose, onInference, onChanged }: {
  item: SignalRecord; view: SignalView; base: string; onClose: () => void;
  onInference: (key: string) => void; onChanged: () => Promise<void>;
}) {
  const [section, setSection] = useState<Section>("overview");
  const [detail, setDetail] = useState<SignalIssue | null>(null);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const [copied, setCopied] = useState(false);
  const [closing, setClosing] = useState(false);
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const operation = useRef(crypto.randomUUID());
  const feedback = useActionFeedback();
  const inference = view === "inference";
  const issueId = item.issue_id || item.id;
  const title = inference ? item.model || "Inference" : item.summary || signalLabel(item.kind) || "Incident";
  useEffect(() => {
    if (inference || !issueId) return;
    setError("");
    const controller = new AbortController();
    void request<SignalIssue>(`${base}/issues/${encodeURIComponent(issueId)}`, { signal: controller.signal })
      .then(result => { if (!controller.signal.aborted) setDetail(result); })
      .catch(failure => { if (!controller.signal.aborted) setError(failure.message); });
    return () => controller.abort();
  }, [base, issueId, inference, retry]);
  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 1800);
    return () => clearTimeout(timer);
  }, [copied]);
  async function copyId() {
    try { await navigator.clipboard.writeText(item.trace_id || item.id || ""); setCopied(true); }
    catch { feedback("The ID could not be copied."); }
  }
  async function closeIncident() {
    if (busy) return;
    setBusy(true); setError("");
    try {
      await post(`${base}/incidents/${encodeURIComponent(item.id!)}/close`, { operationId: operation.current, reason });
      setClosing(false); await onChanged();
    } catch (failure) { setError((failure as Error).message); }
    finally { setBusy(false); }
  }
  const observations = [...(detail?.occurrences || [])].sort((a, b) => b.observed_at.localeCompare(a.observed_at));
  const lastFailure = observations.find(observation => observation.failed);
  const summary = detail?.finding.summary;
  const context = [signalLabel(item.provider), item.service, item.environment].filter(Boolean).join(" · ");
  return <section className="signal-detail" aria-label={`${title} details`}>
    <DocumentToolbar documentLabel="Overview" documentIcon={inference ? Activity : CircleAlert} documentActive={section === "overview"}
      onDocument={() => setSection("overview")} onClose={onClose} closeLabel="Close signal"
      leading={inference ? [] : [
        { label: "History", icon: History, active: section === "history", onClick: () => setSection("history") },
        { label: "Investigations", icon: SearchCheck, active: section === "investigations", onClick: () => setSection("investigations") },
        ...(detail?.resolutions.length ? [{ label: "Verified fixes", icon: GitPullRequest, active: section === "fixes", onClick: () => setSection("fixes") }] : []),
      ]}
      trailing={[{ label: copied ? "ID copied" : inference ? "Copy trace ID" : "Copy signal ID", icon: copied ? Check : Copy, active: copied, onClick: () => void copyId() }]} />
    <PanelContentHeader title={title} titleAccessory={<SignalStatus value={item.outcome || item.status} />} />
    <span role="status" className="sr-only">{copied ? "ID copied" : ""}</span>
    {context && <p className="signal-context">{context}</p>}
    {error && <div role="alert" className="grid justify-items-start gap-2"><p className="text-sm text-destructive">{error}</p>{!inference && !detail && <Button variant="outline" size="sm" onClick={() => setRetry(value => value + 1)}>Retry</Button>}</div>}
    {!inference && !detail && !error && <LoadingPulse label="Loading…" />}
    {section === "overview" && <>
      {inference ? <>
        <dl className="signal-metrics"><div><dt>First token</dt><dd>{signalDuration(item.first_token_ms)}</dd></div><div><dt>Total duration</dt><dd>{signalDuration(item.duration_ms)}</dd></div></dl>
        <dl className="signal-properties">
          <div><dt>Time</dt><dd><SignalTime value={item.timestamp} /></dd></div>
          {timings.filter(([key]) => item[key] != null).map(([key, label]) => <div key={key}><dt>{label}</dt><dd>{signalDuration(item[key])}</dd></div>)}
          {item.scope && <div><dt>Source</dt><dd>{signalLabel(item.scope)}</dd></div>}
        </dl>
      </> : <>
        {summary && summary !== `${item.service}: ${item.kind}` && summary !== title && <p>{summary}</p>}
        <dl className="signal-properties">
          {item.model && <div><dt>Model</dt><dd>{item.model}</dd></div>}
          {detail?.finding.severity && <div><dt>Severity</dt><dd>{signalLabel(detail.finding.severity)}</dd></div>}
          {item.scope && <div><dt>Source</dt><dd>{signalLabel(item.scope)}</dd></div>}
          {(item.opened_at || detail?.finding.created_at) && <div><dt>{view === "incidents" ? "Opened" : "First seen"}</dt><dd><SignalTime value={item.opened_at || detail?.finding.created_at} /></dd></div>}
          {lastFailure && <div><dt>Last failure</dt><dd><SignalTime value={lastFailure.observed_at} /></dd></div>}
          {observations[0] && <div><dt>Latest observation</dt><dd><span>{observations[0].failed ? "Failed" : "Successful"}</span><SignalTime value={observations[0].observed_at} /></dd></div>}
          {item.recovered_at && <div><dt>Recovered</dt><dd><SignalTime value={item.recovered_at} /></dd></div>}
          {item.closed_at && <div><dt>Closed by operator</dt><dd><SignalTime value={item.closed_at} />{item.closure_reason && <span>{item.closure_reason}</span>}</dd></div>}
        </dl>
        {view === "incidents" && item.status === "open" && !closing && <Button variant="outline" className="self-start" onClick={() => setClosing(true)}>Close incident</Button>}
        {closing && <form className="signal-close-form" onSubmit={event => { event.preventDefault(); void closeIncident(); }}>
          <label htmlFor="signal-closure-reason">Closure reason</label><Input id="signal-closure-reason" autoFocus required maxLength={2048} value={reason} onChange={event => { setReason(event.target.value); operation.current = crypto.randomUUID(); }} />
          <p className="text-sm text-muted-foreground">Record an operator closure without marking the service as recovered.</p>
          <div className="flex gap-2"><Button disabled={busy} type="submit">{busy ? "Closing…" : "Close incident"}</Button><Button disabled={busy} variant="ghost" type="button" onClick={() => setClosing(false)}>Cancel</Button></div>
        </form>}
      </>}
    </>}
    {section === "history" && detail && <>
      <h3>History</h3><ol role="list" className="signal-timeline">{observations.map((observation, index) => {
        const trace = inferenceReference(observation.source_ref);
        return <li key={`${observation.source_ref}:${index}`}><span className={`signal-event-dot${observation.failed ? " is-failure" : ""}`} aria-hidden="true" /><div><strong>{observation.failed ? "Inference failed" : "Successful observation"}</strong><SignalTime value={observation.observed_at} /></div>
          {trace && <Button variant="ghost" size="icon-sm" aria-label="Open inference trace" title="Open inference trace" onClick={() => onInference(trace)}><ArrowUpRight size={16} /></Button>}</li>;
      })}</ol>
      {detail.incidents.length > 0 && <><h3>Incidents</h3><ul role="list" className="signal-timeline">{detail.incidents.map(incident => <li key={incident.id}><CircleAlert size={16} aria-hidden="true" /><div><strong>{signalLabel(incident.status)}</strong><SignalTime value={incident.opened_at} />{incident.recovered_at && <span>Recovered <SignalTime value={incident.recovered_at} /></span>}</div></li>)}</ul></>}
    </>}
    {section === "investigations" && detail && <><h3>Investigations</h3>
      {detail.investigations.length === 0 ? <p className="text-sm text-muted-foreground">No investigations yet.</p> : detail.investigations.map(investigation => <article className="signal-investigation" key={investigation.id}>
        <SignalStatus value={investigation.status} />{investigation.summary && <p>{investigation.summary}</p>}
        {!investigation.summary && investigation.status === "queued" && <p className="text-sm text-muted-foreground">Awaiting diagnosis</p>}
        {investigation.hypotheses?.length ? <><h4>Hypotheses</h4><ul>{investigation.hypotheses.map(value => <li key={value}>{value}</li>)}</ul></> : null}
        {investigation.limitations?.length ? <><h4>Coverage</h4><ul>{investigation.limitations.map(value => <li key={value}>{value}</li>)}</ul></> : null}
        {investigation.evidence?.map(value => { const trace = inferenceReference(value); return trace ? <Button key={value} variant="outline" size="sm" onClick={() => onInference(trace)}>View inference<ArrowUpRight size={14} /></Button> : <p className="signal-evidence" key={value}>{value}</p>; })}
      </article>)}
    </>}
    {section === "fixes" && detail && <><h3>Verified fixes</h3>{detail.resolutions.map(receipt => <article key={receipt.id} className="signal-investigation"><p>{receipt.summary}</p><SignalTime value={receipt.verified_at} /><p className="text-sm text-muted-foreground">{receipt.release_id} · {receipt.commit_sha.slice(0, 8)}</p></article>)}</>}
  </section>;
}

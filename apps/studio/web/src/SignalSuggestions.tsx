import { useRef, useState } from "react";
import { ArrowUpRight, X } from "lucide-react";
import { apiSession, ApiError, operationId, post } from "./api";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button, buttonVariants } from "./components/ui/button";
import { runAction } from "./run-action";
import "./uncertain-line.css";
import { useInvestigateNotice } from "./SignalInvestigate";
import { SignalTime } from "./SignalList";
import { SignalResults } from "./SignalResults";
import { answerIncident, feedbackAbout, metricKey, metricSelection, signalLabel, signalsHash } from "./signals.mjs";
import { useSignalRead } from "./signals-requests";
import type { SignalSuggestion } from "./signals-types";
import { signalsUrl, threadUrl } from "./navigation.mjs";

const suggestionLabels: Record<string, string> = {
  pending: "Investigating", suggested: "Suggested", insufficient_evidence: "Insufficient evidence",
  started: "Thread started", failed: "Investigation failed",
};

// Keep the retry ID through remounts when Studio may have already applied the request.
export async function signalMutation<T>(path: string, fields: Record<string, unknown>) {
  const key = `studio:${apiSession()?.user.id}:signal-operation:${JSON.stringify([path, fields])}`;
  let id: string = operationId();
  try { id = sessionStorage.getItem(key) || id; sessionStorage.setItem(key, id); } catch {}
  try {
    const result = await post<T>(path, { operationId: id, ...fields });
    try { sessionStorage.removeItem(key); } catch {}
    return result;
  } catch (cause) {
    if (cause instanceof ApiError && cause.status < 500 && cause.status !== 408) {
      try { sessionStorage.removeItem(key); } catch {}
    }
    throw cause;
  }
}

type MaintenanceReport = {
  id: string; reportId: string; sender: string; about: string;
  operation: string | null; sourceRevision: string | null;
  body: string; kind: string; createdAt: string; started: boolean; threadId: string | null;
};

export function SignalSuggestions({ base, project, configured, maintenance, queued, onClose, onFocus }: {
  base: string;
  project: string;
  configured: boolean;
  maintenance: boolean;
  queued?: SignalSuggestion;
  onClose: () => void;
  onFocus?: () => void;
}) {
  const data = useSignalRead<{ items: SignalSuggestion[] }>(
    configured ? `${base}/suggestions` : null,
    current => (queued?.status === "pending" || current?.items?.some(item => item.status === "pending") ? 4000 : false),
  );
  const feedback = useSignalRead<MaintenanceReport[]>(maintenance ? `${base}/feedback` : null, 4000);
  const items = data.data?.items ?? [];
  const visible = data.refused ? [] : queued && !items.some(item => item.id === queued.id) ? [queued, ...items] : items;
  const investigate = useInvestigateNotice(visible.some(item => item.can_retry) ? base : null);
  return <section className="signal-detail" aria-label="Suggested Threads">
    <PanelContentHeader title={<h2 className="panel-title-typography" tabIndex={-1} ref={element => { if (element && onFocus) { element.focus({ preventScroll: true }); onFocus(); } }}>Suggested Threads</h2>}
      actions={<Button variant="ghost" size="icon-sm" aria-label="Close suggested Threads" onClick={onClose}><X aria-hidden="true" /></Button>} />
    {maintenance && <section aria-label="Feedback">
      <h3>Feedback</h3>
      <SignalResults loading={feedback.loading} error={feedback.error} refresh={feedback.refresh}>
        {feedback.data && <ul className="signal-suggestions">
          {feedback.data.map(report => <FeedbackReport key={report.id} report={report}
            path={`${base}/feedback/${report.id}/start`} refresh={feedback.refresh} />)}
        </ul>}
      </SignalResults>
    </section>}
    <SignalResults loading={data.loading && !visible.length} error={data.error} refresh={data.refresh}
      empty={data.data && !visible.length ? "No suggested Threads yet." : undefined}>
      {investigate.notice}
      {visible.length > 0 && <ul className="signal-suggestions" aria-label="Thread suggestions">
        {visible.map(item => <Suggestion key={item.id} item={item} project={project} base={base}
          canRetry={!!item.can_retry && !investigate.notice && !investigate.loading}
          onChanged={() => data.refreshAfter("Thread started, but the latest suggestions could not be loaded. Refresh to see them.")}
          onRetried={() => data.refreshAfter("Investigation started, but the latest suggestions could not be loaded. Refresh to see them.")} />)}
      </ul>}
    </SignalResults>
  </section>;
}

function FeedbackReport({ report, path, refresh }: {
  report: MaintenanceReport; path: string; refresh: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [uncertain, setUncertain] = useState("");
  async function start() {
    setBusy(true);
    setUncertain("");
    try {
      if (await runAction(() => signalMutation(path, {}), { toastId: "signals:start-thread", onUncertain: setUncertain }) === "ok") {
        refresh();
      }
    } finally {
      setBusy(false);
    }
  }
  return <li className="signal-suggestion">
    <p className="signal-evidence">
      {signalLabel(report.kind)} · {feedbackAbout(report.about)} · <SignalTime value={report.createdAt} />
      {" · "}{[report.reportId, report.sender, report.operation, report.sourceRevision].filter(Boolean).join(" · ")}
    </p>
    <p className="whitespace-pre-wrap wrap-anywhere">{report.body}</p>
    {report.started && <p className="signal-evidence">{suggestionLabels.started}</p>}
    <div className="flex flex-wrap gap-2">
      {report.threadId && <a className={buttonVariants({ size: "sm", variant: "outline" })}
        href={threadUrl({ thread: report.threadId })}>Open Thread <ArrowUpRight aria-hidden="true" /></a>}
      {!report.started && <Button size="sm" disabled={busy}
        onClick={() => void start()}>{busy ? "Starting…" : "Start Thread"}</Button>}
    </div>
    {uncertain && !report.started && <p className="uncertain-line" role="alert">{uncertain}</p>}
  </li>;
}

function Suggestion({ item, base, project, canRetry, onChanged, onRetried }: {
  item: SignalSuggestion;
  base: string;
  project: string;
  canRetry: boolean;
  onChanged: () => void;
  onRetried: () => void;
}) {
  const [retried, setRetried] = useState(false);
  const [started, setStarted] = useState<SignalSuggestion>();
  const [busy, setBusy] = useState(false);
  // A start or a retry whose outcome is not known; the suggestions read settles it, since its button leaves the row once it went through.
  const [uncertain, setUncertain] = useState("");
  const active = useRef(false);
  const display = started ?? item;
  const evidence = evidenceLink(display, project);
  const { text, incident } = answerIncident(display.summary ?? "", project);
  const showStart = display.status === "suggested";
  const showRetry = canRetry && !retried;

  async function act(toastId: string, work: () => Promise<void>) {
    if (active.current) return;
    active.current = true;
    setBusy(true);
    setUncertain("");
    try {
      await runAction(work, { toastId, onUncertain: setUncertain });
    } finally {
      active.current = false;
      setBusy(false);
    }
  }
  const start = () => act("signals:start-thread", async () => {
    setStarted(await signalMutation<SignalSuggestion>(`${base}/suggestions/${encodeURIComponent(item.id)}/start`, {}));
    onChanged();
  });
  const retry = () => act("signals:retry-investigation", async () => {
    await signalMutation(`${base}/investigate`, { kind: "feedback", evidence: { investigationId: item.id } });
    setRetried(true);
    onRetried();
  });

  return <li className="signal-suggestion">
    <h3>{display.title || `${signalLabel(display.kind)} investigation`}</h3>
    <p className="signal-evidence">{[signalLabel(display.kind), suggestionLabels[display.status] ?? signalLabel(display.status)].filter(Boolean).join(" · ")}<SuggestionTime item={display} /></p>
    {text && <p className="whitespace-pre-wrap wrap-anywhere">{text}</p>}
    <div className="flex flex-wrap gap-2">
      {display.thread_id && <a className={buttonVariants({ size: "sm", variant: "outline" })} href={threadUrl({ thread: display.thread_id })}>Open Thread <ArrowUpRight aria-hidden="true" /></a>}
      {showStart && <Button size="sm" disabled={busy} onClick={() => void start()}>{busy ? "Starting…" : "Start Thread"}</Button>}
      {showRetry && <Button size="sm" variant="outline" disabled={busy} onClick={() => void retry()}>{busy ? "Starting…" : "Try again"}</Button>}
      {evidence && <a className={buttonVariants({ size: "sm", variant: "ghost" })} href={evidence.href}>{evidence.label}</a>}
      {incident && <a className={buttonVariants({ size: "sm", variant: "ghost" })} href={signalsUrl("incidents", incident, { project })}>View incident</a>}
    </div>
    {uncertain && (showStart || showRetry) && <p className="uncertain-line" role="alert">{uncertain}</p>}
  </li>;
}

/** When the investigation ended, or when it was asked for if that is not saved. */
function SuggestionTime({ item }: { item: SignalSuggestion }) {
  if (item.finished_at) {
    return <>{item.status === "failed" ? " " : " · Finished "}<SignalTime value={item.finished_at} /></>;
  }
  return item.created_at ? <> · Asked <SignalTime value={item.created_at} /></> : null;
}

function evidenceLink(item: SignalSuggestion, project: string) {
  if (!item.evidence || typeof item.evidence !== "object") return null;
  const evidence = item.evidence as Record<string, unknown>;
  const reference = item.kind === "feedback" && evidence.trace && typeof evidence.trace === "object"
    ? evidence.trace as Record<string, unknown> : evidence;
  const text = (field: string) => typeof reference[field] === "string" ? reference[field] : undefined;
  const context = {
    project, start: text("start"), end: text("end"), scope: text("scope"), environment: text("environment"), service: text("service"),
    aggregation: text("aggregation"), attribute: text("attribute"), attribute_value: text("attribute_value"), group_by: text("group_by"),
  };
  const traceId = text("traceId");
  if (typeof traceId === "string" && /^[a-f0-9]{32}$/i.test(traceId)) {
    return { href: `#${signalsHash("traces", traceId, context)}`, label: "View trace" };
  }
  if (item.kind === "metric") {
    const key = metricKey({ name: text("name"), type: text("type"), unit: text("unit") ?? "" });
    if (metricSelection(key)) return { href: `#${signalsHash("metrics", key, context)}`, label: "View metric" };
  }
  return null;
}

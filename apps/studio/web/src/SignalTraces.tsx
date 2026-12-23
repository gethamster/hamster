import { useMemo, useRef, useState, type CSSProperties } from "react";
import { Copy, X } from "lucide-react";
import { BusyLabel } from "./components/BusyLabel";
import { LoadingPulse } from "./components/LoadingPulse";
import { PanelActions } from "./components/PanelActions";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "./components/ui/table";
import { Button } from "./components/ui/button";
import { toast } from "./components/ui/sonner";
import { SignalMore, SignalResults, SignalRowTitle } from "./SignalResults";
import { SignalStatus, SignalTime } from "./SignalList";
import { signalDuration, signalLabel, signalQuery, timestampNanos, traceErrorNote, traceRows, traceSpanKey } from "./signals.mjs";
import { useSignalPages, useSignalRead } from "./signals-requests";
import { useVirtualWindow } from "./hooks/useVirtualWindow";
import type { SignalInvestigation, SignalWindow, TraceErrors, TraceSpan, TraceSummary } from "./signals-types";

const SPAN_VIRTUAL_THRESHOLD = 100;
const SPAN_ROW_HEIGHT = 44;

export function SignalTraces({ items, selected, onOpen }: {
  items: TraceSummary[];
  selected: string;
  onOpen: (trace: TraceSummary) => void;
}) {
  return <Table surface="plain" className="signal-table" aria-label="Traces">
    <TableHeader><TableRow><TableHead>Operation</TableHead><TableHead>Status</TableHead><TableHead>Duration</TableHead><TableHead className="signal-time-column">Time</TableHead></TableRow></TableHeader>
    <TableBody>{items.map(trace => {
      const title = trace.operation || trace.trace_id;
      return <TableRow key={JSON.stringify([trace.scope, trace.environment, trace.trace_id])} data-state={trace.trace_id === selected ? "selected" : undefined} onClick={() => onOpen(trace)}>
        <TableCell><SignalRowTitle title={title} detail={[trace.service, trace.environment].filter(Boolean).join(" · ")}
          selected={trace.trace_id === selected} onOpen={() => onOpen(trace)}
          mobile={<SignalTime value={trace.timestamp} />} /></TableCell>
        <TableCell><SignalStatus value={trace.status} /></TableCell>
        <TableCell className="signal-number">{signalDuration(trace.duration_ms)}</TableCell>
        <TableCell className="signal-time-column"><SignalTime value={trace.timestamp} /></TableCell>
      </TableRow>;
    })}</TableBody>
  </Table>;
}

const inferenceTimings = [
  ["model.admission.duration_ms", "Admission"],
  ["model.credentials.duration_ms", "Credentials"],
  ["model.upstream_headers.duration_ms", "Upstream headers"],
  ["inference.first_byte_ms", "First byte"],
  ["inference.first_token_ms", "First token"],
  ["inference.max_chunk_gap_ms", "Longest stream gap"],
  ["inference.downstream_wait_ms", "Downstream wait"],
] as const;

export function SignalTraceDetail({ base, traceId, window, selected, onSelect, onClose, onInvestigate, onCreateAlert }: {
  base: string;
  traceId: string;
  window: SignalWindow;
  selected?: string;
  onSelect: (span: TraceSpan) => void;
  onClose: () => void;
  onInvestigate?: (input: SignalInvestigation) => void;
  onCreateAlert?: (span: TraceSpan) => void;
}) {
  const spans = useSignalPages<TraceSpan>(signalQuery(`${base}/traces/${encodeURIComponent(traceId)}`, window), "spans");
  const productSpans = spans.items.filter(span => span.scope === "product");
  // Only application telemetry has error text. A trace with no spans can still have an error log.
  const readsErrors = window.scope ? window.scope === "product"
    : !!spans.data && (!spans.items.length || productSpans.length > 0);
  const waterfallRef = useRef<HTMLOListElement | null>(null);
  const { rows, end, duration, offsets } = useMemo(() => {
    const computedRows = traceRows(spans.items);
    let earliest: bigint | null = null;
    const parsed = new Map<string, bigint>();
    for (const span of spans.items) {
      const ns = timestampNanos(span.timestamp);
      if (ns !== null) {
        parsed.set(span.timestamp, ns);
        if (earliest === null || ns < earliest) earliest = ns;
      }
    }
    const origin = earliest ?? 0n;
    let latest = 0;
    const rowOffsets = new Map<string, number>();
    for (const { key, span } of computedRows) {
      const ns = parsed.get(span.timestamp) ?? origin;
      const offset = Number(ns - origin) / 1_000_000;
      rowOffsets.set(key, offset);
      latest = Math.max(latest, offset + span.duration_ms);
    }
    return { rows: computedRows, end: latest, duration: Math.max(latest, 0.000001), offsets: rowOffsets };
  }, [spans.items]);
  const first = rows[0]?.span;
  const selectedSpan = rows.find(row => row.key === selected || row.span.span_id === selected)?.span ?? first;
  const spanWindow = useVirtualWindow({
    count: rows.length,
    threshold: SPAN_VIRTUAL_THRESHOLD,
    estimateRowHeight: SPAN_ROW_HEIGHT,
    overscan: 15,
    containerRef: waterfallRef,
    resetKey: traceId,
  });

  async function copyLink() {
    try {
      await navigator.clipboard.writeText(globalThis.location.href);
      toast.success("Trace link copied.", { id: "signals:copy-trace-link" });
    } catch {
      toast.error("The trace link could not be copied.", { id: "signals:copy-trace-link" });
    }
  }

  return <section className="signal-detail" aria-label="Trace details">
    <PanelContentHeader title={first?.operation || "Trace"}
      actions={<PanelActions ariaLabel="Trace actions" items={[
        { label: "Copy trace link", icon: Copy, onClick: () => void copyLink() },
        { label: "Close trace", icon: X, onClick: onClose },
      ]} />} />
    <div className="signal-trace-actions">
      <p className="signal-evidence"><code>{traceId}</code></p>
      {first && onInvestigate && <Button size="sm" variant="outline" onClick={() => onInvestigate({
        kind: "trace", evidence: { ...window, traceId, scope: first.scope, environment: first.environment },
      })}>Investigate</Button>}
    </div>
    {readsErrors && <TraceErrorDetails failed={productSpans.some(span => span.status === "error")}
      url={signalQuery(`${base}/traces/${encodeURIComponent(traceId)}/errors`, window)} />}
    <SignalResults loading={spans.loading} error={spans.error} refresh={spans.refresh}
      empty={spans.data && !spans.items.length ? "No spans found in this time range." : undefined}>
      {first && <>
        <div className="signal-waterfall-heading"><h3>Spans</h3><span>{signalDuration(end)}</span></div>
        <ol ref={waterfallRef} className="signal-waterfall [overflow-anchor:none]" aria-label="Span waterfall">
          {spanWindow.topPad > 0 && <li aria-hidden="true" style={{ height: spanWindow.topPad }} />}
          {rows.slice(spanWindow.start, spanWindow.end).map(({ key, depth, span }, offsetIndex) => {
            const index = spanWindow.start + offsetIndex;
            const offset = offsets.get(key) ?? 0;
            const style = {
              "--span-depth": Math.min(depth, 8),
              "--span-offset": `${100 * offset / duration}%`,
              "--span-width": `${100 * span.duration_ms / duration}%`,
            } as CSSProperties;
            return <li key={key} data-virtual-index={index} style={style}>
              <button type="button" className="signal-span" aria-pressed={!!selectedSpan && key === traceSpanKey(selectedSpan)} onClick={() => onSelect(span)}>
                <span className="signal-span-name"><strong>{span.operation || span.span_id}</strong><span>{span.service}</span></span>
                <span className="signal-span-timing"><span className={`signal-span-bar${span.status === "error" ? " is-error" : ""}`} aria-hidden="true"><i /></span>
                  <span>{signalDuration(span.duration_ms)}{span.status === "error" && <span className="signal-span-error"> · Error</span>}</span>
                  <span className="sr-only">Starts at {signalDuration(offset)}</span>
                </span>
              </button>
            </li>;
          })}
          {spanWindow.bottomPad > 0 && <li aria-hidden="true" style={{ height: spanWindow.bottomPad }} />}
        </ol>
        <SignalMore {...spans} />
        {selectedSpan && <SpanDetails span={selectedSpan} onCreateAlert={onCreateAlert} />}
      </>}
    </SignalResults>
  </section>;
}

/** What the application said about the errors in this trace, read once when the trace opens. */
function TraceErrorDetails({ url, failed }: { url: string; failed: boolean }) {
  const { data, error, loading, refresh } = useSignalRead<TraceErrors>(url, 0, undefined, () => false);
  const [retried, setRetried] = useState(false);
  const items = data?.items ?? [];
  const text = items.map(item => [item.error_type, item.message, item.stacktrace].filter(Boolean).join("\n")).join("\n\n");
  const hasText = items.some(item => item.message || item.stacktrace);
  const loadFailed = !!error || (retried && loading);
  if (!loadFailed && !items.length && !failed) return null;

  async function copyError() {
    try {
      await navigator.clipboard.writeText(text);
      toast.success("Error copied.", { id: "signals:copy-error" });
    } catch {
      toast.error("The error could not be copied.", { id: "signals:copy-error" });
    }
  }

  const title = items.length > 1 ? "Errors" : "Error";
  return <section className="grid min-w-0 gap-3" aria-label={title}>
    <div className="flex items-center justify-between gap-2">
      <h3>{title}</h3>
      {hasText && <Button size="sm" variant="outline" onClick={() => void copyError()}>Copy</Button>}
    </div>
    {loadFailed ? <div className="flex flex-wrap items-center justify-between gap-2">
      <p className="m-0" role="alert">Error details could not be loaded.</p>
      <Button size="sm" variant="outline" disabled={loading} focusableWhenDisabled onClick={() => { setRetried(true); refresh(); }}>
        <BusyLabel busy={loading} busyLabel="Loading…">Retry</BusyLabel>
      </Button>
    </div>
      : loading ? <LoadingPulse label="Loading…" />
      : !items.length && <p className="m-0 text-meta text-muted-foreground">{data?.available === false
        ? "Error details are not available on this installation yet." : "The app sent no message or stack for this error."}</p>}
    {items.map((item, index) => {
      const note = traceErrorNote(item);
      return <div key={index} className="grid min-w-0 gap-2">
        <p className="m-0 font-medium text-destructive">{item.error_type || "Error"}</p>
        {item.message && <p className="m-0 whitespace-pre-wrap">{item.message}</p>}
        {item.stacktrace && <pre tabIndex={0} role="region" aria-label={items.length > 1 ? `Stack ${index + 1}` : "Stack"}
          className="m-0 max-h-52 overflow-auto rounded-md bg-muted p-3 font-mono text-xs">{item.stacktrace}</pre>}
        {note && <p className="m-0 text-meta text-muted-foreground">{note}</p>}
      </div>;
    })}
    {data?.truncated && <p className="m-0 text-meta text-muted-foreground">More errors were recorded in this trace.</p>}
  </section>;
}

function SpanDetails({ span, onCreateAlert }: { span: TraceSpan; onCreateAlert?: (span: TraceSpan) => void }) {
  const attributes = span.attributes ?? {};
  const status = Number(attributes["http.response.status_code"] ?? attributes["http.status_code"]);
  const canCreateAlert = onCreateAlert && span.service && span.environment && ["product", "system"].includes(span.scope)
    && Number.isInteger(status) && status >= 100 && status <= 599;
  const timings = inferenceTimings.flatMap(([name, label]) => {
    const raw = attributes[name] ?? (name === "inference.first_token_ms" ? attributes["inference.waiting_first_token_ms"] : undefined);
    const value = typeof raw === "number" || (typeof raw === "string" && raw.trim()) ? Number(raw) : NaN;
    return Number.isFinite(value) && value >= 0 ? [{ name, label, value }] : [];
  });
  const formatted = new Set<string>(timings.map(timing => timing.name));
  if (formatted.has("inference.first_token_ms")) formatted.add("inference.waiting_first_token_ms");
  const details = Object.entries(attributes).filter(([name]) => !formatted.has(name));

  return <section className="signal-span-details" aria-label="Selected span">
    <PanelContentHeader title={span.operation || span.span_id} titleAccessory={<SignalStatus value={span.status} />}
      actions={canCreateAlert && <Button size="sm" variant="outline" onClick={() => onCreateAlert(span)}>Create alert</Button>} />
    <dl className="signal-properties">
      <div><dt>Span ID</dt><dd><code>{span.span_id}</code></dd></div>
      {span.parent_span_id && <div><dt>Parent span</dt><dd><code>{span.parent_span_id}</code></dd></div>}
      <div><dt>Started</dt><dd><SignalTime value={span.timestamp} /></dd></div>
      <div><dt>Duration</dt><dd>{signalDuration(span.duration_ms)}</dd></div>
      <div><dt>Service</dt><dd>{span.service}</dd></div>
      <div><dt>Source</dt><dd>{[signalLabel(span.scope), span.environment].filter(Boolean).join(" · ")}</dd></div>
      {timings.map(timing => <div key={timing.name}><dt>{timing.label}</dt><dd>{signalDuration(timing.value)}</dd></div>)}
      {details.map(([name, value]) => <div key={name}><dt>{name}</dt><dd>{String(value)}</dd></div>)}
    </dl>
  </section>;
}

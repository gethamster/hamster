import { type CSSProperties } from "react";
import { Activity, Copy, X } from "lucide-react";
import { PanelActions } from "./components/PanelActions";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "./components/ui/table";
import { Button } from "./components/ui/button";
import { toast } from "./components/ui/sonner";
import { SignalMore, SignalResults, SignalRowTitle } from "./SignalResults";
import { SignalStatus, SignalTime } from "./SignalList";
import { signalDuration, signalLabel, signalQuery, timestampNanos, traceRows, traceSpanKey } from "./signals.mjs";
import { useSignalPages } from "./signals-requests";
import type { SignalInvestigation, SignalWindow, TraceSpan, TraceSummary } from "./signals-types";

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
          selected={trace.trace_id === selected} onOpen={() => onOpen(trace)} icon={<Activity size={17} aria-hidden="true" />}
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
  const rows = traceRows(spans.items);
  const first = rows[0]?.span;
  const selectedSpan = rows.find(row => row.key === selected || row.span.span_id === selected)?.span ?? first;
  const timestamps = spans.items.map(span => timestampNanos(span.timestamp));
  const origin = timestamps.reduce<bigint | null>((earliest, value) =>
    value !== null && (earliest === null || value < earliest) ? value : earliest, null) ?? 0n;
  const offsetMs = (timestamp: string) => Number((timestampNanos(timestamp) ?? origin) - origin) / 1_000_000;
  const end = spans.items.reduce((latest, span) => Math.max(latest, offsetMs(span.timestamp) + span.duration_ms), 0);
  const duration = Math.max(end, 0.000001);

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
    <SignalResults loading={spans.loading} error={spans.error} refresh={spans.refresh}
      empty={spans.data && !spans.items.length ? "No spans found in this time range." : undefined}>
      {first && <>
        <div className="signal-waterfall-heading"><h3>Spans</h3><span>{signalDuration(end)}</span></div>
        <ol className="signal-waterfall" aria-label="Span waterfall">
          {rows.map(({ key, depth, span }) => {
            const offset = offsetMs(span.timestamp);
            const style = {
              "--span-depth": Math.min(depth, 8),
              "--span-offset": `${100 * offset / duration}%`,
              "--span-width": `${100 * span.duration_ms / duration}%`,
            } as CSSProperties;
            return <li key={key} style={style}>
              <button type="button" className="signal-span" aria-pressed={!!selectedSpan && key === traceSpanKey(selectedSpan)} onClick={() => onSelect(span)}>
                <span className="signal-span-name"><strong>{span.operation || span.span_id}</strong><span>{span.service}</span></span>
                <span className="signal-span-timing"><span className={`signal-span-bar${span.status === "error" ? " is-error" : ""}`} aria-hidden="true"><i /></span>
                  <span>{signalDuration(span.duration_ms)}{span.status === "error" && <span className="signal-span-error"> · Error</span>}</span>
                  <span className="sr-only">Starts at {signalDuration(offset)}</span>
                </span>
              </button>
            </li>;
          })}
        </ol>
        <SignalMore {...spans} />
        {selectedSpan && <SpanDetails span={selectedSpan} onCreateAlert={onCreateAlert} />}
      </>}
    </SignalResults>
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

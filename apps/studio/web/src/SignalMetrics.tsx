import { useState, type CSSProperties } from "react";
import { X } from "lucide-react";
import { PanelActions } from "./components/PanelActions";
import { PanelContentHeader } from "./components/PanelContentHeader";
import { Button } from "./components/ui/button";
import { PillPicker } from "./components/PillPicker";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "./components/ui/table";
import { SignalResults, SignalRowTitle } from "./SignalResults";
import { SignalTime } from "./SignalList";
import { metricKey, metricSegments, signalQuery } from "./signals.mjs";
import { useWindowedSignalRead } from "./signals-requests";
import type { MetricDescriptor, MetricResponse, SignalInvestigation, SignalWindow } from "./signals-types";

const types = {
  gauge: "Gauge", sum: "Sum", histogram: "Histogram", exponential_histogram: "Exponential histogram", summary: "Summary",
};
const average = { value: "avg", label: "Average" };
const sum = { value: "sum", label: "Sum" };
const rate = { value: "rate", label: "Rate per second" };
const percentiles = [95, 50, 99].map(p => ({ value: `p${p}`, label: `p${p}` }));

export function SignalMetrics({ items, selected, onOpen }: {
  items: MetricDescriptor[];
  selected: string;
  onOpen: (metric: MetricDescriptor) => void;
}) {
  return <Table surface="plain" className="signal-table" aria-label="Metrics">
    <TableHeader><TableRow><TableHead>Metric</TableHead><TableHead>Type</TableHead><TableHead>Unit</TableHead></TableRow></TableHeader>
    <TableBody>{items.map(metric => {
      const key = metricKey(metric);
      return <TableRow key={key} data-state={key === selected ? "selected" : undefined} onClick={() => onOpen(metric)}>
        <TableCell><SignalRowTitle title={metric.name} detail={metric.description} selected={key === selected} onOpen={() => onOpen(metric)} /></TableCell>
        <TableCell>{types[metric.type]}</TableCell>
        <TableCell className="wrap-anywhere">{metric.unit || "—"}</TableCell>
      </TableRow>;
    })}</TableBody>
  </Table>;
}

export function SignalMetricDetail({ base, metric, window, hours, service, initialFilters, onClose, onInvestigate }: {
  base: string;
  metric: MetricDescriptor;
  window: SignalWindow;
  hours?: number;
  service: string;
  initialFilters: { aggregation?: string; attribute?: string; attribute_value?: string; group_by?: string };
  onClose: () => void;
  onInvestigate: (input: SignalInvestigation) => void;
}) {
  const aggregates = metric.type === "gauge" ? [average, sum] : metric.type === "sum" ? [rate, sum] : percentiles;
  const [aggregation, setAggregation] = useState(aggregates.find(option => option.value === initialFilters.aggregation)?.value ?? aggregates[0].value);
  const [attribute, setAttribute] = useState(initialFilters.attribute ?? "");
  const [attributeValue, setAttributeValue] = useState<string | null>(initialFilters.attribute ? initialFilters.attribute_value ?? "" : null);
  const [groupBy, setGroupBy] = useState(metric.type === "summary" ? "" : initialFilters.group_by ?? "");
  const filters = {
    ...(hours == null ? window : { scope: window.scope, environment: window.environment }), name: metric.name, type: metric.type, unit: metric.unit, service, aggregation,
    attribute: attributeValue === null ? undefined : attribute, attribute_value: attributeValue ?? undefined, group_by: groupBy,
  };
  const data = useWindowedSignalRead<MetricResponse>(signalQuery(`${base}/metrics/series`, filters), hours);
  const result = data.data?.result;
  const shownWindow = data.data?.window ?? window;
  // Retain filter choices while a narrowed query is loading or needs a retry.
  const [knownAttributes, setKnownAttributes] = useState<MetricResponse["attributes"]>([]);
  const [lastResponse, setLastResponse] = useState<MetricResponse | null>(null);
  if (result && lastResponse !== result) {
    setLastResponse(result);
    if (attributeValue === null && result.attributes?.length) setKnownAttributes(result.attributes);
  }
  const attributeOptions = [...new Set([...knownAttributes.map(item => item.name), attribute, groupBy])].filter(Boolean).map(name => ({ value: name, label: name }));
  const values = [...new Set(knownAttributes.find(item => item.name === attribute)?.values ?? [])];
  if (attributeValue !== null && !values.includes(attributeValue)) values.push(attributeValue);
  const hasPoints = result?.series.some(series => series.points.some(point => Number.isFinite(point.value)));

  return <section className="signal-detail" aria-label="Metric details">
    <PanelContentHeader title={metric.name}
      actions={<PanelActions ariaLabel="Metric actions" items={[
        { label: "Close metric", icon: X, onClick: onClose },
      ]} />} />
    <p className="signal-context">{[types[metric.type], metric.unit].filter(Boolean).join(" · ")}</p>
    {metric.description && <p>{metric.description}</p>}
    <div className="signal-metric-controls">
      <PillPicker ariaLabel="Aggregation" value={aggregation} options={aggregates} onChange={setAggregation} />
      {(attributeOptions.length > 0 || attribute) && <PillPicker ariaLabel="Filter attribute" value={attribute}
        options={[{ value: "", label: "All attributes" }, ...attributeOptions]} onChange={value => { setAttribute(value); setAttributeValue(null); }} />}
      {attribute && <PillPicker ariaLabel="Attribute value" value={attributeValue === null ? "" : `value:${attributeValue}`}
        options={[{ value: "", label: "All values" }, ...values.map(value => ({ value: `value:${value}`, label: value || "Empty value" }))]}
        onChange={value => setAttributeValue(value ? value.slice(6) : null)} />}
      {metric.type !== "summary" && <PillPicker ariaLabel="Group by" value={groupBy}
        options={[{ value: "", label: "No grouping" }, { value: "service.name", label: "Service" }, ...attributeOptions.filter(item => item.value !== "service.name")]} onChange={setGroupBy} />}
    </div>
    <SignalResults loading={data.loading} error={data.error} refresh={data.refresh}
      empty={result && !hasPoints ? "No samples for this selection." : undefined}>
      {result && hasPoints && <MetricChart result={result} window={shownWindow} unit={metric.unit} perSecond={aggregation === "rate"} />}
    </SignalResults>
    {hasPoints && <Button className="self-start" size="sm" variant="outline" onClick={() => onInvestigate({ kind: "metric", evidence: { ...filters, ...shownWindow } })}>Investigate</Button>}
  </section>;
}

function MetricChart({ result, window, unit, perSecond }: { result: MetricResponse; window: SignalWindow; unit: string; perSecond: boolean }) {
  const [showValues, setShowValues] = useState(false);
  const series = result.series.map((line, index) => ({
    ...line,
    segments: metricSegments(line.points, result.step_seconds),
    dash: index < 5 ? undefined : index < 10 ? "6 3" : "2 3",
    style: { "--metric-color": `var(--chart-${index % 5 + 1})` } as CSSProperties,
  }));
  const plotted = series.flatMap(line => line.segments.flat());
  const values = plotted.map(point => point.value);
  if (!values.length) return null;
  const min = Math.min(...values);
  const max = Math.max(...values);
  const start = Math.min(Date.parse(window.start), ...plotted.map(point => point.time));
  const end = Math.max(Date.parse(window.end), ...plotted.map(point => point.time));
  const x = (time: number) => 3 + (time - start) / Math.max(1, end - start) * 394;
  const y = (value: number) => max === min ? 77 : 147 - (value - min) / (max - min) * 140;
  const format = (value: number) => Intl.NumberFormat(undefined, { maximumSignificantDigits: 6 }).format(value);
  const valueUnit = perSecond ? (unit ? `${unit}/s` : "per second") : unit;
  const showSeries = series.some(line => line.label);

  return <>
    <figure className="signal-chart" aria-label="Metric time series">
      <div className="signal-chart-scale"><span>{format(max)} {valueUnit}</span>{min !== max && <span>{format(min)} {valueUnit}</span>}</div>
      <div className="signal-chart-plot">
        <svg viewBox="0 0 400 154" preserveAspectRatio="none" aria-hidden="true">
          <path className="signal-chart-grid" d="M0 7H400 M0 77H400 M0 147H400" />
          {series.map((line, index) => <g key={line.label || index} style={line.style}>
            {line.segments.map((segment, segmentIndex) => segment.length === 1
              ? <circle key={segmentIndex} cx={x(segment[0].time)} cy={y(segment[0].value)} r="2.5" />
              : <polyline key={segmentIndex} points={segment.map(point => `${x(point.time)},${y(point.value)}`).join(" ")} strokeDasharray={line.dash} vectorEffect="non-scaling-stroke" />)}
          </g>)}
        </svg>
        <div className="signal-chart-time"><SignalTime value={window.start} /><SignalTime value={window.end} /></div>
      </div>
      {showSeries && <figcaption className="signal-chart-legend">{series.map((line, index) =>
        <span key={line.label || index} style={line.style}><svg viewBox="0 0 16 6" aria-hidden="true"><polyline points="0,3 16,3" strokeDasharray={line.dash} /></svg>{line.label || "All series"}</span>)}</figcaption>}
    </figure>
    <details className="signal-chart-values" onToggle={event => setShowValues(event.currentTarget.open)}>
      <summary>Chart values</summary>
      {showValues && <Table surface="plain" aria-label="Chart values">
        <TableHeader><TableRow>{showSeries && <TableHead>Series</TableHead>}<TableHead>Time</TableHead><TableHead>Value{valueUnit && ` (${valueUnit})`}</TableHead></TableRow></TableHeader>
        <TableBody>{series.flatMap((line, index) => line.points.map((point, pointIndex) =>
          <TableRow key={`${index}:${pointIndex}`}>{showSeries && <TableCell>{line.label || "All series"}</TableCell>}
            <TableCell><SignalTime value={point.timestamp} /></TableCell><TableCell>{Number.isFinite(point.value) ? format(point.value!) : "No sample"}</TableCell>
          </TableRow>))}</TableBody>
      </Table>}
    </details>
  </>;
}

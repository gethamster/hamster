import { Activity, CircleAlert, Radio } from "lucide-react";
import { Button } from "./components/ui/button";
import { Badge } from "./components/ui/badge";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "./components/ui/table";
import { signalDuration, signalKey, signalLabel } from "./signals.mjs";
import type { SignalRecord, SignalView } from "./signals-types";

export function SignalStatus({ value }: { value?: string }) {
  return value ? <Badge variant={value === "failed" ? "destructive" : "secondary"}>{signalLabel(value)}</Badge> : null;
}

export function SignalTime({ value }: { value?: string }) {
  return value ? <time dateTime={value} title={new Date(value).toLocaleString()}>{new Date(value).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit", second: "2-digit" })}</time> : <>—</>;
}

export function SignalList({ items, view, selected, onOpen }: {
  items: SignalRecord[]; view: SignalView; selected: string; onOpen: (id: string) => void;
}) {
  const inference = view === "inference";
  const Icon = inference ? Activity : view === "incidents" ? Radio : CircleAlert;
  return <Table surface="plain" className="signal-table" aria-label={signalLabel(view)}>
    <TableHeader><TableRow>
      <TableHead>{inference ? "Model" : view === "incidents" ? "Incident" : "Issue"}</TableHead>
      {(inference || view === "incidents") && <TableHead>Status</TableHead>}
      {inference && <><TableHead className="signal-extra-column">First token</TableHead><TableHead>Duration</TableHead></>}
      <TableHead className="signal-time-column">{view === "issues" ? "Last seen" : view === "incidents" ? "Opened" : "Time"}</TableHead>
    </TableRow></TableHeader>
    <TableBody>{items.map(item => {
      const key = signalKey(item);
      const title = inference ? item.model || item.service || "Inference" : item.summary || signalLabel(item.kind) || item.service || "Incident";
      return <TableRow key={key} data-state={selected === key ? "selected" : undefined} onClick={() => onOpen(key)}>
        <TableCell><Button variant="ghost" className="signal-row-title" onClick={event => { event.stopPropagation(); onOpen(key); }} aria-label={`Open ${title}`} aria-current={selected === key ? "true" : undefined}>
          <Icon size={17} aria-hidden="true" /><span><strong>{title}</strong><span>{[inference ? signalLabel(item.provider) : item.model || item.service, item.environment].filter(Boolean).join(" · ")}</span><span className="signal-mobile-time"><SignalTime value={item.timestamp || item.last_seen_at || item.opened_at} /></span></span>
        </Button></TableCell>
        {(inference || view === "incidents") && <TableCell><SignalStatus value={item.outcome || item.status} /></TableCell>}
        {inference && <><TableCell className="signal-extra-column signal-number">{signalDuration(item.first_token_ms)}</TableCell><TableCell className="signal-number">{signalDuration(item.duration_ms)}</TableCell></>}
        <TableCell className="signal-time-column"><SignalTime value={item.timestamp || item.last_seen_at || item.opened_at} /></TableCell>
      </TableRow>;
    })}</TableBody>
  </Table>;
}

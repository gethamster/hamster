import { SignalRowTitle } from "./SignalResults";
import { Badge } from "./components/ui/badge";
import { Table, TableHeader, TableBody, TableRow, TableHead, TableCell } from "./components/ui/table";
import { dateAndTime } from "./reader-dates.mjs";
import { evidenceTitle, signalDuration, signalKey, signalLabel } from "./signals.mjs";
import type { SignalRecord, LegacySignalView } from "./signals-types";

/** A span without a status (`unset`) says nothing about its outcome, so it has no badge. */
export function SignalStatus({ value }: { value?: string }) {
  return value && value !== "unset" ? <Badge variant={value === "failed" || value === "error" ? "destructive" : "secondary"}>{value === "ok" ? "OK" : signalLabel(value)}</Badge> : null;
}

export function SignalTime({ value }: { value?: string }) {
  return value ? <time dateTime={value} title={new Date(value).toLocaleString()}>{dateAndTime(value, undefined, undefined, { second: "2-digit" })}</time> : <>—</>;
}

export function SignalList({ items, view, selected, onOpen }: {
  items: SignalRecord[]; view: LegacySignalView; selected: string; onOpen: (id: string) => void;
}) {
  const inference = view === "inference";
  return <Table surface="plain" className="signal-table" aria-label={signalLabel(view)}>
    <TableHeader><TableRow>
      <TableHead>{inference ? "Model" : view === "incidents" ? "Incident" : "Issue"}</TableHead>
      {(inference || view === "incidents") && <TableHead>Status</TableHead>}
      {inference && <><TableHead className="signal-extra-column">First token</TableHead><TableHead>Duration</TableHead></>}
      <TableHead className="signal-time-column">{view === "issues" ? "Last seen" : view === "incidents" ? "Opened" : "Time"}</TableHead>
    </TableRow></TableHeader>
    <TableBody>{items.map(item => {
      const key = signalKey(item);
      const evidenceLabel = inference ? "" : evidenceTitle(item);
      const title = inference ? item.model || item.service || "Inference" : item.summary || evidenceLabel || signalLabel(item.kind) || item.service || "Incident";
      const detailService = inference ? signalLabel(item.provider) : item.model || item.service;

      const servicePrefix = `${item.service}: `;
      const repeatsService = view === "incidents" && item.evidence && "product" in item.evidence
        && item.service && detailService === item.service && title === evidenceLabel && title.startsWith(servicePrefix);
      const target = repeatsService ? title.slice(servicePrefix.length) : undefined;

      return <TableRow key={key} data-state={selected === key ? "selected" : undefined} onClick={() => onOpen(key)}>
        <TableCell><SignalRowTitle title={title} displayTitle={target?.trim() ? target : undefined}
          detail={[detailService, item.environment].filter(Boolean).join(" · ")}
          selected={selected === key} onOpen={() => onOpen(key)}
          mobile={<SignalTime value={item.timestamp || item.last_seen_at || item.opened_at} />} /></TableCell>
        {(inference || view === "incidents") && <TableCell><SignalStatus value={item.outcome || item.status} /></TableCell>}
        {inference && <><TableCell className="signal-extra-column signal-number">{signalDuration(item.first_token_ms)}</TableCell><TableCell className="signal-number">{signalDuration(item.duration_ms)}</TableCell></>}
        <TableCell className="signal-time-column"><SignalTime value={item.timestamp || item.last_seen_at || item.opened_at} /></TableCell>
      </TableRow>;
    })}</TableBody>
  </Table>;
}

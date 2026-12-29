import { X } from 'lucide-react';
import { PanelActions } from './components/PanelActions';
import { PanelContentHeader } from './components/PanelContentHeader';
import { Button } from './components/ui/button';
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from './components/ui/table';
import { SignalTime } from './SignalList';
import { SignalRowTitle } from './SignalResults';
import type { AlertInput } from './alert-settings';

export type SignalError = {
  event_id: string;
  component: string;
  operation: string;
  error_code: string;
  message: string;
  count: number;
  first_seen: string;
  last_seen: string;
  scope: string;
  environment: string;
  trace_id?: string;
};

/** The message may be empty; every error has a code. */
const errorTitle = (item: SignalError) => item.message || item.error_code;

export function SignalErrors({ items, selected, onOpen }: {
  items: SignalError[];
  selected: string;
  onOpen: (item: SignalError) => void;
}) {
  return <Table surface="plain" className="signal-table" aria-label="Errors">
    <TableHeader><TableRow><TableHead>Error</TableHead><TableHead>Count</TableHead><TableHead className="signal-time-column">Last seen</TableHead></TableRow></TableHeader>
    <TableBody>{items.map(item => <TableRow key={item.event_id} data-state={item.event_id === selected ? 'selected' : undefined} onClick={() => onOpen(item)}>
      <TableCell><SignalRowTitle title={errorTitle(item)} detail={[item.component, item.environment].filter(Boolean).join(' · ')}
        selected={item.event_id === selected} onOpen={() => onOpen(item)} mobile={<SignalTime value={item.last_seen} />} /></TableCell>
      <TableCell className="signal-number">{item.count}</TableCell>
      <TableCell className="signal-time-column"><SignalTime value={item.last_seen} /></TableCell>
    </TableRow>)}</TableBody>
  </Table>;
}

export function SignalErrorDetail({ item, project, onClose, alertScope, onCreateAlert, detailRef }: {
  item: SignalError;
  project: string;
  onClose: () => void;
  /** The records this member's alerts count here; none when they cannot add one. */
  alertScope?: string;
  onCreateAlert: (input: AlertInput) => void;
  detailRef?: (element: HTMLElement | null) => void;
}) {
  const canAlert = !!item.message && !!item.component && !!item.environment && item.scope === alertScope;
  const context = [item.component, item.environment].filter(Boolean).join(' · ');
  return <section className="signal-detail" aria-label="Error details" tabIndex={-1} ref={detailRef}>
    <PanelContentHeader title={errorTitle(item)} actions={<PanelActions ariaLabel="Error actions" items={[
      { label: 'Close error', icon: X, onClick: onClose },
    ]} />} />
    {context && <p className="signal-context">{context}</p>}
    {canAlert && <Button variant="outline" size="sm" className="self-start" onClick={() => onCreateAlert({
      name: item.message.slice(0, 120), projectId: project, environment: item.environment, service: item.component,
      kind: 'log_count', message: item.message, threshold: 0, windowSeconds: 60, durationSeconds: 0, enabled: true,
    })}>Create alert</Button>}
    <dl className="signal-properties">
      <div><dt>Operation</dt><dd>{item.operation}</dd></div>
      <div><dt>Error code</dt><dd>{item.error_code}</dd></div>
      <div><dt>Count</dt><dd>{item.count}</dd></div>
      <div><dt>First seen</dt><dd><SignalTime value={item.first_seen} /></dd></div>
      <div><dt>Last seen</dt><dd><SignalTime value={item.last_seen} /></dd></div>
    </dl>
  </section>;
}

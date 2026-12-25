import { useMemo, useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import { isTransientError, request } from '@/api';
import { useAuth } from '@/auth/AuthBoundary';
import { settingsQueryKey } from '@/workspace-query-keys.mjs';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Table, TableBody, TableCell, TableFooter, TableHead, TableHeader, TableRow } from '@/components/ui/table';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { PillPicker } from '@/components/PillPicker';
import { SettingsSection, SettingsStatus } from '@/components/SettingsSection';
import { LoadingPulse } from '@/components/LoadingPulse';
import { isAccessRefusal, userMessage } from '../api-errors.mjs';
import { hours, tokens } from '../work-summary-text.mjs';
import { previousMonth, projected, usd } from './usage-format.mjs';
import { threadUrl } from '../navigation.mjs';

type Amounts = { billedUsd: number; modelUsd: number; sandboxUsd: number; tokens: number; sandboxSeconds: number };
type Named = Amounts & { id: string; name: string };
type Thread = Amounts & { id: string; title: string; projectName: string; memberName: string; running?: boolean };
type DecisionAmounts = { calls: number; inputTokens: number; costUsd: number; unpricedCalls: number };
/** The chat bot's decision-model calls (`team_work/usage.rs` `decision_report`). */
type Decisions = DecisionAmounts & { projects: (DecisionAmounts & { id: string; name: string })[] };
/** `team_work/usage.rs` `report`, or `{billed: false}` on an instance Hamster does not bill. */
type Usage = { billed: false; decisions?: Decisions } | {
  billed: true; month: string; threadCount?: number; total: Amounts;
  /** Threads whose environment still runs, in all of them and not only the listed ones. An older server leaves it out. */
  runningCount?: number;
  /** Whether the account site charges delivery sandbox time yet; until then it is estimated but not on the bill. */
  sandboxCharging?: boolean;
  /** False when Studio could not read the account site's current prices and used its built-in ones. */
  sandboxPricesCurrent?: boolean;
  projects: Named[]; members: Named[]; threads: Thread[]; accountSite?: string; decisions?: Decisions;
};
type Group = 'threads' | 'projects' | 'members';

const GROUPS = [
  { value: 'threads', label: 'Threads' },
  { value: 'projects', label: 'Projects' },
  { value: 'members', label: 'Members' },
];
const num = 'text-right whitespace-nowrap tabular-nums';
const thisMonth = () => new Date().toISOString().slice(0, 7);
const monthName = (month: string) =>
  new Date(`${month}-01T00:00:00Z`).toLocaleString(undefined, { month: 'long', year: 'numeric', calendar: 'gregory', timeZone: 'UTC' });

function usageUrl(orgId: string, month: string) {
  return `/api/v1/admin/organizations/${encodeURIComponent(orgId)}/usage?month=${encodeURIComponent(month)}`;
}

/** Model and environment cells, then the row's cost. */
function AmountCells({ amounts, strong }: { amounts: Amounts; strong?: boolean }) {
  return <>
    <TableCell className={num} title={amounts.tokens ? `${tokens(amounts.tokens)} tokens` : undefined}>{usd(amounts.modelUsd)}</TableCell>
    <TableCell className={num} title={amounts.sandboxSeconds ? hours(amounts.sandboxSeconds) : undefined}>{usd(amounts.sandboxUsd)}</TableCell>
    <TableCell className={`${num} ${strong ? 'font-medium' : ''}`}>{usd(amounts.billedUsd)}</TableCell>
  </>;
}

function AmountHeads() {
  return <><TableHead className={num}>Models</TableHead><TableHead className={num}>Environments</TableHead><TableHead className={num}>Cost</TableHead></>;
}

function Stat({ label, value, detail }: { label: string; value: ReactNode; detail?: ReactNode }) {
  return <div className="rounded-lg border p-3">
    <dt className="text-xs text-muted-foreground">{label}</dt>
    <dd className="mt-1 text-lg font-medium tabular-nums">{value}</dd>
    {detail && <dd className="text-xs text-muted-foreground">{detail}</dd>}
  </div>;
}

function Breakdown({ usage, group }: { usage: Extract<Usage, { billed: true }>; group: Group }) {
  if (group === 'threads') return <Table surface="plain" className="min-w-192" aria-label="Cost by thread">
    <TableHeader><TableRow><TableHead>Thread</TableHead><TableHead>Project</TableHead><TableHead>Started by</TableHead><AmountHeads /></TableRow></TableHeader>
    <TableBody>{usage.threads.map(thread => <TableRow key={thread.id}>
      <TableCell className="max-w-72">
        <div className="flex items-center gap-2">
          <a className="truncate underline-offset-4 hover:underline" href={threadUrl({ thread: thread.id })} title={thread.title}>{thread.title}</a>
          {thread.running && <Badge>Running</Badge>}
        </div>
      </TableCell>
      <TableCell className="text-muted-foreground">{thread.projectName}</TableCell>
      <TableCell className="text-muted-foreground">{thread.memberName}</TableCell>
      <AmountCells amounts={thread} />
    </TableRow>)}</TableBody>
  </Table>;
  const rows = group === 'projects' ? usage.projects : usage.members;
  return <Table surface="plain" className="min-w-128" aria-label={group === 'projects' ? 'Cost by project' : 'Cost by member'}>
    <TableHeader><TableRow><TableHead>{group === 'projects' ? 'Project' : 'Member'}</TableHead><AmountHeads /></TableRow></TableHeader>
    <TableBody>{rows.map(row => <TableRow key={row.id}><TableCell>{row.name}</TableCell><AmountCells amounts={row} /></TableRow>)}</TableBody>
    {rows.length > 1 && <TableFooter><TableRow><TableCell>Total</TableCell><AmountCells amounts={usage.total} strong /></TableRow></TableFooter>}
  </Table>;
}

/** The chat bot's decision calls in the month, in total and by project, next to thread costs. */
function DecisionsSection({ decisions }: { decisions?: Decisions }) {
  if (!decisions?.calls) return null;
  const cost = (row: DecisionAmounts) => row.calls === row.unpricedCalls ? '—' : usd(row.costUsd);
  return <SettingsSection label="Decisions"
    description={<>Calls the chat bot made to a decision model to choose whether to answer. Cost is what the provider reported for each call.</>}>
    <Table surface="plain" className="min-w-128" aria-label="Decisions by project">
      <TableHeader><TableRow><TableHead>Project</TableHead><TableHead className={num}>Calls</TableHead><TableHead className={num}>Input tokens</TableHead><TableHead className={num}>Cost</TableHead></TableRow></TableHeader>
      <TableBody>{decisions.projects.map(row => <TableRow key={row.id}>
        <TableCell>{row.name}</TableCell><TableCell className={num}>{row.calls}</TableCell>
        <TableCell className={num}>{tokens(row.inputTokens)}</TableCell><TableCell className={num}>{cost(row)}</TableCell>
      </TableRow>)}</TableBody>
      <TableFooter><TableRow>
        <TableCell>Total</TableCell><TableCell className={num}>{decisions.calls}</TableCell>
        <TableCell className={num}>{tokens(decisions.inputTokens)}</TableCell><TableCell className={`${num} font-medium`}>{cost(decisions)}</TableCell>
      </TableRow></TableFooter>
    </Table>
  </SettingsSection>;
}

/** What the organization's threads added to the Hamster bill in one month, for administrators. */
export function UsagePage({ orgId }: { orgId: string }) {
  const { session } = useAuth();
  const userId = session.user.id;
  const [month, setMonth] = useState(thisMonth);
  const [group, setGroup] = useState<Group>('threads');
  const monthKey = useMemo(() => settingsQueryKey(orgId, '', userId, 'usage', month), [orgId, userId, month]);

  const monthQuery = useQuery<Usage>({
    queryKey: monthKey,
    queryFn: ({ signal }) => request<Usage>(usageUrl(orgId, month), { signal }),
    staleTime: 60_000,
    retry: false,
    placeholderData: (previousData, previousQuery) =>
      previousQuery?.queryKey[1] === orgId && previousQuery?.queryKey[3] === userId
        ? previousData
        : undefined,
  });

  // The month before the one on screen, for comparison; the page works without it. A picked month's
  // own comparison is read while it loads, so it is ready when the month arrives.
  const shown = monthQuery.data?.billed ? monthQuery.data.month : month;
  const comparison = (of: string) => ({
    queryKey: settingsQueryKey(orgId, '', userId, 'usage', previousMonth(of)),
    queryFn: ({ signal }: { signal: AbortSignal }) => request<Usage>(usageUrl(orgId, previousMonth(of)), { signal }),
    staleTime: 60_000,
    retry: false,
  });
  const prevMonthQuery = useQuery<Usage>(comparison(shown));
  useQuery<Usage>(comparison(month));

  const refused = !!monthQuery.error && isAccessRefusal(monthQuery.error);
  const error = !monthQuery.isFetching && monthQuery.error ? userMessage(monthQuery.error) : '';
  const retryable = !monthQuery.isFetching && monthQuery.error && !refused ? isTransientError(monthQuery.error) : false;
  const usage = refused || error ? null : (monthQuery.data ?? null);
  const before = prevMonthQuery.data?.billed ? prevMonthQuery.data.total.billedUsd : null;

  const picker = <>
    <Label htmlFor="usage-month" className="text-sm font-normal">UTC</Label>
    <Input id="usage-month" type="month" aria-label="Month (UTC)" value={month} max={thisMonth()}
      onChange={event => event.target.value && setMonth(event.target.value)} className="w-44" />
  </>;
  return <section className="grid min-w-0 gap-5">
    <PanelContentHeader title="Usage" actions={picker} />
    {error && <div role="alert"><SettingsStatus label={error} action={retryable && <Button size="sm" variant="secondary" onClick={() => void monthQuery.refetch()}>Try again</Button>} /></div>}
    {!usage && !error && <LoadingPulse label="Loading usage…" />}
    {usage && !usage.billed && <SettingsStatus label="This instance is not billed by Hamster, so it shows no costs." />}
    {usage?.billed && <Billed usage={usage} before={before} group={group} setGroup={setGroup} />}
    {usage && <DecisionsSection decisions={usage.decisions} />}
  </section>;
}

function Billed({ usage, before, group, setGroup }: {
  usage: Extract<Usage, { billed: true }>; before: number | null; group: Group; setGroup: (group: Group) => void;
}) {
  const total = usage.total.billedUsd;
  const forecast = projected(total, usage.month);
  // "Now" belongs to this month's bill: a past month's count leaves out what started since.
  const running = usage.month !== thisMonth() ? 0 : usage.runningCount ?? usage.threads.filter(thread => thread.running).length;
  const capped = (usage.threadCount ?? 0) > usage.threads.length;
  const notCharged = usage.sandboxCharging === false;
  return <>
    <SettingsSection>
      <dl className="grid grid-cols-[repeat(auto-fit,minmax(10rem,1fr))] gap-3">
        <Stat label={monthName(usage.month)} value={usd(total)}
          detail={`models ${usd(usage.total.modelUsd)} · environments ${usd(usage.total.sandboxUsd)}${notCharged ? ' (not charged yet)' : ''}`} />
        {forecast !== null && <Stat label="At this rate, by month end" value={usd(forecast)} />}
        {before !== null && <Stat label={monthName(previousMonth(usage.month))} value={usd(before)} />}
        {running > 0 && <Stat label="Environments running now" value={running} detail="Their cost grows until they pause." />}
      </dl>
      <p className="m-0 text-xs text-muted-foreground">Estimated model and environment costs. Billing has the exact amounts and balance.{notCharged && ' Environment time is not charged yet, so it is not in the total.'}{usage.sandboxPricesCurrent === false && ' Current environment prices are unavailable, so environment costs use the last known prices.'}</p>
      {usage.accountSite && <Button variant="outline" size="sm" className="mt-3 w-fit" render={<a href={usage.accountSite} target="_blank" rel="noreferrer" />} nativeButton={false}>Open billing</Button>}
    </SettingsSection>
    {total > 0 || usage.total.sandboxUsd > 0
      ? <SettingsSection label={group === 'threads' && capped ? `Top ${usage.threads.length} of ${usage.threadCount} threads` : undefined}
          actions={<PillPicker ariaLabel="Group by" value={group} onChange={value => setGroup(value as Group)} options={GROUPS} />}>
          <Breakdown usage={usage} group={group} />
        </SettingsSection>
      : <SettingsStatus label={`No billed use in ${monthName(usage.month)}.`} />}
  </>;
}

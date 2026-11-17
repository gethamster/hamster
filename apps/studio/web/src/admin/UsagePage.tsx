import { useEffect, useState, type ReactNode } from 'react';
import { Folder, MessagesSquare, UserRound } from 'lucide-react';
import { request } from '@/api';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { PanelContentHeader } from '@/components/PanelContentHeader';
import { SettingsSection, SettingsStatus } from '@/components/SettingsSection';
import { DividedList } from '@/components/DividedList';
import { DetailRow } from '@/components/DetailRow';
import { LoadingPulse } from '@/components/LoadingPulse';
import { userMessage } from '../api-errors.mjs';
import { hours, money, tokens } from '../work-summary-text.mjs';

type Amounts = { billedUsd: number; modelUsd: number; sandboxUsd: number; tokens: number; sandboxSeconds: number };
type Named = Amounts & { id: string; name: string };
type Thread = Amounts & { id: string; title: string; projectName: string; memberName: string };
/** `team_work/usage.rs` `report`, or `{billed: false}` on an instance Hamster does not bill. */
type Usage = { billed: false } | { billed: true; month: string; total: Amounts; projects: Named[]; members: Named[]; threads: Thread[]; accountSite?: string };

const breakdown = (a: Amounts) => [
  a.tokens > 0 && `models ${money(a.modelUsd)} (${tokens(a.tokens)} tokens)`,
  a.sandboxSeconds > 0 && `environments ${money(a.sandboxUsd)} (${hours(a.sandboxSeconds)})`,
].filter(Boolean).join(' · ');

function Rows({ label, icon, rows }: { label: string; icon: ReactNode; rows: { id: string; title: string; detail: string; amounts: Amounts }[] }) {
  if (!rows.length) return null;
  return <SettingsSection label={label}>
    <DividedList card>{rows.map(row => <DetailRow key={row.id} icon={icon}
      title={<>{row.title} · {money(row.amounts.billedUsd)}</>}
      meta={[row.detail, breakdown(row.amounts)].filter(Boolean).join(' · ')} />)}</DividedList>
  </SettingsSection>;
}

/** What the organization's threads added to the Hamster bill in one month, for administrators. */
export function UsagePage({ orgId }: { orgId: string }) {
  const [month, setMonth] = useState(() => new Date().toISOString().slice(0, 7));
  const [usage, setUsage] = useState<Usage | null>(null);
  const [error, setError] = useState('');
  useEffect(() => {
    const controller = new AbortController();
    setUsage(null);
    setError('');
    request<Usage>(`/api/v1/admin/organizations/${encodeURIComponent(orgId)}/usage?month=${encodeURIComponent(month)}`, { signal: controller.signal })
      .then(setUsage)
      .catch(cause => { if (!controller.signal.aborted) setError(userMessage(cause)); });
    return () => controller.abort();
  }, [orgId, month]);
  const icon = { project: <Folder size={16} />, member: <UserRound size={16} />, thread: <MessagesSquare size={16} /> };
  return <>
    <PanelContentHeader title="Usage" />
    <SettingsSection label="Month" description="Estimates of what this organization's threads added to the Hamster bill: hosted model calls and thread environments. The Billing page on the account site has the exact amounts.">
      <Input id="usage-month" type="month" aria-label="Month" value={month} max={new Date().toISOString().slice(0, 7)} onChange={event => event.target.value && setMonth(event.target.value)} className="w-48" />
    </SettingsSection>
    {error && <SettingsStatus label={error} />}
    {!usage && !error && <LoadingPulse label="Loading usage…" />}
    {usage && !usage.billed && <SettingsStatus label="This instance is not billed by Hamster, so it shows no costs." />}
    {usage?.billed && <>
      {usage.total.billedUsd > 0
        ? <SettingsStatus label={`Estimated bill for ${usage.month}: ${money(usage.total.billedUsd)}`} description={breakdown(usage.total)} />
        : <SettingsStatus label={`No billed use in ${usage.month}.`} />}
      {usage.accountSite && <SettingsSection label="Balance" description="Your balance, auto top-up and monthly limit are on the account site. Open your organization there, then open Billing.">
        <Button variant="outline" size="sm" className="w-fit" render={<a href={usage.accountSite} target="_blank" rel="noreferrer" />} nativeButton={false}>Open the account site</Button>
      </SettingsSection>}
      <Rows label="Projects" icon={icon.project} rows={usage.projects.map(p => ({ id: p.id, title: p.name, detail: '', amounts: p }))} />
      <Rows label="Members" icon={icon.member} rows={usage.members.map(m => ({ id: m.id, title: m.name, detail: 'threads they started', amounts: m }))} />
      <Rows label="Most expensive threads" icon={icon.thread} rows={usage.threads.map(t => ({ id: t.id, title: t.title, detail: `${t.projectName} · ${t.memberName}`, amounts: t }))} />
    </>}
  </>;
}

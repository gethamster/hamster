import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Button } from './components/ui/button';
import { ConfirmInline } from './components/ConfirmInline';
import { DetailRow } from './components/DetailRow';
import { DividedList } from './components/DividedList';
import { SettingsSection, SettingsStatus } from './components/SettingsSection';
import { disconnectSlackAccounts, loadSlackAccounts, type SlackAccount } from './chat';
import { PRODUCT_NAME } from './product-name.mjs';
import { shortDate } from './reader-dates.mjs';
import { runAction } from './run-action';
import { userMessage } from './api-errors.mjs';
import { settingsQueryKey } from './workspace-query-keys.mjs';

const nameOf = (account: SlackAccount) => account.name ?? account.userId;

/** Every Slack account linked to the signed-in member, each of which acts as them in Slack. They can
 * disconnect one or all of them. Shows nothing while none is linked. */
export function SlackAccounts({ orgId, userId, onChanged }: { orgId: string; userId: string; onChanged?: () => void }) {
  const queryClient = useQueryClient();
  const queryKey = settingsQueryKey(orgId, '', userId, 'slack-accounts');
  const { data: accounts, error } = useQuery({ queryKey, retry: false, queryFn: ({ signal }) => loadSlackAccounts(orgId, signal) });
  /** The link waiting for a yes: one link's id, or every link. */
  const [asking, setAsking] = useState<string | 'all' | null>(null);
  const [busy, setBusy] = useState(false);
  const heading = useRef<HTMLDivElement>(null);
  const opener = useRef<HTMLButtonElement | null>(null);
  const restore = useRef(false);

  // Cancel returns focus to the button that asked; a finished disconnect moves it to the section, because
  // that button is gone.
  useEffect(() => {
    if (asking !== null || !restore.current) return;
    restore.current = false;
    (opener.current?.isConnected ? opener.current : heading.current)?.focus();
  }, [asking, accounts]);

  const ask = (what: string, button: HTMLButtonElement) => { opener.current = button; setAsking(what); };
  const close = () => { restore.current = true; setAsking(null); };
  async function disconnect(link?: string) {
    setBusy(true);
    await runAction(async () => {
      queryClient.setQueryData(queryKey, await disconnectSlackAccounts(orgId, link));
      close();
      onChanged?.();
    }, { toastId: 'agents:slack-disconnect' });
    setBusy(false);
  }

  if (error && !accounts) return <SettingsStatus label={userMessage(error)} />;
  if (!accounts?.length) return null;
  const allConsequence = `${PRODUCT_NAME} stops answering as you in Slack, and work started from Slack stops. To use ${PRODUCT_NAME} in Slack again, you link it again.`;
  const oneConsequence = `This Slack account can no longer use ${PRODUCT_NAME} as you, and work started from it stops. To use it again, you link it again.`;
  return <div ref={heading} tabIndex={-1} className="outline-none">
    <SettingsSection label="Linked Slack accounts" description={`Each of these can ask, comment and approve in Slack as you. If you don’t know one, disconnect it.`}
      actions={accounts.length > 1 && <Button type="button" variant="ghost" size="sm" disabled={busy} onClick={event => ask('all', event.currentTarget)}>Disconnect all</Button>}>
      {asking === 'all' && <div className="rounded-panel border border-destructive/40 bg-surface-control p-4">
        <ConfirmInline label="Disconnect all Slack accounts" message={`Disconnect all ${accounts.length} Slack accounts? ${allConsequence}`}
          confirmLabel="Disconnect all" busy={busy} onCancel={close} onConfirm={() => void disconnect()} />
      </div>}
      <DividedList card>{accounts.map(account => <DetailRow key={account.id} title={nameOf(account)}
        meta={[account.name && `Slack user ${account.userId}`, `Linked ${shortDate(account.linkedAt)}`].filter(Boolean).join(' · ')}
        actions={<Button type="button" variant="ghost" size="sm" disabled={busy} aria-label={`Disconnect ${nameOf(account)}`} onClick={event => ask(account.id, event.currentTarget)}>Disconnect</Button>}
        panel={asking === account.id && <ConfirmInline label={`Disconnect ${nameOf(account)}`} message={`Disconnect ${nameOf(account)}? ${oneConsequence}`}
          confirmLabel="Disconnect" busy={busy} onCancel={close} onConfirm={() => void disconnect(account.id)} />} />)}</DividedList>
    </SettingsSection>
  </div>;
}

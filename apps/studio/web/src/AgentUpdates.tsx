import { useEffect, useRef, useState } from 'react';
import { Bell } from 'lucide-react';
import { Button } from './components/ui/button';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { StatusRegion } from './components/StatusRegion';
import { loadUpdates, sendUpdatesTest, type UpdatesState } from './agent-connections';
import { testable, testOutcome, updatesLast, updatesSummary } from './updates-status.mjs';
import { userMessage } from './api-errors.mjs';

/** Personal notification destinations, their delivery state, and Send test. */
export function AgentUpdates({ orgId }: { orgId: string }) {
  const [state, setState] = useState<UpdatesState | null>(null);
  const [busy, setBusy] = useState(false);
  const [outcome, setOutcome] = useState<{ ok: boolean; text: string } | null>(null);
  const mounted = useRef(false);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    loadUpdates(orgId, controller.signal).then(next => { if (mounted.current) setState(next); }).catch(() => undefined);
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId]);

  async function test() {
    setBusy(true); setOutcome(null);
    try {
      const result = await sendUpdatesTest(orgId);
      if (!mounted.current) return;
      setOutcome(testOutcome(result));
      setState(await loadUpdates(orgId));
    } catch (failure) {
      if (mounted.current) setOutcome({ ok: false, text: userMessage(failure) });
    } finally { if (mounted.current) setBusy(false); }
  }

  if (!state) return null;
  const last = updatesLast(state);
  return <DividedList card>
    <DetailRow icon={<Bell size={16} />} title={updatesSummary(state)}
      meta={last || (!state.declined ? 'Ask your connected agent to set up notifications for teammate messages and work progress.' : undefined)}
      actions={testable(state) && <Button variant="secondary" size="sm" disabled={busy} onClick={() => void test()}>{busy ? 'Sending…' : 'Send test'}</Button>}>
      {outcome && <StatusRegion className={outcome.ok ? 'text-muted-foreground' : 'text-destructive'}>{outcome.text}</StatusRegion>}
    </DetailRow>
  </DividedList>;
}

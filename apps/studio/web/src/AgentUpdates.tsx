import { useEffect, useRef, useState } from 'react';
import { Bell } from 'lucide-react';
import { Button } from './components/ui/button';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { StatusRegion } from './components/StatusRegion';
import { loadUpdates, sendUpdatesTest, type UpdatesState } from './agent-connections';
import { testable, testOutcome, updatesLast, updatesSummary } from './updates-status.mjs';
import { reloadWarning } from './admin/AdminControls';
import { toast } from './components/ui/sonner';
import { failedReadOutcome, userMessage } from './api-errors.mjs';

/** Personal notification destinations, their delivery state, and Send test. */
export function AgentUpdates({ orgId, change }: { orgId: string; change?: { orgId: string; state?: UpdatesState } }) {
  const [state, setState] = useState<UpdatesState | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const generation = useRef(0);
  const shown = useRef(false);
  const shownOrg = useRef(orgId);
  shown.current = state !== null;
  const [outcome, setOutcome] = useState<{ ok: boolean; text: string } | null>(null);
  const mounted = useRef(false);

  useEffect(() => {
    mounted.current = true;
    const current = ++generation.current;
    const controller = new AbortController();
    setOutcome(null); setBusy(false); setError('');
    const hasState = shownOrg.current === orgId && shown.current;
    if (shownOrg.current !== orgId) { setState(null); shownOrg.current = orgId; }
    if (change?.orgId === orgId && change.state) { setState(change.state); toast.dismiss('agents:updates-reload'); }
    else {
      loadUpdates(orgId, controller.signal).then(next => {
        if (mounted.current && !controller.signal.aborted && current === generation.current) { setState(next); toast.dismiss('agents:updates-reload'); }
      }).catch(failure => {
        if (!mounted.current || controller.signal.aborted || current !== generation.current) return;
        const outcome = failedReadOutcome(failure, { shown: hasState, started: change?.orgId === orgId });
        if (outcome === 'toast') reloadWarning('notification status', 'agents:updates-reload', failure);
        else if (outcome !== 'silent') { setState(null); setError(userMessage(failure)); }
      });
    }
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId, change]);

  async function test() {
    const current = generation.current;
    setBusy(true); setOutcome(null);
    try {
      const result = await sendUpdatesTest(orgId);
      if (!mounted.current || current !== generation.current) return;
      setOutcome(testOutcome(result));
      const next = await loadUpdates(orgId);
      if (mounted.current && current === generation.current) setState(next);
    } catch (failure) {
      if (mounted.current && current === generation.current) setOutcome({ ok: false, text: userMessage(failure) });
    } finally { if (mounted.current && current === generation.current) setBusy(false); }
  }

  if (!state) return error ? <p role="alert" className="text-sm text-destructive">{error}</p> : null;
  const last = updatesLast(state);
  return <DividedList card>
    <DetailRow icon={<Bell size={16} />} title={updatesSummary(state)}
      meta={last || (!state.declined && !state.destinations?.length ? 'Ask your agent to set up notifications.' : undefined)}
      actions={testable(state) && <Button variant="secondary" size="sm" disabled={busy} onClick={() => void test()}>{busy ? 'Sending…' : 'Send test'}</Button>}>
      {outcome && <StatusRegion className={outcome.ok ? 'text-muted-foreground' : 'text-destructive'}>{outcome.text}</StatusRegion>}
    </DetailRow>
  </DividedList>;
}

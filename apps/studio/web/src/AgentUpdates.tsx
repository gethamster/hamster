import { useEffect, useRef, useState } from 'react';
import { Bell, Check, Copy } from 'lucide-react';
import { Button } from './components/ui/button';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { StatusRegion } from './components/StatusRegion';
import { loadUpdates, sendUpdatesTest, type UpdatesState } from './agent-connections';
import { testable, testOutcome, updatesLast, updatesSummary } from './updates-status.mjs';
import { reloadWarning } from './admin/AdminControls';
import { toast } from './components/ui/sonner';
import { failedReadOutcome, userMessage } from './api-errors.mjs';
import { PRODUCT_NAME } from './product-name.mjs';
import { runAction } from './run-action';

const UPDATES_PROMPT = `Set up ${PRODUCT_NAME} updates so teammates’ messages and work updates reach me.`;

function targetsUpdatesSection() {
  if (typeof window === 'undefined') return false;
  const query = window.location.hash.split('?')[1] ?? '';
  return new URLSearchParams(query).get('section') === 'updates';
}

/** Personal notification destinations, their delivery state, and Send test. */
export function AgentUpdates({
  orgId,
  hasConnectedAgent = false,
  change,
}: {
  orgId: string;
  hasConnectedAgent?: boolean;
  change?: { orgId: string; state?: UpdatesState };
}) {
  const [state, setState] = useState<UpdatesState | null>(null);
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState('');
  const sectionRef = useRef<HTMLDivElement>(null);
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

  useEffect(() => {
    if (!state || !targetsUpdatesSection()) return;
    sectionRef.current?.scrollIntoView({ behavior: 'smooth', block: 'center' });
  }, [state]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1800);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function copyPrompt() {
    const result = await runAction(() => navigator.clipboard.writeText(UPDATES_PROMPT), {
      toastId: 'agents:copy-updates-prompt',
      describe: () => `${PRODUCT_NAME} cannot copy the prompt. Select it and copy it.`,
    });
    if (result === 'ok') setCopied(true);
  }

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
  const needsSetup = !state.declined && !(state.destinations?.length);
  const setupGuidance = needsSetup ? (
    <div className="grid gap-3 pt-1 text-sm" data-testid="updates-setup-guide">
      <p className="m-0 leading-relaxed text-muted-foreground">
        Updates deliver teammates’ messages, questions, decisions waiting, and work progress to you — through your agent’s receiver (MCP events or a webhook) or Slack direct messages.
      </p>
      {!hasConnectedAgent && (
        <p className="m-0 text-xs leading-relaxed text-muted-foreground">
          1. Connect your agent above first. Right after sign-in, your agent asks where updates should reach you.
        </p>
      )}
      <div className="grid gap-1.5">
        <p className="m-0 text-xs text-muted-foreground">
          {hasConnectedAgent
            ? 'Paste this into your agent to choose a destination and run a test:'
            : '2. Or paste this into your agent anytime to choose a destination and run a test:'}
        </p>
        <div className="flex items-start justify-between gap-2 rounded-lg border border-border bg-muted/40 px-3 py-2.5">
          <p className="m-0 min-w-0 flex-1 select-all font-mono text-xs leading-relaxed text-foreground break-words" data-testid="updates-prompt-text">
            {UPDATES_PROMPT}
          </p>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            className="shrink-0 text-muted-foreground hover:text-foreground"
            aria-label={copied ? 'Updates prompt copied' : 'Copy updates prompt'}
            title={copied ? 'Copied' : 'Copy prompt'}
            onClick={() => void copyPrompt()}
          >
            {copied ? (
              <Check size={15} aria-hidden="true" className="text-emerald-600 dark:text-emerald-400" />
            ) : (
              <Copy size={15} aria-hidden="true" />
            )}
          </Button>
        </div>
      </div>
    </div>
  ) : undefined;

  return <div ref={sectionRef} id="agent-updates">
    <DividedList card>
      <DetailRow icon={<Bell size={16} />} title={updatesSummary(state)}
        meta={last || (needsSetup ? 'Choose where teammates’ messages and work updates reach you.' : undefined)}
        actions={testable(state) && <Button variant="secondary" size="sm" disabled={busy} onClick={() => void test()}>{busy ? 'Sending…' : 'Send test'}</Button>}
        panel={setupGuidance}>
        {outcome && <StatusRegion className={outcome.ok ? 'text-muted-foreground' : 'text-destructive'}>{outcome.text}</StatusRegion>}
      </DetailRow>
    </DividedList>
  </div>;
}

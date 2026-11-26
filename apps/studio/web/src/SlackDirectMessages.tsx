import { useEffect, useRef, useState } from 'react';
import { Switch } from './components/ui/switch';
import { SettingsRow } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { StatusRegion } from './components/StatusRegion';
import { chooseSlackDirectMessages, loadSlackDirectMessages, type SlackDirectMessages as State } from './chat';
import { directMessagesHelp } from './slack-direct-messages.mjs';
import { userMessage } from './api-errors.mjs';

/** The member's own switch for Slack direct messages: the setting `/hamster dm off|on` writes. Hidden when the organization has no Slack app that sends direct messages. */
export function SlackDirectMessages({ orgId }: { orgId: string }) {
  const [state, setState] = useState<State | null>(null);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState('');
  const mounted = useRef(false);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    loadSlackDirectMessages(orgId, controller.signal).then(next => { if (mounted.current) setState(next); }).catch(() => undefined);
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId]);

  async function choose(enabled: boolean) {
    setBusy(true); setFailure('');
    try {
      const next = await chooseSlackDirectMessages(orgId, enabled);
      if (mounted.current) setState(next);
    } catch (error) {
      if (mounted.current) setFailure(userMessage(error));
    } finally { if (mounted.current) setBusy(false); }
  }

  if (!state?.installed) return null;
  return <DividedList card>
    <SettingsRow label="Slack direct messages" description={directMessagesHelp(state)} controlLayout="inline" htmlFor={`slack-direct-messages-${orgId}`}
      control={<Switch id={`slack-direct-messages-${orgId}`} checked={state.enabled} disabled={busy || !state.linked} aria-label="Slack direct messages"
        onCheckedChange={enabled => void choose(enabled)} />}>
      {failure && <StatusRegion className="text-destructive">{failure}</StatusRegion>}
    </SettingsRow>
  </DividedList>;
}

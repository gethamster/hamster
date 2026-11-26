import { useEffect, useRef, useState } from 'react';
import { SettingsRow } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { StatusRegion } from './components/StatusRegion';
import { chooseSlackDirectMessages, loadSlackDirectMessages, type SlackDirectMessages as State } from './chat';
import { directMessagesHelp } from './slack-direct-messages.mjs';
import { NOTIFICATION_COPY, NotificationLevel, type NotificationProfile } from './NotificationLevel';
import { userMessage } from './api-errors.mjs';

/** The member's own Slack notification profile: the setting `/hamster dm off|on` writes. Hidden when the organization has no Slack app that sends direct messages. */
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

  async function choose(profile: NotificationProfile) {
    setBusy(true); setFailure('');
    try {
      const next = await chooseSlackDirectMessages(orgId, profile);
      if (mounted.current) setState(next);
    } catch (error) {
      if (mounted.current) setFailure(userMessage(error));
    } finally { if (mounted.current) setBusy(false); }
  }

  if (!state?.installed) return null;
  const profile = state.profile ?? 'balanced';
  const description = state.linked && state.adminEnabled ? NOTIFICATION_COPY[profile] : directMessagesHelp(state);
  return <DividedList card>
    <SettingsRow label="Slack direct messages" description={description} htmlFor={`slack-direct-messages-${orgId}`}
      control={<NotificationLevel id={`slack-direct-messages-${orgId}`} value={profile} disabled={busy || !state.linked} onChange={next => void choose(next)} />}>
      {failure && <StatusRegion className="text-destructive">{failure}</StatusRegion>}
    </SettingsRow>
  </DividedList>;
}

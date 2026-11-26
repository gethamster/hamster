import { useEffect, useRef, useState } from 'react';
import { MessageSquare } from 'lucide-react';
import { Checkbox } from './components/ui/checkbox';
import { DetailRow } from './components/DetailRow';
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
    <DetailRow icon={<MessageSquare size={16} />} title="Slack direct messages" meta={directMessagesHelp(state)}
      actions={<label className="flex items-center gap-2 text-sm"><Checkbox checked={state.enabled} disabled={busy || !state.linked} aria-label="Slack direct messages"
        onCheckedChange={enabled => void choose(enabled === true)} />On</label>}>
      <StatusRegion className={failure ? 'text-destructive' : 'sr-only'}>{failure}</StatusRegion>
    </DetailRow>
  </DividedList>;
}

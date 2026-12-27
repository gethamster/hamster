import { useCallback, useEffect, useId, useState } from 'react';
import { request } from './api';
import { Button } from './components/ui/button';
import { Checkbox } from './components/ui/checkbox';
import { NativeSelect } from './components/ui/native-select';
import { userMessage } from './api-errors.mjs';
import { NOBODY_TOLD, nobodyIsTold, routeSummary, silencedServices } from './incident-destinations.mjs';

export type IncidentDestinations = {
  notifyAdmins: boolean; notifyAdders: boolean;
  channel: { id: string; name: string } | null;
  channelStopped: boolean; canManage: boolean; slackConnected: boolean;
  channels: { id: string; name: string }[]; channelsError: string | null;
  /** Services whose incidents go to these people instead. A server before routes sends none. */
  routes?: { service: string; people: { id: string; name: string }[]; channel: boolean }[];
};
const SLACK_SETTINGS_HASH = '#settings/organization-agents';
const OWN_AGENTS_HASH = '#settings/agents';

/** Loads the destinations; `null` until loaded or when the first load failed. `load` returns its error message, '' when it worked. */
export function useIncidentDestinations(base: string, enabled: boolean) {
  const [state, setState] = useState<IncidentDestinations | null>(null);
  const [error, setError] = useState('');
  const path = `${base}/incident-destinations`;
  const load = useCallback(async (signal?: AbortSignal, refresh = false) => {
    try {
      const next = await request<IncidentDestinations>(refresh ? `${path}?refresh=true` : path, { signal });
      if (!Array.isArray(next?.channels) || typeof next.notifyAdmins !== 'boolean') throw new Error('Incident alerts did not load. Refresh to try again.');
      if (!signal?.aborted) { setState(next); setError(''); }
      return '';
    }
    catch (failure) { const message = userMessage(failure); if (!signal?.aborted) setError(message); return message; }
  }, [path]);
  useEffect(() => {
    setState(null); setError('');
    if (!enabled) return;
    const abort = new AbortController();
    void load(abort.signal);
    return () => abort.abort();
  }, [load, enabled]);
  return { state, setState, error, load, path };
}

/** The project's incident alert choices, opened from a production application's row. Closing it drops unsaved choices.
 * The page owns `busy`, so it can keep this panel open until a save or refresh has answered. */
export function IncidentDestinationsForm({ state, path, busy, setBusy, onSaved, onRefresh, onCancel }: {
  state: IncidentDestinations; path: string; busy: boolean; setBusy: (busy: boolean) => void;
  onSaved: (next: IncidentDestinations) => void; onRefresh: () => Promise<string>; onCancel: () => void;
}) {
  // Only what the person changed, so a refresh shows and a save keeps what someone else set meanwhile.
  const [changes, setChanges] = useState<Partial<Pick<IncidentDestinations, 'notifyAdmins' | 'notifyAdders' | 'channel'>>>({});
  const choices = { ...state, ...changes };
  const silenced = silencedServices(choices);
  const [failure, setFailure] = useState('');
  const selectId = useId();
  const listed = state.channels.some(channel => channel.id === choices.channel?.id);
  const options = choices.channel && !listed ? [choices.channel, ...state.channels] : state.channels;
  async function save() {
    setBusy(true); setFailure('');
    try {
      const next = await request<IncidentDestinations>(path, { method: 'PUT', body: JSON.stringify({ notifyAdmins: choices.notifyAdmins, notifyAdders: choices.notifyAdders, channel: choices.channel?.id ?? null }) });
      onSaved(next);
    } catch (problem) { setFailure(userMessage(problem)); } finally { setBusy(false); }
  }
  async function refresh() { setBusy(true); setFailure(''); setFailure(await onRefresh()); setBusy(false); }
  return <section aria-label="When a production incident opens" className="grid min-w-0 gap-3">
    <h3 className="text-sm font-medium">When a production incident opens</h3>
    <p className="text-sm text-muted-foreground">Applies to every production application in this project.</p>
    {!state.slackConnected
      ? <p className="text-sm text-muted-foreground">Connect Slack in <a href={SLACK_SETTINGS_HASH} className="underline underline-offset-4">Settings → Organization → Agents</a></p>
      : <div className="grid gap-3">
        <label className="flex items-center gap-2 text-sm"><Checkbox checked={choices.notifyAdmins} disabled={busy} onCheckedChange={value => setChanges({ ...changes, notifyAdmins: value })} />DM the instance admins</label>
        <label className="flex items-center gap-2 text-sm"><Checkbox checked={choices.notifyAdders} disabled={busy} onCheckedChange={value => setChanges({ ...changes, notifyAdders: value })} />DM the person who added the application</label>
        <div className="grid gap-1.5">
          <label htmlFor={selectId} className="text-sm">Channel</label>
          <div className="flex flex-wrap items-center gap-2">
            <NativeSelect id={selectId} value={choices.channel?.id ?? ''} disabled={busy}
              onChange={event => setChanges({ ...changes, channel: options.find(channel => channel.id === event.target.value) ?? null })}>
              <option value="">No channel</option>
              {options.map(channel => <option key={channel.id} value={channel.id}>#{channel.name}</option>)}
            </NativeSelect>
            <Button size="sm" variant="secondary" disabled={busy} onClick={() => void refresh()}>Refresh</Button>
          </div>
          <p className="text-xs text-muted-foreground">Only private channels Hamster is in. Not listed? Invite @Hamster to the private channel, then refresh.</p>
          {state.channelsError && <p role="alert" className="text-xs text-destructive">{state.channelsError}</p>}
        </div>
        {!!state.routes?.length && <div className="grid gap-1 text-sm">
          <p>These services have their own alerts instead. Saving here keeps them. To change them, ask an agent you connected in <a href={OWN_AGENTS_HASH} className="underline underline-offset-4">Settings → Personal → Agents</a>.</p>
          <ul className="grid gap-1 text-muted-foreground">{state.routes.map(route => <li key={route.service} className="break-words">{routeSummary(route, choices.channel)}</li>)}</ul>
        </div>}
        {silenced && <p role="alert" className="text-sm text-destructive">{silenced}</p>}
        {nobodyIsTold(choices) && <p className="text-sm text-muted-foreground">{NOBODY_TOLD}</p>}
      </div>}
    {failure && <p role="alert" className="text-sm text-destructive">{failure}</p>}
    <div className="flex flex-wrap gap-2">
      {state.slackConnected && <Button size="sm" disabled={busy || !!silenced} onClick={() => void save()}>{busy ? 'Saving…' : 'Save'}</Button>}
      <Button size="sm" variant="ghost" disabled={busy} onClick={onCancel}>{state.slackConnected ? 'Cancel' : 'Close'}</Button>
    </div>
  </section>;
}

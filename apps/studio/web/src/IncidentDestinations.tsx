import { useCallback, useEffect, useId, useState } from 'react';
import { request } from './api';
import { Button } from './components/ui/button';
import { Checkbox } from './components/ui/checkbox';
import { NativeSelect } from './components/ui/native-select';
import { userMessage } from './api-errors.mjs';
import { NOBODY_TOLD, nobodyIsTold } from './incident-destinations.mjs';

export type IncidentDestinations = {
  notifyAdmins: boolean; notifyAdders: boolean;
  channel: { id: string; name: string } | null;
  channelStopped: boolean; canManage: boolean; slackConnected: boolean;
  channels: { id: string; name: string }[]; channelsError: string | null;
};
export const INCIDENT_SECTION_ID = 'incident-destinations';
const SLACK_SETTINGS_HASH = '#settings/organization-agents';

/** Loads the destinations; `null` until loaded or when the load failed (the section stays hidden). */
export function useIncidentDestinations(base: string, enabled: boolean) {
  const [state, setState] = useState<IncidentDestinations | null>(null);
  const [error, setError] = useState('');
  const path = `${base}/incident-destinations`;
  const load = useCallback(async (signal?: AbortSignal, refresh = false) => {
    try {
      const next = await request<IncidentDestinations>(refresh ? `${path}?refresh=true` : path, { signal });
      if (!Array.isArray(next?.channels) || typeof next.notifyAdmins !== 'boolean') throw new Error('Incident alerts did not load. Refresh to try again.');
      if (!signal?.aborted) { setState(next); setError(''); }
    }
    catch (failure) { if (!signal?.aborted) setError(userMessage(failure)); }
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

export function IncidentDestinationsSection({ state, error, path, onChange, onRefresh }: {
  state: IncidentDestinations | null; error: string; path: string;
  onChange: (next: IncidentDestinations) => void; onRefresh: () => Promise<void>;
}) {
  const [draft, setDraft] = useState<IncidentDestinations | null>(state);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState('');
  const selectId = useId();
  useEffect(() => { setDraft(state); }, [state]);
  if (!draft) return error ? <p role="alert" className="text-sm text-destructive">{error}</p> : null;
  const disabled = busy || !draft.canManage;
  const listed = draft.channels.some(channel => channel.id === draft.channel?.id);
  const options = draft.channel && !listed ? [draft.channel, ...draft.channels] : draft.channels;
  async function save() {
    if (!draft) return;
    setBusy(true); setFailure('');
    try {
      const next = await request<IncidentDestinations>(path, { method: 'PUT', body: JSON.stringify({ notifyAdmins: draft.notifyAdmins, notifyAdders: draft.notifyAdders, channel: draft.channel?.id ?? null }) });
      onChange(next);
    } catch (problem) { setFailure(userMessage(problem)); } finally { setBusy(false); }
  }
  async function refresh() { setBusy(true); setFailure(''); try { await onRefresh(); } finally { setBusy(false); } }
  return <section id={INCIDENT_SECTION_ID} aria-label="When a production incident opens" className="grid min-w-0 gap-3 rounded-lg border p-4">
    <h3 className="text-sm font-medium">When a production incident opens</h3>
    {!draft.slackConnected
      ? <p className="text-sm text-muted-foreground">Connect Slack in <a href={SLACK_SETTINGS_HASH} className="underline underline-offset-4">Settings → Organization → Agents</a></p>
      : <div className="grid gap-3">
        <label className="flex items-center gap-2 text-sm"><Checkbox checked={draft.notifyAdmins} disabled={disabled} onCheckedChange={value => setDraft({ ...draft, notifyAdmins: value })} />DM the instance admins</label>
        <label className="flex items-center gap-2 text-sm"><Checkbox checked={draft.notifyAdders} disabled={disabled} onCheckedChange={value => setDraft({ ...draft, notifyAdders: value })} />DM the person who added the application</label>
        <div className="grid gap-1.5">
          <label htmlFor={selectId} className="text-sm">Channel</label>
          <div className="flex flex-wrap items-center gap-2">
            <NativeSelect id={selectId} value={draft.channel?.id ?? ''} disabled={disabled}
              onChange={event => setDraft({ ...draft, channel: options.find(channel => channel.id === event.target.value) ?? null })}>
              <option value="">No channel</option>
              {options.map(channel => <option key={channel.id} value={channel.id}>#{channel.name}</option>)}
            </NativeSelect>
            <Button size="sm" variant="secondary" disabled={busy} onClick={() => void refresh()}>Refresh</Button>
          </div>
          <p className="text-xs text-muted-foreground">Only private channels Hamster is in. Not listed? Invite @Hamster to the private channel, then refresh.</p>
          {draft.channelsError && <p role="alert" className="text-xs text-destructive">{draft.channelsError}</p>}
        </div>
        {draft.channelStopped && draft.channel && <p role="alert" className="text-sm text-destructive">Hamster is no longer in #{draft.channel.name}. Add it back or choose another channel.</p>}
        {nobodyIsTold(draft) && <p className="text-sm text-muted-foreground">{NOBODY_TOLD}</p>}
      </div>}
    {!draft.canManage && <p className="text-xs text-muted-foreground">Only a project admin can change this.</p>}
    {failure && <p role="alert" className="text-sm text-destructive">{failure}</p>}
    {draft.slackConnected && draft.canManage && <div><Button size="sm" disabled={busy} onClick={() => void save()}>{busy ? 'Saving…' : 'Save'}</Button></div>}
  </section>;
}

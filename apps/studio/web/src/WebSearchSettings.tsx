import { useEffect, useState } from 'react';
import { request } from './api';
import { isAccessRefusal, userMessage } from './api-errors.mjs';
import { Field, Choice, formClass } from './admin/AdminControls';
import { PanelContentHeader } from './components/PanelContentHeader';
import { SettingsActions, SettingsNote } from './components/SettingsSection';
import { Input } from './components/ui/input';
import { Button } from './components/ui/button';
import { LoadingPulse } from './components/LoadingPulse';

type Settings = { provider: string; serverUrl: string | null; hasApiKey: boolean };
const endpoint = '/api/v1/web-search';
const providers = [
  { id: 'auto', name: 'Automatic' }, { id: 'off', name: 'Off' }, { id: 'brave', name: 'Brave' },
  { id: 'tavily', name: 'Tavily' }, { id: 'exa', name: 'Exa' },
  { id: 'searxng', name: 'SearXNG' }, { id: 'builtin', name: 'The model’s built-in search' },
];
export function WebSearchSettings() {
  const [saved, setSaved] = useState<Settings | null>(null);
  const [provider, setProvider] = useState('auto');
  const [server, setServer] = useState('');
  const [key, setKey] = useState('');
  const [error, setError] = useState('');
  const [refused, setRefused] = useState(false);
  const [busy, setBusy] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [notice, setNotice] = useState('');
  function apply(value: Settings) { setSaved(value); setProvider(value.provider); setServer(value.serverUrl ?? ''); setKey(''); }
  useEffect(() => {
    const abort = new AbortController();
    void request<Settings>(endpoint, { signal: abort.signal }).then(apply).catch(failure => {
      if (!abort.signal.aborted) { setError(userMessage(failure)); setRefused(isAccessRefusal(failure)); }
    }).finally(() => { if (!abort.signal.aborted) setLoaded(true); });
    return () => abort.abort();
  }, []);
  const needsKey = ['brave', 'tavily', 'exa'].includes(provider);
  const retainedKey = saved?.provider === provider && saved.hasApiKey;
  async function save(event: React.FormEvent) {
    event.preventDefault();
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      apply(await request<Settings>(endpoint, { method: 'PUT', body: JSON.stringify({ provider, serverUrl: provider === 'searxng' ? server : null, apiKey: key || null }) }));
      setNotice('Saved');
    } catch (failure) {
      setError(userMessage(failure));
      if (isAccessRefusal(failure)) { setRefused(true); setSaved(null); }
    } finally { setBusy(false); }
  }
  return <section className="grid min-w-0 gap-5" aria-label="Web search">
    <PanelContentHeader title="Web search" />
    {!loaded && <LoadingPulse label="Loading Web search…" />}
    {loaded && saved && !refused && <>
      <SettingsNote>Choose how Chief and coding agents search the web. They can still read public links when search is off.</SettingsNote>
      <form className={formClass} onSubmit={save} aria-describedby={error ? 'web-search-error' : undefined}>
        <fieldset disabled={busy} className="grid min-w-0 gap-4">
          <Choice label="Provider" value={provider} items={providers} onValueChange={value => { setProvider(value); setKey(''); setNotice(''); }} />
          {provider === 'auto' && <p className="text-muted-foreground">Claude, GPT and models on OpenRouter use their search automatically, billed with the model. For other models, choose a provider.</p>}
          {needsKey && <Field label="API key"><Input type="password" autoComplete="new-password" value={key} onChange={event => { setKey(event.target.value); setNotice(''); }} required={!retainedKey} placeholder={retainedKey ? 'Saved · enter a new key to replace' : 'Enter API key'} /></Field>}
          {provider === 'searxng' && <Field label="Server address"><Input type="url" value={server} onChange={event => { setServer(event.target.value); setNotice(''); }} required placeholder="https://search.example.com" /></Field>}
          {provider === 'builtin' && <p className="text-muted-foreground">Requires Claude, GPT or a model on OpenRouter. Searches are billed with the model. The provider handles page access and citations, without Hamster’s link and address checks.</p>}
        </fieldset>
        {error && <p id="web-search-error" role="alert" className="text-destructive">{error}</p>}
        <SettingsActions busy={busy} />
      </form>
      {notice && <p role="status" className="text-sm text-muted-foreground">{notice}</p>}
    </>}
    {loaded && !saved && <div className="grid gap-2">
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      {!refused && <Button variant="secondary" className="justify-self-start" onClick={() => window.location.reload()}>Reload</Button>}
    </div>}
  </section>;
}

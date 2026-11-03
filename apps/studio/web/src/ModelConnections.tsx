import { useEffect, useRef, useState } from 'react';
import { Plug, RefreshCw } from 'lucide-react';
import { request, post } from './api';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { Choice, Empty, Field } from './admin/AdminControls';
type Connection = { id: string; provider: 'openai.responses' | 'anthropic.messages' | 'google.vertex.chat' | 'openrouter.chat' | 'tuara.chat'; ownership: 'platform' | 'customer'; label: string; revision: number; state: 'pending' | 'active' | 'revoked'; selected: boolean };
const providerNames = { 'openai.responses': 'OpenAI API', 'anthropic.messages': 'Claude API', 'google.vertex.chat': 'Vertex AI', 'openrouter.chat': 'OpenRouter', 'tuara.chat': 'Tuara' };
export function ModelConnections({ orgId }: { orgId: string }) {
  const [connections, setConnections] = useState<Connection[]>([]);
  const [configured, setConfigured] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [providers, setProviders] = useState<{ id: Connection['provider']; name: string }[]>([]);
  const [adding, setAdding] = useState(false);
  const [provider, setProvider] = useState('');
  const [label, setLabel] = useState('');
  const [apiKey, setApiKey] = useState('');
  const needsKey = provider === 'openrouter.chat' || provider === 'tuara.chat';
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  const operation = useRef<string | null>(null);
  const base = `/api/v1/organizations/${encodeURIComponent(orgId)}/model-connections`;
  useEffect(() => {
    const controller = new AbortController();
    ++generation.current; setConnections([]); setLoaded(false); setError(''); setAdding(false); setApiKey(''); operation.current = null;
    void refresh(controller.signal).catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => { ++generation.current; controller.abort(); };
  }, [orgId]);
  async function refresh(signal?: AbortSignal) {
    const current = ++generation.current;
    const data = await request<{ connections: Connection[]; configured: boolean; providers: Connection['provider'][] }>(base, { signal });
    if (current === generation.current && !signal?.aborted) {
      const choices = data.providers.map(id => ({ id, name: providerNames[id] ?? id }));
      setConnections(data.connections); setConfigured(data.configured); setProviders(choices); setLoaded(true);
      setProvider(selected => choices.some(choice => choice.id === selected) ? selected : choices[0]?.id ?? '');
    }
  }
  async function act(work: () => Promise<void>) {
    if (busy) return;
    const current = generation.current; setBusy(true); setError('');
    try { await work(); }
    catch (failure) { if (current <= generation.current) setError((failure as Error).message); }
    finally { setBusy(false); }
  }
  return <section aria-label="Model connections" className="grid gap-5" aria-busy={busy}>
    <PanelContentHeader title="Models" actions={<><Button variant="ghost" size="icon-sm" aria-label="Refresh model connections" disabled={busy} onClick={() => void act(refresh)}><RefreshCw size={16} /></Button>{configured && !adding && <Button size="sm" disabled={busy} onClick={() => { setAdding(true); operation.current = crypto.randomUUID(); }}>Add connection</Button>}</>} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {adding && <form className="grid gap-3" onSubmit={event => { event.preventDefault(); void act(async () => {
      await post(base, { operationId: operation.current, provider, label: label.trim(), ...(needsKey ? { apiKey } : {}) });
      setAdding(false); setLabel(''); setApiKey(''); operation.current = null; await refresh();
    }); }}>
      <Choice label="Provider" items={providers} value={provider} disabled={busy} onChange={event => { setProvider(event.target.value); setApiKey(''); operation.current = crypto.randomUUID(); }} />
      <Field label="Connection name"><Input value={label} maxLength={120} disabled={busy} onChange={event => { setLabel(event.target.value); operation.current = crypto.randomUUID(); }} required /></Field>
      {needsKey && <Field label="API key"><Input type="password" autoComplete="off" value={apiKey} maxLength={4096} disabled={busy} onChange={event => setApiKey(event.target.value)} required /></Field>}
      <div className="flex gap-2"><Button size="sm" type="submit" disabled={busy || !label.trim() || (needsKey && !apiKey.trim())}>Add</Button><Button size="sm" variant="ghost" type="button" disabled={busy} onClick={() => { setAdding(false); setApiKey(''); }}>Cancel</Button></div>
    </form>}
    {loaded && !connections.length && <Empty>{configured ? 'No model connections yet.' : 'Model connections are not configured for this instance.'}</Empty>}
    <DividedList card>{connections.map(connection => <DetailRow key={connection.id} icon={<Plug size={16} />} title={connection.label} meta={<>{providerNames[connection.provider] ?? connection.provider} · {connection.ownership === 'platform' ? 'Platform' : 'Customer'} · <span>{connection.state === 'pending' ? 'Setup required' : connection.state === 'revoked' ? 'Revoked' : connection.selected ? 'Selected' : 'Available'}</span></>} actions={<>
      {connection.state === 'active' && !connection.selected && <Button size="sm" variant="secondary" disabled={busy} onClick={() => void act(async () => { await post(`${base}/${connection.id}`, { action: 'select', revision: connection.revision }); await refresh(); })}>Use connection</Button>}
      {connection.state !== 'revoked' && <Button size="sm" variant="ghost" disabled={busy} onClick={() => void act(async () => { await post(`${base}/${connection.id}`, { action: 'revoke', revision: connection.revision }); await refresh(); })}>Revoke</Button>}
    </>}>
      {connection.state === 'pending' && <Field label="Setup reference"><Input value={connection.id} readOnly /></Field>}
    </DetailRow>)}</DividedList>
  </section>;
}

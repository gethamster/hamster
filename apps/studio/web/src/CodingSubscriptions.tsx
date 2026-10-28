import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Bot, RefreshCw, SquareTerminal } from 'lucide-react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { Field } from './admin/AdminControls';
import {
  loadCodingSubscriptions, removeCodingSubscription, saveClaudeSubscription, saveCodexSignIn,
  type CodingProvider, type CodingSubscriptionsData,
} from './coding-subscriptions';

const providers: {
  id: CodingProvider; name: string; icon: ReactNode; label: string; placeholder: string;
  steps: ReactNode; custody: string; save: (value: string) => Promise<void>;
}[] = [
  {
    id: 'claude', name: 'Claude Code', icon: <Bot size={16} />, label: 'Claude Code token', placeholder: 'sk-ant-oat01-…',
    steps: <>In your own terminal, run <code>claude setup-token</code>, sign in with your Claude subscription and paste the token it prints.</>,
    custody: 'Only your own threads use it. It never enters a sandbox: the gateway adds it to requests to Anthropic.',
    save: saveClaudeSubscription,
  },
  {
    id: 'codex', name: 'Codex', icon: <SquareTerminal size={16} />, label: 'Codex auth.json', placeholder: '{"tokens":{…}}',
    steps: <>In your own terminal, sign in to Codex in a fresh directory so threads get their own sign-in: <code>CODEX_HOME=$(mktemp -d) sh -c 'codex login --device-auth && cat "$CODEX_HOME/auth.json"'</code>. Choose Sign in with ChatGPT and paste the JSON it prints.</>,
    custody: 'Only your own threads use it. It is copied into each new thread sandbox, because Codex refreshes its own tokens.',
    save: saveCodexSignIn,
  },
];

export function CodingSubscriptions() {
  const [data, setData] = useState<CodingSubscriptionsData | null>(null);
  const [editing, setEditing] = useState<CodingProvider | null>(null);
  const [removing, setRemoving] = useState<CodingProvider | null>(null);
  const [value, setValue] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const mounted = useRef(false);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    refresh(controller.signal).catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => { mounted.current = false; controller.abort(); };
  }, []);

  async function refresh(signal?: AbortSignal) {
    const next = await loadCodingSubscriptions(signal);
    if (mounted.current && !signal?.aborted) setData(next);
  }
  async function act(operation: () => Promise<void>, done: string) {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try {
      await operation();
      if (!mounted.current) return;
      setEditing(null); setRemoving(null); setValue(''); setNotice(done);
      await refresh();
    } catch (failure) { if (mounted.current) setError((failure as Error).message); }
    finally { if (mounted.current) setBusy(false); }
  }
  function close() { setEditing(null); setRemoving(null); setValue(''); }

  return <section aria-label="Coding subscriptions" className="grid gap-5" aria-busy={busy}>
    <PanelContentHeader title="Coding subscriptions" actions={<Button variant="ghost" size="icon-sm" aria-label="Refresh subscriptions" disabled={busy} onClick={() => void act(async () => {}, '')}><RefreshCw size={16} /></Button>} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading subscriptions…</p>}
    {data && !data.configured && <p role="status" className="text-sm">Coding subscriptions are not configured for this instance.</p>}
    {data?.configured && <>
      <p className="text-sm text-muted-foreground">Coding sessions in threads you start run on your own subscription.</p>
      <DividedList>{providers.map(provider => {
        const stored = data[provider.id];
        const meta = stored.connected
          ? `Connected${stored.savedAt ? ` · saved ${new Date(stored.savedAt).toLocaleString()}` : ''}`
          : 'Not connected';
        return <DetailRow key={provider.id} icon={provider.icon} title={provider.name} meta={meta} actions={editing !== provider.id && removing !== provider.id && <>
          <Button variant="ghost" size="sm" disabled={busy} onClick={() => { close(); setEditing(provider.id); }}>{stored.connected ? 'Replace' : 'Connect'}</Button>
          {stored.connected && <Button variant="ghost" size="sm" disabled={busy} onClick={() => { close(); setRemoving(provider.id); }}>Disconnect</Button>}
        </>}>
          {editing === provider.id && <form className="grid gap-3 text-sm" autoComplete="off" onSubmit={event => {
            event.preventDefault();
            void act(() => provider.save(value), `${provider.name} connected. New coding sessions in your threads use it.`);
          }}>
            <p>{provider.steps}</p>
            <Field label={provider.label}><Input type="password" autoComplete="off" spellCheck={false} placeholder={provider.placeholder} value={value} disabled={busy} required autoFocus onChange={event => setValue(event.target.value)} /></Field>
            <p className="text-xs text-muted-foreground">{provider.custody}</p>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" type="submit" disabled={busy || !value.trim()}>{busy ? 'Saving…' : stored.connected ? 'Replace' : 'Connect'}</Button>
              <Button size="sm" variant="ghost" type="button" disabled={busy} onClick={close}>Cancel</Button>
            </div>
          </form>}
          {removing === provider.id && <div className="grid gap-3 text-sm">
            <p>Disconnect {provider.name}? New coding sessions in your threads can’t use it until you connect again.</p>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" variant="destructive" disabled={busy} onClick={() => void act(() => removeCodingSubscription(provider.id), `${provider.name} disconnected.`)}>Disconnect</Button>
              <Button size="sm" variant="ghost" disabled={busy} onClick={close}>Cancel</Button>
            </div>
          </div>}
        </DetailRow>;
      })}</DividedList>
    </>}
  </section>;
}

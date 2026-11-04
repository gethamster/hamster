import { useEffect, useRef, useState, type ReactNode } from 'react';
import { Check, Copy, Plug } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ClaudeGlyph, GrokGlyph, OpenAIGlyph } from './components/brand-glyphs';
import { Choice, Field } from './admin/AdminControls';
import { AgentWebhook } from './AgentWebhook';
import {
  createAgentAccess, loadAgentConnections, reconnectAgentAccess, revokeAgentAccess,
  type AgentAccess, type AgentConnection, type AgentConnectionsData, type AgentProvider,
} from './agent-connections';

const providers: { value: AgentProvider; label: string; glyph: ReactNode }[] = [
  { value: 'claude', label: 'Claude', glyph: <ClaudeGlyph size={16} /> }, { value: 'openai', label: 'OpenAI', glyph: <OpenAIGlyph size={16} /> },
  { value: 'grok', label: 'Grok', glyph: <GrokGlyph size={16} /> }, { value: 'other', label: 'Other MCP client', glyph: <Plug size={16} /> },
];
const statuses = { pending: 'Waiting for agent handshake', connected: 'Connected', expired: 'Expired', revoked: 'Revoked' };

export function AgentConnections({ orgId }: { orgId: string }) {
  const { session } = useAuth();
  const [data, setData] = useState<AgentConnectionsData | null>(null);
  const [provider, setProvider] = useState<AgentProvider>('other');
  const [adding, setAdding] = useState(false);
  const [projectId, setProjectId] = useState<string | null>(null);
  const [access, setAccess] = useState<AgentAccess | null>(null);
  const [confirm, setConfirm] = useState<{ connection: AgentConnection; action: 'reconnect' | 'revoke' } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [copied, setCopied] = useState(false);
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [webhookFor, setWebhookFor] = useState<string | null>(null);
  const mounted = useRef(false);
  const mutating = useRef(false);
  const loadGeneration = useRef(0);
  const projects = session.projects.filter(project => project.orgId === orgId);
  const project = projectId === null ? projects[0] : projects.find(item => item.id === projectId);
  const selected = providers.find(item => item.value === provider)!;
  const clients = providers.filter(item => item.value === 'other' || data?.oauthClients.some(client => client.provider === item.value));

  useEffect(() => { if (!copiedUrl) return; const timer = window.setTimeout(() => setCopiedUrl(false), 1800); return () => window.clearTimeout(timer); }, [copiedUrl]);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    const load = async () => {
      try {
        await refresh(controller.signal);
      } catch (failure) {
        if (!controller.signal.aborted) setError((failure as Error).message);
      }
    };
    void load();
    const timer = window.setInterval(() => { if (!document.hidden && !mutating.current) void load(); }, 10000);
    return () => { mounted.current = false; controller.abort(); window.clearInterval(timer); };
  }, []);

  async function act(operation: () => Promise<void>) {
    if (mutating.current) return;
    mutating.current = true; ++loadGeneration.current;
    setBusy(true); setError('');
    try { await operation(); }
    catch (failure) { if (mounted.current) setError((failure as Error).message); }
    finally { mutating.current = false; if (mounted.current) setBusy(false); }
  }
  async function refresh(signal?: AbortSignal) {
    const generation = ++loadGeneration.current;
    try {
      const next = await loadAgentConnections(signal);
      if (mounted.current && !signal?.aborted && generation === loadGeneration.current) { setData(next); setError(''); }
    } catch (failure) {
      if (generation === loadGeneration.current) throw failure;
    }
  }
  async function saveAccess(operation: () => Promise<AgentAccess>) {
    setAccess(null); setCopied(false);
    const next = await operation();
    if (!mounted.current) return;
    setAccess(next); setConfirm(null); setAdding(true);
    await refresh();
  }

  function closeSetup() {
    setAdding(false); setAccess(null); setCopied(false); setConfirm(null); setError(''); setProvider('other');
  }

  return <section aria-label="Agent connections" className="grid grid-cols-1 gap-5" aria-busy={busy}>
    <PanelContentHeader title={adding ? 'Connect agent' : 'Agents'} actions={<PanelAddAction label="Connect agent" open={adding} disabled={busy || !data?.mcpUrl} onToggle={() => { if (adding) closeSetup(); else { setAdding(true); setConfirm(null); setError(''); } }} />} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading connections…</p>}
    {!data && error && <Button variant="secondary" size="sm" className="justify-self-start" onClick={() => void act(refresh)}>Try again</Button>}
    {data && <>
      {!data.mcpUrl ? <p role="status" className="text-sm">Agent connections are not configured for this instance.</p> : <div className="grid grid-cols-1 gap-4 text-sm">
        <div className="grid grid-cols-1 justify-items-start gap-2">
          <span>MCP server</span>
          <Button variant="outline" size="sm" className="max-w-full gap-2 font-mono" aria-label={copiedUrl ? 'MCP server copied' : 'Copy MCP server'} title={copiedUrl ? 'Copied' : 'Copy MCP server'} onClick={async () => {
            try { await navigator.clipboard.writeText(data.mcpUrl!); if (mounted.current) { setCopiedUrl(true); setError(''); } }
            catch { if (mounted.current) setError('Could not copy the MCP server address.'); }
          }}><code className="min-w-0 truncate">{data.mcpUrl}</code>{copiedUrl ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}</Button>
        </div>
        {adding && <div role="group" aria-label="Connect agent" className="grid grid-cols-1 gap-4">
          {!access && clients.length > 1 && <div className="w-72 max-w-full"><Choice label="Agent client" items={clients.map(item => ({ id: item.value, name: item.label, icon: item.glyph }))} value={provider} disabled={busy} onValueChange={value => { if (!clients.some(client => client.value === value)) return; setProvider(value as AgentProvider); setCopied(false); }} /></div>}
          {!access && (provider !== 'other' ? <p>Add this MCP server in {selected.label}, sign in to your instance, and authorize a project.</p> : <>
            <div className="w-72 max-w-full"><Choice label="Project" items={projects} value={project?.id ?? ''} disabled={busy || !projects.length} empty={!projects.length ? 'No authorized projects' : undefined} onValueChange={setProjectId} /></div>
            <p className="text-muted-foreground">The agent uses your permissions in this project.</p>
            <Button className="justify-self-start" disabled={busy || !project} onClick={() => { if (project) void act(() => saveAccess(() => createAgentAccess(project.id, provider))); }}>Create token</Button>
          </>)}
          {access && <div role="group" aria-label="New access token" className="grid grid-cols-1 gap-3">
            <div className="w-80 max-w-full"><Field label="Access token"><Input type="password" readOnly autoComplete="off" value={access.token} onFocus={event => event.currentTarget.select()} /></Field></div>
            <p className="text-muted-foreground">Save this token now; you won't see it again.</p>
            <div className="flex flex-wrap gap-2">
              <Button variant="secondary" disabled={busy} onClick={() => void act(async () => {
                try { await navigator.clipboard.writeText(access.token); if (mounted.current) setCopied(true); }
                catch { throw new Error('Could not copy the token. Select it and copy manually.'); }
              })}>{copied ? 'Copied' : 'Copy token'}</Button>
              <Button variant="ghost" disabled={busy} onClick={closeSetup}>Done</Button>
            </div>
          </div>}
        </div>}
      </div>}
      {!adding && <DividedList>{data.connections.filter(connection => connection.orgId === orgId).map(connection => <DetailRow key={connection.id} icon={providers.find(item => item.value === data.oauthClients.find(client => client.clientId === connection.clientId)?.provider)?.glyph ?? <Plug size={16} />} title={connection.label} meta={`${statuses[connection.status]} · ${connection.projectName}`} actions={connection.status !== 'revoked' && <>
        {connection.status !== 'expired' && <Button variant="secondary" size="sm" disabled={busy} aria-expanded={webhookFor === connection.id} onClick={() => { setConfirm(null); setWebhookFor(webhookFor === connection.id ? null : connection.id); }}>Webhook</Button>}
        {connection.clientId === 'other' && <Button variant="secondary" size="sm" disabled={busy || !data.mcpUrl} onClick={() => { setAccess(null); setConfirm({ connection, action: 'reconnect' }); }}>Reconnect</Button>}
        <Button variant="secondary" size="sm" disabled={busy} onClick={() => { setAccess(null); setConfirm({ connection, action: 'revoke' }); }}>Revoke</Button>
      </>}>
        {connection.lastUsedAt && <p className="text-sm text-muted-foreground">Last used {new Date(connection.lastUsedAt).toLocaleString()}</p>}
        {webhookFor === connection.id && <AgentWebhook connectionId={connection.id} onClose={() => setWebhookFor(null)} />}
        {confirm?.connection.id === connection.id && <div className="grid gap-3 text-sm">
          <p>{confirm.action === 'reconnect' ? 'Replace this connection’s token? Its previous token will stop working.' : 'Revoke this agent’s access to the project?'}</p>
          <div className="flex flex-wrap gap-2"><Button size="sm" variant={confirm.action === 'revoke' ? 'destructive' : 'secondary'} disabled={busy} onClick={() => void act(async () => {
            if (confirm.action === 'reconnect') { setProvider('other'); await saveAccess(() => reconnectAgentAccess(connection.id)); }
            else { await revokeAgentAccess(connection.id); if (mounted.current) setConfirm(null); await refresh(); }
          })}>{confirm.action === 'reconnect' ? 'Replace token' : 'Revoke access'}</Button><Button size="sm" variant="ghost" disabled={busy} onClick={() => setConfirm(null)}>Cancel</Button></div>
        </div>}
      </DetailRow>)}</DividedList>}
    </>}
  </section>;
}

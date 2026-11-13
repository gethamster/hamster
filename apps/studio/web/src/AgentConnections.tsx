import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { Check, Copy, Pencil, Plug } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsRow, SettingsStatus } from './components/SettingsSection';
import { ClaudeGlyph, GrokGlyph, OpenAIGlyph } from './components/brand-glyphs';
import { LoadingPulse } from './components/LoadingPulse';
import { Choice, Field, formClass } from './admin/AdminControls';
import { AgentWebhook } from './AgentWebhook';
import { ProjectChecks } from './components/ProjectChecks';
import {
  createAgentAccess, loadAgentConnections, loadAgentWebhook, reconnectAgentAccess, renameAgentConnection, revokeAgentAccess, setAgentConnectionProjects,
  type AgentAccess, type AgentConnection, type AgentWebhook as AgentWebhookData, type AgentConnectionsData, type AgentProvider,
} from './agent-connections';
import { singleFlight } from './single-flight.mjs';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';

const providers: { value: AgentProvider; label: string; glyph: ReactNode }[] = [
  { value: 'claude', label: 'Claude', glyph: <ClaudeGlyph size={16} /> }, { value: 'openai', label: 'OpenAI', glyph: <OpenAIGlyph size={16} /> },
  { value: 'grok', label: 'Grok', glyph: <GrokGlyph size={16} /> }, { value: 'other', label: 'Other MCP client', glyph: <Plug size={16} /> },
];
const LABEL_MAX = 120;
type RowMode = 'webhook' | 'projects' | 'reconnect' | 'revoke';
const statuses = { pending: 'Waiting for agent handshake', connected: 'Connected', expired: 'Expired', revoked: 'Revoked' };

/** A connection's first project, then the further projects it covers. */
function projectNames(connection: AgentConnection) {
  return [connection.projectName, ...(connection.alsoProjects ?? []).map(item => item.name)].join(', ');
}

export function AgentConnections({ orgId }: { orgId: string }) {
  const { session } = useAuth();
  const [data, setData] = useState<AgentConnectionsData | null>(null);
  const [provider, setProvider] = useState<AgentProvider>('other');
  const [adding, setAdding] = useState(false);
  const [projectId, setProjectId] = useState<string | null>(null);
  // The further projects chosen for a new token, and for the row whose projects are open.
  const [alsoNew, setAlsoNew] = useState<string[]>([]);
  const [alsoRow, setAlsoRow] = useState<string[]>([]);
  // The new token, with the server address it goes with: a refused reload drops the list, never a token shown once.
  const [access, setAccess] = useState<(AgentAccess & { mcpUrl: string }) | null>(null);
  // One expanded row task at a time, across all rows.
  const [open, setOpen] = useState<{ id: string; mode: RowMode; webhook?: AgentWebhookData | null } | null>(null);
  const [busy, setBusy] = useState(false);
  // Why no list is loaded: the first load failed (Try again), or a read was refused and the list was dropped (no retry can pass; kept until a good load).
  const [loadError, setLoadError] = useState('');
  const [refusal, setRefusal] = useState('');
  // Why a form's own submission failed (Create token, rename, Save projects); shown under the header.
  const [formError, setFormError] = useState('');
  const listLoaded = useRef(false);
  const [copied, setCopied] = useState(false);
  const [tokenShown, setTokenShown] = useState(false);
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [label, setLabel] = useState('');
  const [renaming, setRenaming] = useState<{ id: string; label: string } | null>(null);
  const mounted = useRef(false);
  // Saved webhooks, loaded when the pointer or focus reaches a Webhook button, so a click opens at once.
  const webhooks = useRef(new Map<string, Promise<AgentWebhookData | null>>());
  const mutating = useRef(false);
  const loadGeneration = useRef(0);
  const projects = session.projects.filter(project => project.orgId === orgId && !project.archived);
  const project = projectId === null ? projects[0] : projects.find(item => item.id === projectId);
  const selected = providers.find(item => item.value === provider)!;
  const clients = providers.filter(item => item.value === 'other' || data?.oauthClients.some(client => client.provider === item.value));

  useEffect(() => { if (!copiedUrl) return; const timer = window.setTimeout(() => setCopiedUrl(false), 1800); return () => window.clearTimeout(timer); }, [copiedUrl]);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    const load = singleFlight(async () => {
      try {
        await refresh(controller.signal);
      } catch (failure) {
        if (!controller.signal.aborted) listFailed(failure, false);
      }
    });
    void load();
    const timer = window.setInterval(() => { if (!document.hidden && !mutating.current) void load(); }, 10000);
    return () => { mounted.current = false; controller.abort(); window.clearInterval(timer); };
  }, []);

  /** Runs one change at a time. A button's failure toasts under its own `toastId`, which its success dismisses; without one it is a form's submission and fails at the form. */
  async function act(operation: () => Promise<void>, toastId?: string) {
    if (mutating.current) return;
    mutating.current = true; ++loadGeneration.current;
    setBusy(true); setFormError('');
    try { await operation(); if (toastId) toast.dismiss(toastId); }
    catch (failure) { if (toastId) toast.error(userMessage(failure), { id: toastId }); else if (mounted.current) setFormError(userMessage(failure)); }
    finally { mutating.current = false; if (mounted.current) setBusy(false); }
  }
  async function refresh(signal?: AbortSignal) {
    const generation = ++loadGeneration.current;
    try {
      const next = await loadAgentConnections(signal);
      if (mounted.current && !signal?.aborted && generation === loadGeneration.current) { listLoaded.current = true; setData(next); setLoadError(''); setRefusal(''); }
    } catch (failure) {
      if (generation === loadGeneration.current) throw failure;
    }
  }
  async function saveAccess(operation: () => Promise<AgentAccess>) {
    setAccess(null); setCopied(false); setTokenShown(false);
    const next = await operation();
    if (!mounted.current) return;
    setAccess({ ...next, mcpUrl: data?.mcpUrl ?? '' }); setOpen(null); setAdding(true);
    await reload();
  }
  // A read the person started: Try again, or the reload after their own change. After a change the list is on screen and
  // already shows what the server confirmed, so a failure only warns that the rest may be out of date.
  async function reload() {
    try { await refresh(); } catch (failure) { listFailed(failure, true); }
  }
  function listFailed(failure: unknown, started: boolean) {
    if (!mounted.current) return;
    const outcome = failedReadOutcome(failure, { shown: listLoaded.current, started });
    if (outcome === 'refused') { listLoaded.current = false; setData(null); setRefusal(userMessage(failure)); }
    else if (outcome === 'in-place') setLoadError(userMessage(failure));
    else if (outcome === 'toast') toast.warning('Changes saved, but the latest agent connections could not be loaded. Refresh the page.', { id: 'agents:reload' });
  }
  /** Shows one connection as the server just confirmed it, before the reload. */
  function show(changed: AgentConnection) {
    setData(current => current && { ...current, connections: current.connections.map(item => item.id === changed.id ? changed : item) });
  }

  function closeSetup() {
    setAdding(false); setAccess(null); setCopied(false); setTokenShown(false); setOpen(null); setFormError(''); setProvider('other'); setLabel(''); setAlsoNew([]);
  }
  function saveRename(connection: AgentConnection) {
    if (!renaming || mutating.current) return;
    const next = renaming.label.trim();
    if (!next || next === connection.label) { setRenaming(null); return; }
    void act(async () => { const { connection: accepted } = await renameAgentConnection(connection.id, next); if (mounted.current) { setRenaming(null); show(accepted); } await reload(); });
  }
  function toggle(connection: AgentConnection, mode: RowMode) {
    setAccess(null); setRenaming(null); setFormError('');
    if (open?.id === connection.id && open.mode === mode) { webhooks.current.delete(connection.id); setOpen(null); return; }
    if (mode === 'projects') setAlsoRow(connection.alsoProjects.map(item => item.id));
    if (mode !== 'webhook') { setOpen({ id: connection.id, mode }); return; }
    // Open at full height with the saved webhook: no loading line and no growth after opening.
    const id = connection.id;
    prefetchWebhook(id).then(webhook => { toast.dismiss('agents:open-webhook'); if (mounted.current) setOpen(current => current?.id === id && current.mode === 'webhook' ? current : { id, mode, webhook }); })
      .catch(failure => {
        webhooks.current.delete(id);
        // The panel never opened, so even a refusal leaves the list and only toasts.
        if (mounted.current) toast.error(userMessage(failure), { id: 'agents:open-webhook' });
      });
  }
  function prefetchWebhook(id: string) {
    let pending = webhooks.current.get(id);
    if (!pending) { pending = loadAgentWebhook(id).then(result => result.webhook); webhooks.current.set(id, pending); pending.catch(() => webhooks.current.delete(id)); }
    return pending;
  }
  function rowActions(connection: AgentConnection) {
    const button = (mode: RowMode, text: string, prefetch?: () => void) => <Button onPointerEnter={prefetch} onFocus={prefetch} variant={open?.id === connection.id && open.mode === mode ? 'default' : 'secondary'} size="sm" disabled={busy} aria-expanded={open?.id === connection.id && open.mode === mode} onClick={() => toggle(connection, mode)}>{text}</Button>;
    return <>
      {connection.status !== 'expired' && button('webhook', 'Webhook', () => void prefetchWebhook(connection.id).catch(() => undefined))}
      {connection.status !== 'expired' && projects.some(item => item.id !== connection.projectId) && button('projects', 'Projects')}
      {connection.clientId === 'other' && data?.mcpUrl && button('reconnect', 'Reconnect')}
      {button('revoke', 'Revoke')}
    </>;
  }
  function rowPanel(connection: AgentConnection, mode: RowMode, webhook: AgentWebhookData | null) {
    const close = () => { webhooks.current.delete(connection.id); setOpen(null); };
    const onKeyDown = (event: KeyboardEvent) => { if (event.key === 'Escape' && !busy) { event.preventDefault(); close(); } };
    if (mode === 'webhook') return <section aria-label="Webhook" className="grid gap-3 text-sm" onKeyDown={onKeyDown}>
      <h3 className="font-medium">Webhook</h3>
      <AgentWebhook connectionId={connection.id} initial={webhook} onClose={close} />
    </section>;
    if (mode === 'projects') {
      const others = projects.filter(item => item.id !== connection.projectId);
      const chosen = alsoRow.filter(id => others.some(item => item.id === id));
      return <section aria-label="Projects" className="grid gap-3 text-sm" onKeyDown={onKeyDown}>
        <h3 className="font-medium">Projects</h3>
        <p className="text-muted-foreground">This agent works in {connection.projectName}. It can also work in the projects you select here, with your permissions in each. It can carry what it reads in one project into another.</p>
        <ProjectChecks projects={others} value={chosen} disabled={busy} onChange={setAlsoRow} />
        <div className="flex flex-wrap gap-2">
          <Button size="sm" disabled={busy} onClick={() => void act(async () => {
            const { connection: accepted } = await setAgentConnectionProjects(connection.id, chosen)
              .catch(failure => { throw new Error(`Couldn't change the projects of ${connection.label}: ${userMessage(failure)}`); });
            if (mounted.current) { close(); show(accepted); }
            await reload();
          })}>Save projects</Button>
          <Button size="sm" variant="ghost" disabled={busy} onClick={close}>Cancel</Button>
        </div>
      </section>;
    }
    if (mode === 'revoke') return <ConfirmInline label={`Revoke ${connection.label}`}
      message={`Revoke ${connection.label}? It loses access to ${projectNames(connection)}. The token stops working and Studio stops sending events. You cannot undo this.`}
      confirmLabel="Revoke access" busy={busy} onCancel={close} onConfirm={() => void act(async () => {
        try { await revokeAgentAccess(connection.id); }
        catch (failure) { throw new Error(`Couldn't revoke ${connection.label}: ${userMessage(failure)}`); }
        if (mounted.current) { close(); show({ ...connection, status: 'revoked' }); }
        await reload();
      }, 'agents:revoke')} />;
    return <section aria-label="Replace token" className="grid gap-3 text-sm" onKeyDown={onKeyDown}>
      <h3 className="font-medium">Replace token</h3>
      <p className="text-muted-foreground">Studio creates a new token. The current token stops working immediately. Put the new token in your agent. The webhook stays.</p>
      <div className="flex flex-wrap gap-2">
        <Button size="sm" disabled={busy} onClick={() => void act(async () => { setProvider('other'); await saveAccess(() => reconnectAgentAccess(connection.id)); }, 'agents:replace-token')}>Replace token</Button>
        <Button size="sm" variant="ghost" autoFocus disabled={busy} onClick={close}>Cancel</Button>
      </div>
    </section>;
  }
  function title(connection: AgentConnection) {
    if (renaming?.id === connection.id) return <Input aria-label="Connection name" autoFocus value={renaming.label} maxLength={LABEL_MAX} disabled={busy} className="-my-1.5 -ml-2.5 h-8 w-72 max-w-full"
      onChange={event => setRenaming({ id: connection.id, label: event.target.value })}
      onBlur={() => saveRename(connection)}
      onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); saveRename(connection); } else if (event.key === 'Escape') { event.preventDefault(); setRenaming(null); } }} />;
    // ponytail: the name is the rename control; a pencil marks it on hover, focus and touch.
    return <button type="button" className="group inline-flex max-w-full items-center gap-1.5 rounded-sm text-left hover:underline focus-visible:outline-2 focus-visible:outline-offset-2" aria-label={`Rename ${connection.label}`} title="Rename" disabled={busy}
      onClick={() => { setOpen(null); setRenaming({ id: connection.id, label: connection.label }); }}>
      <span className="truncate">{connection.label}</span>
      <Pencil size={13} aria-hidden="true" className="shrink-0 text-muted-foreground opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100 [@media(hover:none)]:opacity-100" />
    </button>;
  }
  const tokenBlock = access && <div role="group" aria-label="New access token" className="grid grid-cols-1 gap-3">
    <SettingsRow label="Token" control={
      <Button variant="outline" size="sm" className="max-w-full gap-2 font-mono" disabled={busy} aria-label={copied ? 'Token copied' : 'Copy token'} title={copied ? 'Copied' : 'Copy token'} onClick={() => void act(async () => {
        try { await navigator.clipboard.writeText(access.token); toast.dismiss('agents:copy-token'); if (mounted.current) setCopied(true); }
        catch { if (mounted.current) setTokenShown(true); toast.error('Studio cannot copy the token. Select the token and copy it.', { id: 'agents:copy-token' }); }
      })}><code className="min-w-0 truncate select-all">{tokenShown ? access.token : '•'.repeat(32)}</code>{copied ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}</Button>} />
    <p className="text-muted-foreground">Copy the token now. Studio shows the token only one time.</p>
    <div className="grid gap-2">
      <p>In your agent, add a remote MCP server. Use these values:</p>
      <ul className="list-disc pl-5 text-muted-foreground">
        <li>Address: <code className="font-mono">{access.mcpUrl}</code></li>
        <li>Header: <code className="font-mono">Authorization: Bearer &lt;token&gt;</code></li>
      </ul>
      <p className="text-muted-foreground">The status is "Waiting for agent handshake" until the agent calls the server. An agent in the cloud cannot connect to a <code className="font-mono">localhost</code> address. Give the agent a public address for this instance.</p>
    </div>
    <Button variant="secondary" className="justify-self-start" disabled={busy} onClick={closeSetup}>Done</Button>
  </div>;

  return <section aria-label="Agent connections" className="grid grid-cols-1 gap-5" aria-busy={busy}>
    <PanelContentHeader title={adding ? 'Connect agent' : 'Agents'} actions={<PanelAddAction label="Connect agent" open={adding} disabled={busy || (!adding && (!data?.mcpUrl || !projects.length))} onToggle={() => { if (adding) closeSetup(); else { setAdding(true); setOpen(null); setFormError(''); } }} />} />
    {formError && <p role="alert" className="text-sm text-destructive">{formError}</p>}
    {!data && (refusal || loadError) && <p role="alert" className="text-sm text-destructive">{refusal || loadError}</p>}
    {!data && !refusal && !loadError && <LoadingPulse label="Loading connections…" />}
    {!data && !refusal && loadError && <Button variant="secondary" size="sm" className="justify-self-start" onClick={() => void act(reload)}>Try again</Button>}
    {!data && tokenBlock}
    {data && <>
      {!data.mcpUrl ? <SettingsStatus label="Agent connections" description="Not configured" /> : <div className="grid grid-cols-1 gap-4 text-sm">
        <DividedList as="div" card><SettingsRow label="MCP server" control={
          <Button variant="outline" size="sm" className="max-w-full gap-2 font-mono" aria-label={copiedUrl ? 'MCP server copied' : 'Copy MCP server'} title={copiedUrl ? 'Copied' : 'Copy MCP server'} onClick={async () => {
            try { await navigator.clipboard.writeText(data.mcpUrl!); toast.dismiss('agents:copy-address'); if (mounted.current) setCopiedUrl(true); }
            catch { toast.error('Studio cannot copy the MCP server address. Select the address and copy it.', { id: 'agents:copy-address' }); }
          }}><code className="min-w-0 truncate">{data.mcpUrl}</code>{copiedUrl ? <Check size={14} aria-hidden="true" /> : <Copy size={14} aria-hidden="true" />}</Button>
        } /></DividedList>
        {adding && <div role="group" aria-label="Connect agent" className={formClass}>
          {!access && clients.length > 1 && <Choice label="Agent client" items={clients.map(item => ({ id: item.value, name: item.label, icon: item.glyph }))} value={provider} disabled={busy} onValueChange={value => { if (!clients.some(client => client.value === value)) return; setProvider(value as AgentProvider); setCopied(false); }} />}
          {!access && (provider !== 'other' ? <p>Add this MCP server in {selected.label}. Sign in to your instance. Then approve the projects it works in.</p> : <>
            <p className="text-muted-foreground">Agents with sign-in (Claude, ChatGPT, Grok Bot, Cursor) do not use a token. Add the MCP server address in the agent. The agent opens Studio. Approve the connection in Studio. The connection then shows in this list. Create a token only if the agent asks for a header.</p>
            <Field label="Name"><Input value={label} maxLength={LABEL_MAX} placeholder="Grok Bot" disabled={busy} onChange={event => setLabel(event.target.value)} /></Field>
            <Choice label="Project" items={projects} value={project?.id ?? ''} disabled={busy || !projects.length} empty={!projects.length ? 'No authorized projects' : undefined} onValueChange={setProjectId} />
            {project && projects.length > 1 && <ProjectChecks projects={projects.filter(item => item.id !== project.id)} value={alsoNew.filter(id => id !== project.id)} disabled={busy} onChange={setAlsoNew} />}
            <p className="text-muted-foreground">The agent uses your permissions in each project you select. It works in the first project unless it names another.</p>
            <Button className="justify-self-start" disabled={busy || !project || !label.trim()} onClick={() => { if (project) void act(() => saveAccess(() => createAgentAccess(project.id, alsoNew.filter(id => id !== project.id), provider, label.trim()))); }}>Create token</Button>
          </>)}
          {tokenBlock}
        </div>}
      </div>}
      {!adding && data.mcpUrl && !projects.length && <SettingsStatus label="No projects available" />}
      {!adding && data.mcpUrl && projects.length > 0 && !data.connections.some(connection => connection.orgId === orgId && connection.status !== 'revoked') && <SettingsStatus label="No agents connected" />}
      {!adding && <DividedList card>{data.connections.filter(connection => connection.orgId === orgId && connection.status !== 'revoked').map(connection => <DetailRow key={connection.id} icon={providers.find(item => item.value === data.oauthClients.find(client => client.clientId === connection.clientId)?.provider)?.glyph ?? <Plug size={16} />} title={title(connection)} meta={`${statuses[connection.status]} · ${projectNames(connection)}`} actions={rowActions(connection)} panel={open?.id === connection.id && rowPanel(connection, open.mode, open.webhook ?? null)}>
        {connection.lastUsedAt && <p className="text-sm text-muted-foreground">Last used {new Date(connection.lastUsedAt).toLocaleString()}</p>}
      </DetailRow>)}</DividedList>}
    </>}
  </section>;
}

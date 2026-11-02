import { useEffect, useRef, useState } from 'react';
import { Check, Copy, Plug } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { PageTabs } from './components/PageTabs';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { EvidenceDisclosure } from './components/EvidenceDisclosure';
import { Choice, Field } from './admin/AdminControls';
import {
  createAgentAccess, loadAgentConnections, reconnectAgentAccess, revokeAgentAccess,
  type AgentAccess, type AgentConnection, type AgentConnectionsData,
} from './agent-connections';
import { agentClients, cloudUnreachable, reachableFromCloud, rememberAgent, rememberedAgent, setupPrompt, signInStep } from './agent-setup.mjs';

const bearer = 'other';
const tabs = [...agentClients.map(({ value, label }) => ({ value, label })), { value: bearer, label: 'Other MCP client' }];
const statuses = { pending: 'Waiting for agent handshake', connected: 'Connected', expired: 'Expired', revoked: 'Revoked' };

/** Turns `backtick` spans into inline code, as the install docs do. */
function InlineText({ text }: { text: string }) {
  return <>{text.split('`').map((part, index) => index % 2 ? <code key={index} className="font-mono">{part}</code> : part)}</>;
}

/** A command or prompt with its copy button, like the install docs' command line. Prose wraps at words in the body font. */
function CommandLine({ label, copyLabel, text, copied, disabled, onCopy, prose = false }: { label: string; copyLabel: string; text: string; copied: boolean; disabled: boolean; onCopy: () => void; prose?: boolean }) {
  return <div className="flex min-w-0 items-start gap-2 rounded-md border border-border bg-[var(--surface-control)] p-1.5 pl-3">
    <pre aria-label={label} className={`min-w-0 flex-1 whitespace-pre-wrap [overflow-wrap:anywhere] py-1 text-sm ${prose ? 'font-sans' : 'font-mono'}`}>{text}</pre>
    <Button variant="ghost" size="icon-sm" aria-label={copied ? 'Copied' : copyLabel} title={copied ? 'Copied' : copyLabel} disabled={disabled} onClick={onCopy}>{copied ? <Check /> : <Copy />}</Button>
  </div>;
}

/** The Connect your agent section of Settings, Agents. `reload` changes when the page's refresh is pressed. */
export function AgentConnections({ orgId, reload }: { orgId: string; reload: number }) {
  const { session } = useAuth();
  const [data, setData] = useState<AgentConnectionsData | null>(null);
  const [client, setClient] = useState(() => rememberedAgent(session.user.id));
  const [projectId, setProjectId] = useState<string | null>(null);
  /** `reconnected` tokens belong to a row in the list, not to the setup guide. */
  const [access, setAccess] = useState<(AgentAccess & { reconnected?: boolean }) | null>(null);
  const [confirm, setConfirm] = useState<{ connection: AgentConnection; action: 'reconnect' | 'revoke' } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [copied, setCopied] = useState<string | null>(null);
  /** Whether the setup guide folds under "Connect another agent": an agent was connected when the page loaded. */
  const [collapsible, setCollapsible] = useState<boolean | null>(null);
  const mounted = useRef(false);
  const mutating = useRef(false);
  const loadGeneration = useRef(0);
  const projects = session.projects.filter(project => project.orgId === orgId);
  const project = projectId === null ? projects[0] : projects.find(item => item.id === projectId);
  const setup = agentClients.find(item => item.value === client);
  const signIn = setup && (data?.clientRegistration || data?.oauthClients.some(item => item.provider === setup.provider));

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
  useEffect(() => { if (reload) void act(refresh); }, [reload]);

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
      if (mounted.current && !signal?.aborted && generation === loadGeneration.current) {
        setData(next); setError('');
        // Decided once per visit, so a refresh mid-handshake doesn't fold the guide away.
        setCollapsible(previous => previous ?? next.connections.some(connection => connection.orgId === orgId && connection.status === 'connected'));
      }
    } catch (failure) {
      if (generation === loadGeneration.current) throw failure;
    }
  }
  function copy(text: string, target: string) {
    void act(async () => {
      try { await navigator.clipboard.writeText(text); if (mounted.current) setCopied(target); }
      catch { throw new Error('Could not copy. Select the text and copy it manually.'); }
    });
  }
  /** Remembers the agent a person used, like Studio's agent handoff picker. */
  function rememberPick(agent: string) { rememberAgent(session.user.id, agent); }
  async function saveAccess(operation: () => Promise<AgentAccess>, reconnected = false) {
    setAccess(null); setCopied(null);
    const next = await operation();
    if (!mounted.current) return;
    setAccess({ ...next, reconnected }); setConfirm(null);
    await refresh();
  }
  const token = access && <div role="group" aria-label="New access token" className="grid gap-3 text-sm">
    <Field label="Access token"><Input type="password" readOnly autoComplete="off" value={access.token} /></Field>
    <p>Copy this token into your MCP client. It is shown once and cleared when you leave this page.</p>
    <div className="flex flex-wrap gap-2">
      <Button variant="secondary" disabled={busy} onClick={() => copy(access.token, 'token')}>{copied === 'token' ? 'Copied' : 'Copy token'}</Button>
      <Button variant="ghost" disabled={busy} onClick={() => setAccess(null)}>Done</Button>
    </div>
  </div>;

  const connections = data?.connections.filter(connection => connection.orgId === orgId) ?? [];
  const guide = !data ? null : !data.mcpUrl ? <p role="status" className="text-sm">Agent connections are not configured for this instance.</p> : <div className="grid gap-4 text-sm text-[var(--text-primary)]">
        <Field label="MCP server"><Input readOnly value={data.mcpUrl} /></Field>
        {data.clientRegistration && <div className="grid gap-2">
          <p>Paste this prompt into your agent:</p>
          <CommandLine prose label="Agent setup prompt" copyLabel="Copy prompt" text={setupPrompt(window.location.origin)} copied={copied === 'prompt'} disabled={busy} onCopy={() => copy(setupPrompt(window.location.origin), 'prompt')} />
          <p className="text-muted-foreground">Or set it up yourself:</p>
        </div>}
        <PageTabs ariaLabel="Your coding agent" value={client} onChange={value => { setClient(value); setAccess(null); setConfirm(null); setCopied(null); }} items={tabs.map(item => ({ ...item, disabled: busy }))} />
        {setup ? setup.cloud && !reachableFromCloud(data.mcpUrl) ? <p role="status">{cloudUnreachable(setup.label)}</p> : signIn ? <ol aria-label={`${setup.label} setup`} className="list-decimal space-y-3 pl-5 marker:text-muted-foreground">
          <li><div className="grid gap-2">
            <span><InlineText text={setup.add} /></span>
            {setup.open && <Button className="justify-self-start" disabled={busy} onClick={() => { rememberPick(setup.value); window.location.assign(setup.open!(data.mcpUrl!)); }}>Open in {setup.label}</Button>}
            {setup.openFallback && <span className="text-muted-foreground"><InlineText text={setup.openFallback} /></span>}
            <CommandLine label={`${setup.label} ${setup.copyLabel.replace('Copy ', '')}`} copyLabel={setup.copyLabel} text={setup.command(data.mcpUrl)} copied={copied === setup.value} disabled={busy} onCopy={() => { rememberPick(setup.value); copy(setup.command(data.mcpUrl!), setup.value); }} />
          </div></li>
          <li><InlineText text={`${signInStep} ${setup.signIn}`} /></li>
        </ol> : <p>Native OAuth setup for {setup.label} is not configured on this instance. Choose Other MCP client to connect with a bearer token.</p> : <>
          <Choice label="Project" items={projects} value={project?.id ?? ''} disabled={busy || !projects.length} empty={!projects.length ? 'No authorized projects' : undefined} onChange={event => { setProjectId(event.target.value); setAccess(null); }} />
          <p>The agent can use your existing permissions in this project. Use a client that accepts a bearer token.</p>
          {!access && <Button className="justify-self-start" disabled={busy || !project} onClick={() => { if (project) void act(() => saveAccess(() => createAgentAccess(project.id, bearer))); }}>Create MCP access token</Button>}
        </>}
        {!access?.reconnected && token}
      </div>;
  return <section aria-labelledby="agents-connect-heading" className="grid gap-3" aria-busy={busy}>
    <h3 id="agents-connect-heading" className="text-sm font-medium">Connect your agent</h3>
    <p className="text-sm text-muted-foreground">Let your agent use this workspace over MCP.</p>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading connections…</p>}
    {data && <>
      {connections.length > 0 && <DividedList>{connections.map(connection => <DetailRow key={connection.id} icon={<Plug size={16} />} title={connection.label} meta={`${statuses[connection.status]} · ${connection.projectName}`} actions={connection.status !== 'revoked' && <>
        {connection.clientId === 'other' && <Button variant="ghost" size="sm" disabled={busy || !data.mcpUrl} onClick={() => { setAccess(null); setConfirm({ connection, action: 'reconnect' }); }}>Reconnect</Button>}
        <Button variant="ghost" size="sm" disabled={busy} onClick={() => { setAccess(null); setConfirm({ connection, action: 'revoke' }); }}>Revoke</Button>
      </>}>
        {connection.lastUsedAt && <p className="text-sm text-muted-foreground">Last used {new Date(connection.lastUsedAt).toLocaleString()}</p>}
        {confirm?.connection.id === connection.id && <div className="grid gap-3 text-sm">
          <p>{confirm.action === 'reconnect' ? 'Replace this connection’s token? Its previous token will stop working.' : 'Revoke this agent’s access to the project?'}</p>
          <div className="flex flex-wrap gap-2"><Button size="sm" variant={confirm.action === 'revoke' ? 'destructive' : 'secondary'} disabled={busy} onClick={() => void act(async () => {
            if (confirm.action === 'reconnect') await saveAccess(() => reconnectAgentAccess(connection.id), true);
            else { await revokeAgentAccess(connection.id); if (mounted.current) setConfirm(null); await refresh(); }
          })}>{confirm.action === 'reconnect' ? 'Replace token' : 'Revoke access'}</Button><Button size="sm" variant="ghost" disabled={busy} onClick={() => setConfirm(null)}>Cancel</Button></div>
        </div>}
      </DetailRow>)}</DividedList>}
      {access?.reconnected && token}
      {collapsible ? <EvidenceDisclosure label="Connect another agent">{guide}</EvidenceDisclosure> : guide}
    </>}
  </section>;
}

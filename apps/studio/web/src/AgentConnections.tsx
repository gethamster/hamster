import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { MoreHorizontal, Pencil, Plug } from 'lucide-react';
import { useAuth } from './auth/AuthBoundary';
import { settingsQueryKey } from './workspace-query-keys.mjs';
import { Button } from './components/ui/button';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from './components/ui/dropdown-menu';
import { CopyValue } from './components/CopyValue';
import { sendOnboardingEvent } from './onboarding-beacon';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsActions, SettingsRow, SettingsStatus } from './components/SettingsSection';
import { ClaudeGlyph, GrokGlyph, OpenAIGlyph } from './components/brand-glyphs';
import { LoadingPulse } from './components/LoadingPulse';
import { Choice, Field, formClass, reloadWarning } from './admin/AdminControls';
import { AgentWebhook } from './AgentWebhook';
import { AgentUpdates } from './AgentUpdates';
import { ConnectAgentPanel } from './ConnectAgentPanel';
import { SlackAccounts } from './SlackAccounts';
import { SlackDirectMessages } from './SlackDirectMessages';
import { loadSlackDirectMessages, type SlackDirectMessages as SlackDirectMessagesState } from './chat';
import { isStudioHeldConnection, shownAgentConnections } from './agent-connection-list.mjs';
import { levelMeaning, NotificationLevel, type NotificationProfile } from './NotificationLevel';
import { ProjectChecks } from './components/ProjectChecks';
import {
  createAgentAccess, loadAgentConnections, loadAgentWebhook, reconnectAgentAccess, renameAgentConnection, revokeAgentAccess, saveNotificationProfile, setAgentConnectionProjects,
  type AgentAccess, type AgentConnection, type AgentWebhook as AgentWebhookData, type AgentConnectionsData, type AgentProvider, type UpdatesState,
} from './agent-connections';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';
import { runAction } from './run-action';
import { PRODUCT_NAME } from './product-name.mjs';
import { dateAndTime } from './reader-dates.mjs';

const providers: { value: AgentProvider; label: string; glyph: ReactNode }[] = [
  { value: 'claude', label: 'Claude', glyph: <ClaudeGlyph size={16} /> }, { value: 'openai', label: 'OpenAI', glyph: <OpenAIGlyph size={16} /> },
  { value: 'grok', label: 'Grok', glyph: <GrokGlyph size={16} /> }, { value: 'other', label: 'Other MCP client', glyph: <Plug size={16} /> },
];
const LABEL_MAX = 120;
const PROJECT_SHARING = 'The agent can share information between selected projects.';
type RowMode = 'webhook' | 'projects' | 'reconnect' | 'revoke';
const statuses = { pending: 'Waiting for agent handshake', connected: 'Connected', expired: 'Expired', revoked: 'Revoked' };

/** A connection's first project, then the further projects it covers. */
function projectNames(connection: AgentConnection) {
  return [connection.projectName, ...(connection.alsoProjects ?? []).map(item => item.name)].join(', ');
}

function isLocalAddress(address: string) {
  try { const host = new URL(address).hostname; return host === 'localhost' || host.endsWith('.localhost') || /^127\./.test(host) || ['0.0.0.0', '[::1]', '[::]'].includes(host); }
  catch { return false; }
}

export function AgentConnections({ orgId }: { orgId: string }) {
  const { session } = useAuth();
  const userId = session.user.id;
  const queryClient = useQueryClient();
  const connectionsKey = useMemo(() => settingsQueryKey('', '', userId, 'agent-connections'), [userId]);
  const slackKey = useMemo(() => settingsQueryKey(orgId, '', userId, 'slack-dm'), [orgId, userId]);
  const [provider, setProvider] = useState<AgentProvider>('other');
  const [showManualUrl, setShowManualUrl] = useState(false);
  const [showTokenForm, setShowTokenForm] = useState(false);
  // The projects ticked for a new token (null until the person ticks one), and the further projects of the row whose projects are open.
  const [tickedNew, setTickedNew] = useState<string[] | null>(null);
  const [alsoRow, setAlsoRow] = useState<string[]>([]);
  // The new token, with the server address it goes with: a refused reload drops the list, never a token shown once.
  const [access, setAccess] = useState<(AgentAccess & { mcpUrl: string }) | null>(null);
  // One expanded row task at a time, across all rows.
  const [open, setOpen] = useState<{ id: string; mode: RowMode; webhook?: AgentWebhookData | null } | null>(null);
  const [busy, setBusy] = useState(false);
  // Why no list is loaded: the first load failed (Try again), or a read was refused and the list was dropped (no retry can pass; kept until a good load).
  const [loadError, setLoadError] = useState('');
  const [refusal, setRefusal] = useState('');
  // A rejected form submission stays beside the operation that submitted it.
  const [formError, setFormError] = useState('');
  const [profileUncertain, setProfileUncertain] = useState<{ scope: { orgId: string }; target: string; message: string } | null>(null);
  const errorId = useId();
  const connectId = useId();
  const formFeedback = formError && <p id={errorId} role="alert" className="text-sm text-destructive">{formError}</p>;
  const [label, setLabel] = useState('');
  const [renaming, setRenaming] = useState<{ id: string; label: string } | null>(null);
  /** Counts disconnected Slack accounts, so the direct-message row is read again after one. */
  const [slackChange, setSlackChange] = useState(0);
  const mounted = useRef(true);
  const currentScope = useRef({ orgId });
  if (currentScope.current.orgId !== orgId) currentScope.current = { orgId };
  const scope = currentScope.current;
  const [updatesChange, setUpdatesChange] = useState<{ orgId: string; scope: typeof scope; state?: UpdatesState }>();
  const updatesChanged = useCallback((state?: UpdatesState) => {
    if (mounted.current && currentScope.current === scope) setUpdatesChange({ orgId, scope, state });
  }, [orgId, scope]);
  // Saved webhooks, loaded when the pointer or focus reaches a Webhook button, so a click opens at once.
  const webhooks = useRef(new Map<string, Promise<AgentWebhookData | null>>());
  const mutating = useRef(false);

  function listFailed(failure: unknown, started: boolean) {
    if (!mounted.current) return;
    const shown = queryClient.getQueryData(connectionsKey) != null;
    const outcome = failedReadOutcome(failure, { shown, started });
    if (outcome === 'refused') {
      queryClient.setQueryData(connectionsKey, null);
      setRefusal(userMessage(failure));
      setLoadError('');
    } else if (outcome === 'in-place') {
      setLoadError(userMessage(failure));
    } else if (outcome === 'toast') {
      reloadWarning('agent connections', 'agents:reload', failure);
    }
  }

  const connectionsQuery = useQuery<AgentConnectionsData | null>({
    queryKey: connectionsKey,
    staleTime: 30_000,
    retry: false,
    refetchInterval: busy ? false : 10_000,
    refetchIntervalInBackground: false,
    queryFn: async ({ signal }) => {
      try {
        const next = await loadAgentConnections(signal);
        if (mounted.current && !signal.aborted) {
          setLoadError('');
          setRefusal('');
        }
        return next;
      } catch (failure) {
        if (mounted.current && !signal.aborted) {
          listFailed(failure, false);
        }
        throw failure;
      }
    },
  });
  const slackQuery = useQuery<SlackDirectMessagesState | null>({
    queryKey: slackKey,
    staleTime: 30_000,
    retry: false,
    refetchInterval: busy ? false : 10_000,
    refetchIntervalInBackground: false,
    queryFn: ({ signal }) => loadSlackDirectMessages(orgId, signal).catch(() => null),
  });

  const data = connectionsQuery.data ?? null;
  const slack = slackQuery.data ?? null;
  const projects = session.projects.filter(project => project.orgId === orgId && !project.archived);
  const ticked = (tickedNew ?? (projects.length === 1 ? [projects[0].id] : [])).filter(id => projects.some(item => item.id === id));
  const selected = providers.find(item => item.value === provider)!;
  const clients = providers.filter(item => item.value === 'other' || data?.oauthClients.some(client => client.provider === item.value));

  useEffect(() => {
    mounted.current = true;
    sendOnboardingEvent('agent_connections_opened', { orgId });
    return () => { mounted.current = false; };
  }, []);

  useEffect(() => {
    setLoadError('');
    setRefusal('');
  }, [connectionsKey]);

  async function act(operation: () => Promise<void>, toastId?: string, onUncertain?: (message: string) => void) {
    if (mutating.current) return;
    mutating.current = true;
    setBusy(true); setFormError(''); setProfileUncertain(null);
    try { await runAction(operation, {
      toastId,
      describe: failure => mounted.current && currentScope.current === scope ? userMessage(failure) : null,
      onFormError: message => { if (mounted.current && currentScope.current === scope) setFormError(message); },
      onUncertain: onUncertain ? message => { if (mounted.current && currentScope.current === scope) onUncertain(message); } : undefined,
    }); }
    finally { mutating.current = false; if (mounted.current) setBusy(false); }
  }
  async function saveAccess(operation: () => Promise<AgentAccess>) {
    setAccess(null);
    const next = await operation();
    if (!mounted.current) return;
    setAccess({ ...next, mcpUrl: data?.mcpUrl ?? '' }); setOpen(null);
    await reload();
  }
  // A read the person started: Try again, or the reload after their own change. After a change the list is on screen and
  // already shows what the server confirmed, so a failure only warns that the rest may be out of date.
  async function reload(refreshUpdates = true) {
    if (refreshUpdates) updatesChanged();
    void slackQuery.refetch();
    try { await connectionsQuery.refetch({ throwOnError: true }); } catch (failure) { listFailed(failure, true); }
  }
  /** Shows one connection as the server just confirmed it, before the reload. */
  function show(changed: AgentConnection) {
    queryClient.setQueryData<AgentConnectionsData | null>(connectionsKey, current => current && { ...current, connections: current.connections.map(item => item.id === changed.id ? changed : item) });
  }

  function closeSetup() {
    setShowManualUrl(false); setShowTokenForm(false); setAccess(null); setOpen(null); setFormError(''); setProvider('other'); setLabel(''); setTickedNew(null);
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
    const button = (mode: RowMode, text: string, prefetch?: () => void) => <Button onPointerEnter={prefetch} onFocus={prefetch} variant="secondary" size="sm" disabled={busy} aria-expanded={open?.id === connection.id && open.mode === mode} onClick={() => toggle(connection, mode)}>{text}</Button>;
    const editable = connection.status !== 'expired' && !isStudioHeldConnection(connection.clientId);
    const profile = connection.profile ?? 'all';
    return <>
      <NotificationLevel id={`connection-notifications-${connection.id}`} levels={data?.levels} value={profile} disabled={busy || connection.status === 'revoked'}
          onChange={(next: NotificationProfile) => void act(async () => {
            const state = await saveNotificationProfile(orgId, connection.id, next);
            if (mounted.current && currentScope.current === scope) show({ ...connection, profile: next });
            updatesChanged(state);
            await reload(false);
          }, 'agents:notification-profile', message => setProfileUncertain({ scope, target: connection.id, message }))} />
      {editable && button('webhook', 'Webhook', () => void prefetchWebhook(connection.id).catch(() => undefined))}
      {editable && projects.some(item => item.id !== connection.projectId) && button('projects', 'Projects')}
      <DropdownMenu>
        <DropdownMenuTrigger render={<Button variant="ghost" size="icon-sm" disabled={busy} />} aria-label={`More actions for ${connection.label}`} title="More actions">
          <MoreHorizontal aria-hidden="true" />
        </DropdownMenuTrigger>
        <DropdownMenuContent aria-label={`Actions for ${connection.label}`} side="bottom" align="end">
          {connection.clientId === 'other' && data?.mcpUrl && <DropdownMenuItem disabled={busy} onClick={() => toggle(connection, 'reconnect')}>Replace token</DropdownMenuItem>}
          <DropdownMenuItem variant="destructive" disabled={busy} onClick={() => toggle(connection, 'revoke')}>Revoke</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </>;
  }
  function rowPanel(connection: AgentConnection, mode: RowMode, webhook: AgentWebhookData | null) {
    const close = () => { webhooks.current.delete(connection.id); setOpen(null); };
    const onKeyDown = (event: KeyboardEvent) => { if (event.key === 'Escape' && !busy) { event.preventDefault(); close(); } };
    if (mode === 'webhook') return <section aria-label="Webhook" className="grid gap-3 text-sm" onKeyDown={onKeyDown}>
      <AgentWebhook
        connectionId={connection.id}
        initial={webhook}
        onClose={close}
        onSaved={({ webhook: saved, tested }) => {
          toast.success(
            tested
              ? `Test delivered to ${saved?.host ?? 'webhook'}.`
              : 'Webhook settings saved.',
          );
        }}
        onChanged={updatesChanged}
      />
    </section>;
    if (mode === 'projects') {
      const chosen = alsoRow.filter(id => id !== connection.projectId && projects.some(item => item.id === id));
      return <section aria-label="Projects" aria-describedby={formError ? errorId : undefined} className="grid gap-3 text-sm" onKeyDown={onKeyDown}>
        <p className="text-muted-foreground">{PROJECT_SHARING}</p>
        <ProjectChecks projects={projects} value={chosen} home={connection.projectId} disabled={busy} hideLegend onChange={setAlsoRow} />
        {formFeedback}
        <SettingsActions>
          <Button size="sm" variant="ghost" disabled={busy} onClick={close}>Cancel</Button>
          <Button size="sm" disabled={busy} onClick={() => void act(async () => {
            const { connection: accepted } = await setAgentConnectionProjects(connection.id, chosen)
              .catch(failure => { throw new Error(`Couldn't change the projects of ${connection.label}: ${userMessage(failure)}`); });
            if (mounted.current) { close(); show(accepted); }
            await reload();
          })}>Save projects</Button>
        </SettingsActions>
      </section>;
    }
    if (mode === 'revoke') return <ConfirmInline label={`Revoke ${connection.label}`}
      message={`Revoke ${connection.label}? It loses access to ${projectNames(connection)}. The token stops working and ${PRODUCT_NAME} stops sending events. You cannot undo this.`}
      confirmLabel="Revoke access" busy={busy} onCancel={close} onConfirm={() => void act(async () => {
        try { await revokeAgentAccess(connection.id); }
        catch (failure) { throw new Error(`Couldn't revoke ${connection.label}: ${userMessage(failure)}`); }
        if (mounted.current) { close(); show({ ...connection, status: 'revoked' }); }
        await reload();
      }, 'agents:revoke')} />;
    return <ConfirmInline label="Replace token" message="The current token stops working immediately. Put the new token in your agent. The webhook stays."
      confirmLabel="Replace token" busy={busy} onCancel={close} onConfirm={() => void act(async () => { setProvider('other'); await saveAccess(() => reconnectAgentAccess(connection.id)); }, 'agents:replace-token')} />;
  }
  function title(connection: AgentConnection) {
    if (renaming?.id === connection.id) return <Input aria-label="Connection name" aria-invalid={!!formError} aria-describedby={formError ? errorId : undefined} autoFocus value={renaming.label} maxLength={LABEL_MAX} disabled={busy} className="-my-1.5 -ml-2.5 h-8 w-72 max-w-full"
      onChange={event => setRenaming({ id: connection.id, label: event.target.value })}
      onBlur={() => saveRename(connection)}
      onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); saveRename(connection); } else if (event.key === 'Escape') { event.preventDefault(); setRenaming(null); } }} />;
    // ponytail: the name is the rename control; a pencil marks it on hover, focus and touch.
    return <button type="button" className="group inline-flex max-w-full items-center gap-1.5 rounded-sm text-left hover:underline focus-visible:outline-2 focus-visible:outline-offset-2" aria-label={`Rename ${connection.label}`} title="Rename" disabled={busy}
      onClick={() => { setOpen(null); setFormError(''); setRenaming({ id: connection.id, label: connection.label }); }}>
      <span className="truncate">{connection.label}</span>
      <Pencil size={13} aria-hidden="true" className="shrink-0 text-muted-foreground opacity-0 group-hover:opacity-100 group-focus-visible:opacity-100 [@media(hover:none)]:opacity-100" />
    </button>;
  }
  const tokenBlock = access && <fieldset aria-label="New access token" className="m-0 grid min-w-0 grid-cols-1 gap-3 border-0 p-0">
    <SettingsRow label="Token" control={<CopyValue key={access.token} value={access.token} label="Token" secret disabled={busy} toastId="agents:copy-token" onCopy={() => sendOnboardingEvent('agent_kit_command_copied', { orgId })} />} />
    <p className="text-muted-foreground">Copy the token now. {PRODUCT_NAME} shows the token only one time.</p>
    <div className="grid gap-2">
      <p>In your agent, add a remote MCP server. Use these values:</p>
      <ul className="list-disc pl-5 text-muted-foreground">
        <li>Address: <code className="font-mono">{access.mcpUrl || data?.mcpUrl}</code></li>
        <li>Header: <code className="font-mono">Authorization: Bearer &lt;token&gt;</code></li>
      </ul>
      {isLocalAddress(access.mcpUrl) && <p className="text-muted-foreground">An agent in the cloud cannot connect to a <code className="font-mono">localhost</code> address. Give the agent a public address for this instance.</p>}
    </div>
    <Button type="button" size="sm" variant="secondary" className="justify-self-start" disabled={busy} onClick={closeSetup}>Done</Button>
  </fieldset>;

  const orgName = session.organizations.find(org => org.id === orgId)?.name || '';
  const visible = shownAgentConnections(data?.connections, orgId);
  return <section aria-label="Agent connections" className="grid grid-cols-1 gap-5" aria-busy={busy}>
    <PanelContentHeader title="Agents" />
    {profileUncertain?.scope === scope && <p key={profileUncertain.target} role="alert" className="text-sm text-destructive">{profileUncertain.message}</p>}
    {!data && (refusal || loadError) && <p role="alert" className="text-sm text-destructive">{refusal || loadError}</p>}
    {!data && !refusal && !loadError && <LoadingPulse label="Loading connections…" />}
    {!data && !refusal && loadError && <Button variant="secondary" size="sm" className="justify-self-start" onClick={() => void act(reload)}>Try again</Button>}
    {!data && tokenBlock}
    {data && <>
      {!data.mcpUrl ? <SettingsStatus label="MCP server" description="Not configured" /> : <section aria-labelledby={connectId} className="grid grid-cols-1 gap-4 rounded-xl border border-border bg-surface-panel p-4 text-sm">
          <h3 id={connectId} className="m-0 text-sm font-medium">Connect agent</h3>
          {!access && <ConnectAgentPanel connectGuideUrl={data.connectGuideUrl} orgName={orgName} slack={slack} orgId={orgId} variant="settings" />}
          {!access && (
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-border pt-3">
              <Button type="button" variant="ghost" size="sm" className="-ml-2 text-muted-foreground" aria-expanded={showManualUrl} onClick={() => setShowManualUrl(current => !current)}>
                {showManualUrl ? 'Hide manual MCP URL' : 'Manual MCP URL'}
              </Button>
              <Button type="button" variant="ghost" size="sm" className="-ml-2 text-muted-foreground" aria-expanded={showTokenForm} onClick={() => setShowTokenForm(current => !current)}>
                {showTokenForm ? 'Hide bearer token form' : 'Need a bearer token instead?'}
              </Button>
            </div>
          )}
          {!access && showManualUrl && (
            <div className="grid gap-2 rounded-lg border border-border bg-muted/30 p-3">
              <SettingsRow label="MCP server" control={<CopyValue value={data.mcpUrl} label="MCP server" toastId="agents:copy-address" onCopy={() => sendOnboardingEvent('agent_kit_command_copied', { orgId })} />} />
              <p className="text-xs text-muted-foreground">For web connectors (Claude, ChatGPT, Grok) or manual MCP client configuration.</p>
            </div>
          )}
          {(showTokenForm || access) && <form aria-label="Bearer token" aria-describedby={formError ? errorId : undefined} className={formClass} onSubmit={event => { event.preventDefault(); if (!access && ticked.length && label.trim()) void act(() => saveAccess(() => createAgentAccess(ticked[0], ticked.slice(1), provider, label.trim()))); }}>
            {!access && clients.length > 1 && <Choice label="Agent client" items={clients.map(item => ({ id: item.value, name: item.label, icon: item.glyph }))} value={provider} disabled={busy} onValueChange={value => { if (!clients.some(client => client.value === value)) return; setProvider(value as AgentProvider); }} />}
            {!access && (provider !== 'other' ? <p>Add this MCP server in {selected.label}. Sign in to your instance. Then approve the projects it works in.</p> : <>
              <p className="text-muted-foreground">Agents that sign in (Claude, ChatGPT, Grok Bot, Cursor) need no token: add the MCP server address, then approve the connection when the agent opens {PRODUCT_NAME}. Create a token only for an agent that asks for a header.</p>
              <Field label="Name"><Input required value={label} maxLength={LABEL_MAX} placeholder="Grok Bot" disabled={busy} onChange={event => setLabel(event.target.value)} /></Field>
              {projects.length > 0 && <div><ProjectChecks projects={projects} value={ticked} disabled={busy} onChange={setTickedNew} /></div>}
              {projects.length > 1 && <p className="text-muted-foreground">{PROJECT_SHARING}</p>}
              {formFeedback}
              <SettingsActions busy={busy} disabled={!ticked.length || !label.trim()} submitLabel="Create token" busyLabel="Creating…" />
            </>)}
            {tokenBlock}
          </form>}
        </section>}
      {!access && data.mcpUrl && !projects.length && <SettingsStatus label="No projects available" />}
      {!access && data.mcpUrl && projects.length > 0 && !visible.length && <SettingsStatus label="No agents connected" />}
      {!access && data.mcpUrl && <AgentUpdates key={`updates:${orgId}`} orgId={orgId} hasConnectedAgent={visible.some(connection => connection.status === 'connected')} levels={data.levels} change={updatesChange?.scope === scope ? updatesChange : undefined} onChanged={() => void reload(false)} />}
      {!access && data.mcpUrl && <SlackDirectMessages key={`slack:${orgId}:${slackChange}`} orgId={orgId} levels={data.levels} onChanged={updatesChanged} />}
      {!access && data.mcpUrl && <SlackAccounts key={`slack-accounts:${orgId}`} orgId={orgId} userId={session.user.id} onChanged={() => { setSlackChange(current => current + 1); void slackQuery.refetch(); updatesChanged(); }} />}
      {!access && <DividedList card>{visible.map(connection => <DetailRow key={connection.id} icon={providers.find(item => item.value === data.oauthClients.find(client => client.clientId === connection.clientId)?.provider)?.glyph ?? <Plug size={16} />} title={title(connection)} meta={<>{[connection.status !== 'connected' && statuses[connection.status], projectNames(connection), connection.lastUsedAt && `Last used ${dateAndTime(connection.lastUsedAt)}`].filter(Boolean).join(' · ')}{connection.status !== 'revoked' && levelMeaning(data.levels, connection.profile ?? 'all') && <span className="block">{levelMeaning(data.levels, connection.profile ?? 'all')}</span>}</>} actions={rowActions(connection)} panel={open?.id === connection.id ? rowPanel(connection, open.mode, open.webhook ?? null) : renaming?.id === connection.id && formFeedback} />)}</DividedList>}
    </>}
  </section>;
}

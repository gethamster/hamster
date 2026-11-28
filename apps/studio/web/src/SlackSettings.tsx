import { useCallback, useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { ExternalLink, MessageSquare } from 'lucide-react';
import { Button, buttonVariants } from './components/ui/button';
import { Input } from './components/ui/input';
import { toast } from './components/ui/sonner';
import { Field, formClass } from './admin/AdminControls';
import { SettingsRow, SettingsSection, SettingsActions } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsSkeleton } from './components/SettingsSkeleton';
import { cachedSettings, rememberSettings, settingsKey } from './settings-cache';
import { ProjectPicker } from './components/ProjectPicker';
import { StatusPill } from './components/StatusPill';
import { CopyValue } from './components/CopyValue';
import { EvidenceDialog } from './components/EvidenceDialog';
import { Textarea } from './components/ui/textarea';
import { Switch } from './components/ui/switch';
import { isAccessRefusal, isTransientError, userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { authorizeInPopup } from './authorization-window.mjs';
import { cancelChatApp, chooseChatDirectMessages, chooseChatProject, connectChat, disconnectChat, loadChat, loadChatThreadList, resumeChatApp, saveChatCooldown, saveChatThreadList, startChatApp, updateChatApp, type ChatSettings } from './chat';

type Settings = ChatSettings<{ manifest: unknown }>;
type Mode = 'setup' | 'manual' | 'manage' | 'replace' | 'disconnect' | 'update' | null;
const SLACK_APPS = 'https://api.slack.com/apps';
const MAX_COOLDOWN_MINUTES = 1440;
/** How often the page checks Slack setup while it waits for Allow, or for Slack to check a by-hand app's Request URL. */
const SETUP_POLL_MS = 5000;
/** Numbered setup steps: the same look for the guided, by-hand and update paths. */
const stepsClass = 'm-0 grid list-decimal gap-2 pl-5 text-sm marker:text-muted-foreground';

/** Keep an unfinished edit separate from refreshed settings; only blur or Enter commits it. */
function QuietTimeSetting({ minutes, disabled, onSave }: { minutes: number; disabled: boolean; onSave: (minutes: number) => Promise<number> }) {
  const [draft, setDraft] = useState(String(minutes));
  const [error, setError] = useState('');
  const [pending, setPending] = useState(false);
  const previous = useRef(minutes);
  const editing = useRef(false);
  const saving = useRef(false);
  const mounted = useRef(true);
  const id = useId(), errorId = useId();
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useEffect(() => {
    const before = previous.current; previous.current = minutes;
    if (!editing.current) setDraft(current => current === String(before) ? String(minutes) : current);
  }, [minutes]);
  async function commit(input: HTMLInputElement) {
    if (saving.current || disabled) return;
    if (!input.validity.valid) { setError(input.validationMessage); return; }
    const value = input.valueAsNumber;
    if (value === minutes) { setError(''); setDraft(String(minutes)); return; }
    saving.current = true; setPending(true); setError('');
    try {
      const saved = await onSave(value);
      if (mounted.current) setDraft(String(saved));
    } catch (failure) {
      if (mounted.current) setError(userMessage(failure));
    } finally {
      if (mounted.current) { saving.current = false; setPending(false); }
    }
  }
  return <SettingsRow label="Minutes of quiet time" htmlFor={id} controlLayout="inline" control={<Input id={id} name="cooldownMinutes" type="number" min={0} max={MAX_COOLDOWN_MINUTES} step={1} required inputMode="numeric"
    value={draft} disabled={disabled || pending} aria-busy={pending} aria-invalid={!!error} aria-describedby={error ? errorId : undefined} className="w-20"
    onChange={event => { setDraft(event.target.value); setError(''); }} onFocus={() => { editing.current = true; }} onBlur={event => { editing.current = false; void commit(event.currentTarget); }}
    onKeyDown={event => { if (event.key === 'Enter') { event.preventDefault(); void commit(event.currentTarget); } }} />}>
    {error && <p id={errorId} role="alert" className="text-sm text-destructive">{error}</p>}
  </SettingsRow>;
}

/** A command or address to copy: the text in code, and one button. */
function CopyCode({ text, what }: { text: string; what: string }) {
  return <CopyValue value={text} label={what} toastId={`slack:copy:${what}`} />;
}

const external = (href: string, label: string, variant: 'default' | 'outline' | 'ghost' = 'outline') =>
  <a className={buttonVariants({ size: 'sm', variant })} href={href} target="_blank" rel="noreferrer">{label}<ExternalLink size={14} /></a>;

/**
 * Settings → Integrations → Slack: the organization's own internal Slack app (scopes/slack-direct-path-v1.md).
 * Usual setup: paste one Slack configuration token, then allow the app in Slack; Studio makes the app.
 * By hand: create it from the manifest and paste its bot token and signing secret.
 */
function ThreadListChannel({ orgId, appName, busy, act }: {
  orgId: string;
  appName: string;
  busy: boolean;
  act: (
    operation: () => Promise<void>,
    toastId?: string,
    success?: { id: string; message: () => string | null },
  ) => Promise<unknown>;
}) {
  const [channel, setChannel] = useState('');
  const [saved, setSaved] = useState('');
  const [options, setOptions] = useState<{ id: string; name: string }[] | null>(null);
  const [optionsError, setOptionsError] = useState('');
  const [problem, setProblem] = useState('');
  const [unlinked, setUnlinked] = useState(0);
  const [refreshing, setRefreshing] = useState(false);
  const alive = useRef(true);
  const channelRef = useRef('');
  const savedRef = useRef('');
  const names = useRef(new Map<string, string>());
  const ticket = useRef(0);
  const flight = useRef<AbortController | null>(null);
  channelRef.current = channel;
  savedRef.current = saved;
  const read = useCallback((keepDraft: boolean) => {
    const mine = ++ticket.current;
    flight.current?.abort();
    const controller = new AbortController();
    flight.current = controller;
    return loadChatThreadList(orgId, controller.signal)
      .then(data => {
        if (!alive.current || mine !== ticket.current) return;
        const nextOptions = data.options ?? [];
        for (const option of nextOptions) names.current.set(option.id, option.name);
        const nextSaved = data.channel ?? '';
        const previousSaved = savedRef.current;
        setOptions(nextOptions);
        setOptionsError(data.optionsError ?? '');
        setProblem(data.problem ?? '');
        setUnlinked(data.unlinked ?? 0);
        setSaved(nextSaved);
        // A choice the admin has not saved stays put. Refresh still replaces the saved channel.
        if (!keepDraft || channelRef.current === previousSaved) setChannel(nextSaved);
      })
      .catch(err => {
        if (!alive.current || mine !== ticket.current || controller.signal.aborted) return;
        setOptionsError(userMessage(err));
      });
  }, [orgId]);
  useEffect(() => {
    alive.current = true;
    void read(false);
    return () => { alive.current = false; flight.current?.abort(); };
  }, [read]);
  const refresh = () => {
    setRefreshing(true);
    void read(true).finally(() => { if (alive.current) setRefreshing(false); });
  };
  const save = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const next = channel.trim();
    // The action id is dismissed a frame after success, so the confirmation uses its own id.
    let said = '';
    void act(async () => {
      const result = await saveChatThreadList(orgId, next || null);
      if (!alive.current) return;
      const value = result.channel ?? '';
      setChannel(value);
      setSaved(value);
      said = value ? 'Thread list channel saved.' : 'Thread list turned off.';
    }, 'slack:thread-list', { id: 'slack:thread-list:saved', message: () => said || null });
  };
  const listed = options ?? [];
  const extras: { id: string; name: string }[] = [];
  for (const id of [saved, channel]) {
    if (!id || listed.some(option => option.id === id) || extras.some(option => option.id === id)) continue;
    extras.push({ id, name: names.current.get(id) || 'Saved channel the app is not in' });
  }
  const invite = appName && appName !== 'the app'
    ? <code className="text-xs">/invite @{appName}</code>
    : '/invite';
  return <SettingsRow label="Thread list" htmlFor="slack-thread-list" description={<>
    The app has to be in a private channel. Only people in that channel see the messages.
    {optionsError && <span role="alert" className="mt-1 block text-destructive">{optionsError}</span>}
    {problem && <span role="alert" className="mt-1 block text-destructive">{problem}</span>}
    {!problem && unlinked > 0 && <span className="mt-1 block">
      {unlinked === 1 ? '1 person in this channel is not linked' : `${unlinked} people in this channel are not linked`}, so threads stay hidden until they link. Mention the app to get a link.
    </span>}
    {!optionsError && options !== null && options.length === 0 && <span className="mt-1 block">
      Invite the app to a private channel with {invite}, then Refresh.
    </span>}
  </>} control={<form className="flex flex-wrap items-center gap-2" aria-label="Thread list channel" onSubmit={save}>
    <select id="slack-thread-list" value={channel} disabled={busy} onChange={event => setChannel(event.target.value)}
      className="h-9 max-w-64 rounded-lg border bg-surface-control px-2 text-sm">
      <option value="">Off</option>
      {extras.map(option => <option key={option.id} value={option.id}>{option.name}</option>)}
      {listed.map(option => <option key={option.id} value={option.id}>{option.name}</option>)}
    </select>
    <Button size="sm" type="button" variant="outline" disabled={busy || refreshing} aria-busy={refreshing} onClick={refresh}>Refresh</Button>
    <Button size="sm" type="submit" variant="outline" disabled={busy}>Save</Button>
  </form>} />;
}

export function SlackSettings({ orgId, projects }: { orgId: string; projects: { id: string; name: string }[] }) {
  // The last answer shows at once and the read below refreshes it (settings-cache.ts).
  const cacheKey = settingsKey('chat', 'slack', orgId);
  const [settings, setSettings] = useState<Settings | null>(() => cachedSettings<Settings>(cacheKey));
  const [loadError, setLoadError] = useState('');
  const [retryable, setRetryable] = useState(false);
  const formErrorId = useId();
  const [mode, setMode] = useState<Mode>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [projectId, setProjectId] = useState(projects[0]?.id ?? '');
  const mounted = useRef(true);
  useEffect(() => { rememberSettings(cacheKey, settings); }, [cacheKey, settings]);

  const load = useCallback((signal?: AbortSignal) => loadChat<{ manifest: unknown }>(orgId, 'slack', signal)
    .then(data => { if (mounted.current) { setSettings(data); setLoadError(''); } })
    .catch(err => { if (mounted.current && !signal?.aborted) { if (isAccessRefusal(err)) setSettings(null); setLoadError(userMessage(err)); setRetryable(isTransientError(err)); } }), [orgId]);
  // A reload the person did not start (focus, timer) keeps what is on screen when it fails.
  const reload = useCallback(() => loadChat<{ manifest: unknown }>(orgId, 'slack')
    .then(data => { if (mounted.current) setSettings(data); })
    .catch(err => { if (mounted.current && isAccessRefusal(err)) { setSettings(null); setLoadError(userMessage(err)); setRetryable(false); } }), [orgId]);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    void load(controller.signal);
    // Setup finishes in Slack: coming back to this tab shows where it stands.
    const refresh = () => { if (document.visibilityState === 'visible') void reload(); };
    document.addEventListener('visibilitychange', refresh);
    return () => { mounted.current = false; controller.abort(); document.removeEventListener('visibilitychange', refresh); };
  }, [load, reload]);

  // Allow, and the Request URL of an app made by hand, happen on Slack's pages, maybe in another window: each clears here without a reload.
  // An app Studio made needs no Request URL step: its first event proves it (confirmed live 2026-11-25).
  const waitingOnSlack = !!settings?.pending || (!!settings?.install && !settings.install.verifiedAt && !settings.install.verifyUrl);
  useEffect(() => {
    if (!waitingOnSlack) return;
    const timer = window.setInterval(() => { if (document.visibilityState === 'visible') void reload(); }, SETUP_POLL_MS);
    return () => window.clearInterval(timer);
  }, [waitingOnSlack, reload]);

  async function act(operation: () => Promise<void>, toastId?: string, success?: { id: string; message: () => string | null }) {
    setBusy(true); setError('');
    try { await runAction(operation, { toastId, onFormError: setError, success }); }
    finally { if (mounted.current) setBusy(false); }
  }
  const open = (next: Mode) => { setError(''); setMode(next); };

  const section = (children: ReactNode) => <SettingsSection label="Slack">{children}</SettingsSection>;
  if (!settings && loadError) return section(<div role="alert" className="flex flex-wrap items-center gap-3 text-sm text-destructive"><span>{loadError}</span>{retryable && <Button size="sm" variant="secondary" onClick={() => { setLoadError(''); void load(); }}>Try again</Button>}</div>);
  if (!settings) return <SettingsSkeleton label="Loading Slack settings" />;
  // An answer without the app's setup (an older or broken server) shows a message, never a crash.
  if (!settings.setup) return section(<p role="alert" className="text-destructive">Slack settings are unavailable. Reload the page.</p>);

  const { install, pending } = settings;
  const manifest = JSON.stringify(settings.setup.manifest, null, 2);
  const appName = (settings.setup.manifest as { display_information?: { name?: string } } | null)?.display_information?.name || 'the app';
  const unavailable = !settings.available && <span role="alert" className="text-sm text-destructive">Credential storage is not set up on this instance, so a Slack app cannot be connected yet. Ask the people who run this installation to set it up.</span>;

  const start = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const token = String(new FormData(event.currentTarget).get('configToken') ?? '').trim();
    const flow = authorizeInPopup(
      startChatApp(orgId, 'slack', token, projectId || undefined).then(({ authorizeUrl }) => authorizeUrl),
      () => { void load(); },
    );
    void act(async () => { await flow; });
  };
  const update = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const token = String(new FormData(event.currentTarget).get('configToken') ?? '').trim();
    const flow = authorizeInPopup(
      updateChatApp(orgId, 'slack', token).then(({ authorizeUrl }) => {
        if (!authorizeUrl) {
          toast.success('Slack app updated.', { id: 'slack:update' });
          if (mounted.current) setMode(null);
          void load();
          return null;
        }
        return authorizeUrl;
      }),
      () => { void load(); },
    );
    void act(async () => { await flow; });
  };
  const resume = () => {
    const flow = authorizeInPopup(resumeChatApp(orgId, 'slack').then(({ authorizeUrl }) => authorizeUrl), () => { void load(); });
    void act(async () => { await flow; }, 'slack:resume');
  };
  const connect = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    void act(async () => {
      const saved = await connectChat<{ manifest: unknown }>(orgId, 'slack', {
        botToken: String(values.get('botToken') ?? '').trim(), signingSecret: String(values.get('signingSecret') ?? '').trim(),
      });
      if (mounted.current) { setSettings(saved); setMode(null); }
    });
  };

  const formError = error && <p id={formErrorId} role="alert" className="text-sm text-destructive">{error}</p>;
  const saveCooldown = async (minutes: number) => {
    setBusy(true);
    try {
      const { cooldownMinutes } = await saveChatCooldown(orgId, minutes);
      if (mounted.current) setSettings(current => current && { ...current, cooldownMinutes });
      return cooldownMinutes;
    } catch (failure) {
      if (mounted.current && isAccessRefusal(failure)) { setSettings(null); setLoadError(userMessage(failure)); setRetryable(false); }
      throw failure;
    } finally { if (mounted.current) setBusy(false); }
  };
  const credentials = <form className={formClass} aria-label="Slack app credentials" aria-describedby={error ? formErrorId : undefined} onSubmit={connect}>
    <Field label="Bot User OAuth Token"><Input id="slack-bot-token" name="botToken" type="password" required autoComplete="off" placeholder="xoxb-…" disabled={busy || !settings.available} /></Field>
    <Field label="Signing Secret"><Input id="slack-signing-secret" name="signingSecret" type="password" required autoComplete="off" disabled={busy || !settings.available} /></Field>
    {formError}
    <SettingsActions busy={busy} disabled={!settings.available} busyLabel="Checking with Slack…" submitLabel={install ? 'Replace' : 'Connect'} onCancel={() => open(install ? 'manage' : null)} />
  </form>;

  const manifestContent = <Textarea aria-label="App manifest" readOnly rows={10} value={manifest} className="font-mono text-xs" onFocus={event => event.currentTarget.select()} />;
  const manifestActions = <div className="flex flex-wrap gap-2">
      <CopyValue value={manifest} label="Manifest" displayValue="Copy manifest" toastId="slack:copy:Manifest" />
      {external(install?.verifyUrl ?? `${SLACK_APPS}?new_app=1`, 'Open Slack', 'ghost')}
  </div>;
  const manifestControls = <div className="grid gap-2">
    {manifestActions}
    <EvidenceDialog label="Show the manifest">{manifestContent}</EvidenceDialog>
  </div>;

  const requestUrl = <CopyCode text={settings.requestUrl} what="Request URL" />;

  const manual = <ol className={stepsClass}>
    <li><span className="grid gap-2"><span>In Slack, choose <b>Create New App</b>, then <b>From a manifest</b>. Paste the manifest.</span>{manifestControls}</span></li>
    <li>Install the app. Copy its <b>Bot User OAuth Token</b> and <b>Signing Secret</b>.</li>
    <li><span className="grid gap-2"><span>Paste them here.</span>{credentials}</span></li>
  </ol>;

  // The two steps that get an app config token; the guided form adds the Slack step after them.
  const tokenSteps = <>
    <li>On <a href={SLACK_APPS} target="_blank" rel="noreferrer" className="inline-flex items-center gap-1 font-medium text-foreground underline underline-offset-4">api.slack.com/apps<ExternalLink size={12} /></a>, find <b>Your App Configuration Tokens</b>. Choose <b>Generate Token</b>.</li>
    <li>Copy the <b>Access Token</b>, not the Refresh Token. Paste it below. Hamster uses it once and keeps nothing.</li>
  </>;
  const tokenField = <Field label="Access Token"><Input id="slack-config-token" name="configToken" type="password" required autoComplete="off" placeholder="xoxe.xoxp-…" disabled={busy || !settings.available} /></Field>;

  const guided = !settings.available ? <div className="grid gap-3">{unavailable}</div> : <div className="grid gap-4">
    <p className="m-0 text-sm">Hamster makes the Slack app for you. You need an app config token.</p>
    <ol className={stepsClass}>{tokenSteps}<li>Choose <b>Continue to Slack</b>, then <b>Allow</b>.</li></ol>
    <form className={formClass} aria-label="Make the Slack app" aria-describedby={error ? formErrorId : undefined} onSubmit={start}>
      {tokenField}
      {projects.length > 1 && <Field label="Project"><ProjectPicker variant="field" projects={projects} value={projectId} onChange={setProjectId} /></Field>}
      {formError}
      <SettingsActions busy={busy} disabled={!settings.available} busyLabel="Making the app…" submitLabel="Continue to Slack" onCancel={() => open(null)} />
    </form>
    <Button size="sm" type="button" variant="link" className="justify-self-start p-0" onClick={() => open('manual')}>Set up by hand instead</Button>
  </div>;

  const pendingRow = pending && <DetailRow icon={<MessageSquare size={16} />} title="Waiting for you in Slack"
    meta={pending.failure ? <span role="alert" className="text-destructive">{pending.failure}</span> : 'Choose Allow in Slack. This page updates by itself. Closed the Slack window? Choose Continue in Slack.'}
    actions={<>
      <Button size="sm" disabled={busy} onClick={resume}>Continue in Slack</Button>
      <Button size="sm" variant="ghost" disabled={busy} onClick={() => void act(async () => { const saved = await cancelChatApp<{ manifest: unknown }>(orgId, 'slack'); if (mounted.current) setSettings(saved); }, 'slack:cancel')}>Cancel</Button>
    </>} />;

  if (!install) return section(<DividedList card>
    {pendingRow || <DetailRow icon={<MessageSquare size={16} />} title="Not connected"
      meta={settings.available ? 'People ask Hamster from Slack and answer its questions there.' : unavailable}
      actions={!mode && settings.available && <Button size="sm" onClick={() => open('setup')}>Connect</Button>}
      panel={mode === 'setup' ? guided : mode === 'manual' ? <div className="grid gap-4">{settings.available ? manual : unavailable}</div> : null} />}
  </DividedList>);

  const linked = install.linkedPeople === 0 ? 'No one linked yet' : install.linkedPeople === 1 ? '1 person linked' : `${install.linkedPeople} people linked`;
  const workspaceName = install.workspaceName || `Slack workspace ${install.workspaceId ?? ''}`.trim();
  const appSetup = <>
    <div className="grid gap-1"><span className="text-sm font-medium">Request URL</span><span className="text-xs text-muted-foreground">Under Event Subscriptions in your Slack app.</span>{requestUrl}</div>
    <div className="grid gap-1"><span className="text-sm font-medium">App manifest</span>{manifestActions}{manifestContent}</div>
  </>;
  const manageForm = mode === 'update' ? <div className="grid gap-2"><span className="text-sm font-medium">Update the Slack app</span><ol className={stepsClass}>{tokenSteps}<li>Choose <b>Update</b>. Slack may ask you to allow the app again.</li></ol>
      <form className={formClass} aria-label="Update the Slack app" aria-describedby={error ? formErrorId : undefined} onSubmit={update}>{tokenField}{formError}
        <SettingsActions busy={busy} busyLabel="Updating…" submitLabel="Update" onCancel={() => open('manage')} />
      </form></div>
    : mode === 'replace' ? <div className="grid gap-2"><span className="text-sm font-medium">Replace credentials</span><span className="text-sm text-muted-foreground">After you reinstall the app or change its signing secret. Linked people stay.</span>{credentials}</div>
    : mode === 'disconnect' ? <ConfirmInline label="Disconnect Slack" message="Disconnect Slack? The app stops answering and everyone's Slack link ends." confirmLabel="Disconnect" busy={busy}
      onConfirm={() => void act(async () => { await disconnectChat(orgId, 'slack'); if (mounted.current) { setSettings({ ...settings, install: null }); setMode(null); } }, 'slack:remove')} onCancel={() => open('manage')} />
    : null;
  // An app Studio made needs neither the Request URL nor the manifest. An app made by hand keeps them in its advanced viewer.
  const advanced = !install.verifyUrl && mode ? <EvidenceDialog label="Advanced: Request URL and manifest">{appSetup}</EvidenceDialog> : null;

  // ponytail: verifyUrl is set only for an app Studio made; Slack sends it events without a Verify step.
  const reachable = !!install.verifiedAt || !!install.verifyUrl;
  return section(<div className="grid gap-3">
    <DividedList card>
      <DetailRow icon={<MessageSquare size={16} />} title={reachable
          ? <span className="flex w-full min-w-0 items-center gap-x-2">
              <span className="min-w-0 truncate">{workspaceName}</span>
              <span className="inline-flex shrink-0 items-center gap-1 font-normal whitespace-nowrap text-muted-foreground">
                <span className="size-1.5 shrink-0 rounded-full bg-success" aria-hidden="true" />
                {linked}
              </span>
            </span>
          : workspaceName}
        meta={reachable ? undefined : <StatusPill tone="attention">Needs one step: verify in Slack</StatusPill>}
        actions={<Button size="sm" variant="secondary" disabled={busy} aria-expanded={mode !== null} onClick={() => open(mode ? null : 'manage')}>{mode ? 'Close' : 'Manage'}</Button>}
        panel={manageForm}>
        {(mode === 'manage' || advanced || (!mode && (install.updateAvailable || !reachable || (reachable && install.projectId && install.linkedPeople === 0)))) && <div className="grid gap-3">
          {mode === 'manage' && <div className="flex flex-wrap gap-2">
            {install.updateAvailable && <Button size="sm" variant="outline" disabled={busy} onClick={() => open('update')}>Update the Slack app</Button>}
            <Button size="sm" variant="secondary" disabled={busy} onClick={() => open('replace')}>Replace credentials</Button>
            <Button size="sm" variant="secondary" disabled={busy} onClick={() => open('disconnect')}>Disconnect</Button>
          </div>}
          {advanced}
          {install.updateAvailable && !mode && <div role="status" className="flex flex-wrap items-center gap-2 text-sm"><span>Update available</span><Button size="sm" variant="outline" onClick={() => open('update')}>Update</Button></div>}
          {!reachable && !mode && <div role="status" className="grid gap-2 text-sm">
            <span>In your Slack app, save this Request URL under <b>Event Subscriptions</b>.</span>{requestUrl}
          </div>}
          {reachable && install.projectId && install.linkedPeople === 0 && !mode && <div role="status" className="grid gap-2 text-sm">
            <span><b>Next:</b> message {appName} in Slack, or add it to a channel:</span>
            <CopyCode text={`/invite @${appName}`} what="Command" />
          </div>}
        </div>}
      </DetailRow>
      {pendingRow}
    </DividedList>
    <DividedList as="div" card>
      <SettingsRow label="Project" description={install.projectId ? 'Where Slack asks run.' : <span role="alert" className="text-destructive">Choose a project. Slack answers no one until you do.</span>}
        control={<fieldset disabled={busy} className="m-0 min-w-0 border-0 p-0"><ProjectPicker variant="field" projects={projects} value={install.projectId ?? ''}
          onChange={id => void act(async () => {
            const saved = await chooseChatProject<{ manifest: unknown }>(orgId, 'slack', id);
            if (mounted.current) setSettings(saved);
          }, 'slack:project')} /></fieldset>} />
      <SettingsRow label="Questions by direct message" htmlFor="slack-direct-messages" controlLayout="inline" description="Waiting questions go to each linked person's DMs."
        control={<Switch id="slack-direct-messages" checked={install.directMessages} disabled={busy} aria-label="Questions by direct message"
          onCheckedChange={enabled => { void act(async () => {
            const saved = await chooseChatDirectMessages<{ manifest: unknown }>(orgId, 'slack', enabled);
            if (mounted.current) setSettings(saved);
          }, 'slack:direct-messages'); }} />} />
      <ThreadListChannel orgId={orgId} appName={appName} busy={busy} act={act} />
      <QuietTimeSetting minutes={settings.cooldownMinutes ?? 0} disabled={busy} onSave={saveCooldown} />
    </DividedList>
  </div>);
}

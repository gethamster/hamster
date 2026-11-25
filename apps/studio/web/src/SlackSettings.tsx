import { useCallback, useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { Copy, ExternalLink, MessageSquare } from 'lucide-react';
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
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { authorizeInPopup } from './authorization-window.mjs';
import { cancelChatApp, chooseChatDirectMessages, chooseChatProject, connectChat, disconnectChat, loadChat, resumeChatApp, saveChatCooldown, startChatApp, updateChatApp, type ChatSettings } from './chat';

type Settings = ChatSettings<{ manifest: unknown }>;
type Mode = 'setup' | 'manual' | 'manage' | 'replace' | 'disconnect' | 'update' | null;
const SLACK_APPS = 'https://api.slack.com/apps';
const MAX_COOLDOWN_MINUTES = 1440;
/** How often the page checks Slack setup while it waits for Allow, or for Slack to check a by-hand app's Request URL. */
const SETUP_POLL_MS = 5000;
/** Numbered setup steps: the same look for the guided, by-hand and update paths. */
const stepsClass = 'm-0 grid list-decimal gap-2 pl-5 text-sm marker:text-muted-foreground';

/** Copies `text` and says so; when the browser refuses, the text stays visible to select. */
async function copy(text: string, what: string) {
  try { await navigator.clipboard.writeText(text); toast.success(`${what} copied.`, { id: `slack:copy:${what}` }); }
  catch { toast.error(`Select the ${what.toLowerCase()} and copy it.`, { id: `slack:copy:${what}` }); }
}

/** A command or address to copy: the text in code, and one button. */
function CopyCode({ text, what }: { text: string; what: string }) {
  return <span className="inline-flex max-w-full items-center gap-1 justify-self-start rounded-lg border bg-surface-control py-0.5 pr-0.5 pl-2">
    <code className="min-w-0 break-all text-xs">{text}</code>
    <Button size="icon-xs" type="button" variant="ghost" aria-label={`Copy ${what}`} onClick={() => void copy(text, what)}><Copy /></Button>
  </span>;
}

const external = (href: string, label: string, variant: 'default' | 'outline' | 'ghost' = 'outline') =>
  <a className={buttonVariants({ size: 'sm', variant })} href={href} target="_blank" rel="noreferrer">{label}<ExternalLink size={14} /></a>;

/**
 * Settings → Integrations → Slack: the organization's own internal Slack app (scopes/slack-direct-path-v1.md).
 * Usual setup: paste one Slack configuration token, then allow the app in Slack; Studio makes the app.
 * By hand: create it from the manifest and paste its bot token and signing secret.
 */
export function SlackSettings({ orgId, projects }: { orgId: string; projects: { id: string; name: string }[] }) {
  // The last answer shows at once and the read below refreshes it (settings-cache.ts).
  const cacheKey = settingsKey('chat', 'slack', orgId);
  const [settings, setSettings] = useState<Settings | null>(() => cachedSettings<Settings>(cacheKey));
  const [loadError, setLoadError] = useState('');
  const [mode, setMode] = useState<Mode>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [projectId, setProjectId] = useState(projects[0]?.id ?? '');
  const mounted = useRef(true);
  useEffect(() => { rememberSettings(cacheKey, settings); }, [cacheKey, settings]);

  const load = useCallback((signal?: AbortSignal) => loadChat<{ manifest: unknown }>(orgId, 'slack', signal)
    .then(data => { if (mounted.current) setSettings(data); })
    .catch(err => { if (mounted.current && !signal?.aborted) setLoadError(userMessage(err)); }), [orgId]);
  // A reload the person did not start (focus, timer) keeps what is on screen when it fails.
  const reload = useCallback(() => loadChat<{ manifest: unknown }>(orgId, 'slack')
    .then(data => { if (mounted.current) setSettings(data); })
    .catch(() => undefined), [orgId]);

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

  async function act(operation: () => Promise<void>, toastId?: string) {
    setBusy(true); setError('');
    try { await runAction(operation, { toastId, onFormError: setError }); }
    finally { if (mounted.current) setBusy(false); }
  }
  const open = (next: Mode) => { setError(''); setMode(next); };

  const section = (children: ReactNode) => <SettingsSection label="Slack">{children}</SettingsSection>;
  if (!settings && loadError) return section(<p role="alert" className="text-destructive">{loadError}</p>);
  if (!settings) return <SettingsSkeleton label="Loading Slack settings" />;
  // An answer without the app's setup (an older or broken server) shows a message, never a crash.
  if (!settings.setup) return section(<p role="alert" className="text-destructive">Slack settings are unavailable. Reload the page.</p>);

  const { install, pending } = settings;
  const manifest = JSON.stringify(settings.setup.manifest, null, 2);
  const appName = (settings.setup.manifest as { display_information?: { name?: string } } | null)?.display_information?.name || 'the app';
  const unavailable = !settings.available && <p role="alert" className="text-sm text-destructive">Credential storage is not set up on this instance, so a Slack app cannot be connected yet.</p>;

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

  const formError = error && <p role="alert" className="text-sm text-destructive">{error}</p>;
  const saveCooldown = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const minutes = Number(new FormData(event.currentTarget).get('cooldownMinutes'));
    void act(async () => {
      const { cooldownMinutes } = await saveChatCooldown(orgId, minutes);
      if (mounted.current) setSettings(current => current && { ...current, cooldownMinutes });
      toast.success('Quiet time saved.', { id: 'slack:cooldown-saved' });
    }, 'slack:cooldown');
  };
  const credentials = <form className={formClass} aria-label="Slack app credentials" onSubmit={connect}>
    <Field label="Bot User OAuth Token"><Input id="slack-bot-token" name="botToken" type="password" required autoComplete="off" placeholder="xoxb-…" disabled={busy || !settings.available} /></Field>
    <Field label="Signing Secret"><Input id="slack-signing-secret" name="signingSecret" type="password" required autoComplete="off" disabled={busy || !settings.available} /></Field>
    {formError}
    <SettingsActions>
      <Button size="sm" type="submit" disabled={busy || !settings.available}>{busy ? 'Checking with Slack…' : install ? 'Replace' : 'Connect'}</Button>
      <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={() => open(install ? 'manage' : null)}>Cancel</Button>
    </SettingsActions>
  </form>;

  const manifestControls = <div className="grid gap-2">
    <div className="flex flex-wrap gap-2">
      <Button size="sm" type="button" variant="outline" onClick={() => void copy(manifest, 'Manifest')}><Copy size={14} />Copy manifest</Button>
      {external(install?.verifyUrl ?? `${SLACK_APPS}?new_app=1`, 'Open Slack', 'ghost')}
    </div>
    <details><summary className="cursor-pointer text-sm text-muted-foreground">Show the manifest</summary>
      <textarea aria-label="App manifest" readOnly rows={10} value={manifest} className="mt-2 w-full rounded-lg border p-2 font-mono text-xs" onFocus={event => event.currentTarget.select()} />
    </details>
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
    <li>Copy the <b>Access Token</b>, not the Refresh Token. Paste it below. Studio uses it once and keeps nothing.</li>
  </>;
  const tokenField = <Field label="Access Token"><Input id="slack-config-token" name="configToken" type="password" required autoComplete="off" placeholder="xoxe.xoxp-…" disabled={busy || !settings.available} /></Field>;

  const guided = <div className="grid gap-4">
    {unavailable}
    <p className="m-0 text-sm">Studio makes the Slack app for you. You need an app config token.</p>
    <ol className={stepsClass}>{tokenSteps}<li>Choose <b>Continue to Slack</b>, then <b>Allow</b>.</li></ol>
    <form className="grid gap-3" aria-label="Make the Slack app" onSubmit={start}>
      {tokenField}
      {projects.length > 1 && <Field label="Project"><ProjectPicker variant="field" projects={projects} value={projectId} onChange={setProjectId} /></Field>}
      {formError}
      <SettingsActions className="justify-start">
        <Button size="sm" type="submit" disabled={busy || !settings.available}>{busy ? 'Making the app…' : 'Continue to Slack'}</Button>
        <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={() => open(null)}>Cancel</Button>
      </SettingsActions>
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
    {pendingRow || <DetailRow icon={<MessageSquare size={16} />} title="Not connected" meta="People ask Studio from Slack and answer its questions there."
      actions={!mode && <Button size="sm" onClick={() => open('setup')}>Connect</Button>}
      panel={mode === 'setup' ? guided : mode === 'manual' ? <div className="grid gap-4">{unavailable}{manual}</div> : null} />}
  </DividedList>);

  const linked = install.linkedPeople === 0 ? 'No one linked yet' : install.linkedPeople === 1 ? '1 person linked' : `${install.linkedPeople} people linked`;
  const appSetup = <>
    <div className="grid gap-1"><span className="text-sm font-medium">Request URL</span><span className="text-xs text-muted-foreground">Under Event Subscriptions in your Slack app.</span>{requestUrl}</div>
    <div className="grid gap-1"><span className="text-sm font-medium">App manifest</span>{manifestControls}</div>
  </>;
  const manage = <div className="grid gap-4">
    {!install.verifyUrl && appSetup}
    {mode === 'update' ? <div className="grid gap-2"><span className="text-sm font-medium">Update the Slack app</span><ol className={stepsClass}>{tokenSteps}<li>Choose <b>Update</b>. Slack may ask you to allow the app again.</li></ol>
      <form className="grid gap-3" aria-label="Update the Slack app" onSubmit={update}>{tokenField}{formError}
        <SettingsActions><Button size="sm" type="submit" disabled={busy}>{busy ? 'Updating…' : 'Update'}</Button><Button size="sm" type="button" variant="ghost" disabled={busy} onClick={() => open('manage')}>Cancel</Button></SettingsActions>
      </form></div>
      : mode === 'replace' ?<div className="grid gap-2"><span className="text-sm font-medium">Replace credentials</span><span className="text-sm text-muted-foreground">After you reinstall the app or change its signing secret. Linked people stay.</span>{credentials}</div>
      : mode === 'disconnect' ? <ConfirmInline label="Disconnect Slack" message="Disconnect Slack? The app stops answering and everyone's Slack link ends." confirmLabel="Disconnect" busy={busy}
        onConfirm={() => void act(async () => { await disconnectChat(orgId, 'slack'); if (mounted.current) { setSettings({ ...settings, install: null }); setMode(null); } }, 'slack:remove')} onCancel={() => open('manage')} />
      : <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" disabled={busy} onClick={() => open('replace')}>Replace credentials</Button>
        <Button size="sm" variant="destructive" disabled={busy} onClick={() => open('disconnect')}>Disconnect</Button>
      </div>}
    {/* An app Studio made needs neither the Request URL nor the manifest: they wait under Advanced. */}
    {install.verifyUrl && <details><summary className="cursor-pointer text-sm text-muted-foreground">Advanced: Request URL and manifest</summary><div className="mt-3 grid gap-4">{appSetup}</div></details>}
  </div>;

  // ponytail: verifyUrl is set only for an app Studio made; Slack sends it events without a Verify step.
  const reachable = !!install.verifiedAt || !!install.verifyUrl;
  return section(<div className="grid gap-3">
    <DividedList card>
      <DetailRow icon={<MessageSquare size={16} />} title={install.workspaceName || `Slack workspace ${install.workspaceId ?? ''}`.trim()}
        meta={reachable
          ? <span className="flex flex-wrap items-center gap-2"><StatusPill tone="done">Connected</StatusPill><span>{linked}</span></span>
          : <StatusPill tone="attention">Needs one step: verify in Slack</StatusPill>}
        actions={<Button size="sm" variant="ghost" aria-expanded={mode !== null} onClick={() => open(mode ? null : 'manage')}>{mode ? 'Close' : 'Manage'}</Button>}
        panel={mode && manage}>
        {install.updateAvailable && !mode && <div role="status" className="flex flex-wrap items-center gap-2 text-sm"><span>Update available</span><Button size="sm" variant="outline" onClick={() => open('update')}>Update</Button></div>}
        {!reachable && !mode && <div role="status" className="grid gap-2 text-sm">
          <span>In your Slack app, save this Request URL under <b>Event Subscriptions</b>.</span>{requestUrl}
        </div>}
        {reachable && install.projectId && install.linkedPeople === 0 && !mode && <div role="status" className="grid gap-2 text-sm">
          <span><b>Next:</b> message {appName} in Slack, or add it to a channel:</span>
          <CopyCode text={`/invite @${appName}`} what="Command" />
        </div>}
      </DetailRow>
      {pendingRow}
    </DividedList>
    <DividedList as="div" card>
      <SettingsRow label="Project" description={install.projectId ? 'Where Slack asks run.' : <span role="alert" className="text-destructive">Choose a project. Slack answers no one until you do.</span>}
        control={<ProjectPicker variant="field" projects={projects} value={install.projectId ?? ''}
          onChange={id => void act(async () => {
            const saved = await chooseChatProject<{ manifest: unknown }>(orgId, 'slack', id);
            if (mounted.current) setSettings(saved);
          }, 'slack:project')} />} />
      <SettingsRow label="Questions by direct message" description="Waiting questions go to each linked person's DMs."
        control={<label className="flex items-center gap-2 text-sm"><input type="checkbox" checked={install.directMessages} disabled={busy}
          onChange={event => { const enabled = event.target.checked; void act(async () => {
            const saved = await chooseChatDirectMessages<{ manifest: unknown }>(orgId, 'slack', enabled);
            if (mounted.current) setSettings(saved);
          }, 'slack:direct-messages'); }} />On</label>} />
      <SettingsRow label="Quiet time" htmlFor="slack-cooldown-minutes" description="Minutes of silence after an unprompted note. 0 is off."
        control={<form key={settings.cooldownMinutes} className="flex items-center gap-2" aria-label="Quiet time" onSubmit={saveCooldown}>
          <Input id="slack-cooldown-minutes" name="cooldownMinutes" type="number" min={0} max={MAX_COOLDOWN_MINUTES} step={1} required inputMode="numeric"
            defaultValue={settings.cooldownMinutes} disabled={busy} className="w-24" />
          <span className="text-sm text-muted-foreground">minutes</span>
          <Button size="sm" type="submit" variant="outline" disabled={busy}>Save</Button>
        </form>} />
    </DividedList>
  </div>);
}

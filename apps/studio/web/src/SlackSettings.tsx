import { useEffect, useRef, useState } from 'react';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { Field, formClass } from './admin/AdminControls';
import { SettingsSection, SettingsStatus } from './components/SettingsSection';
import { ConfirmInline } from './components/ConfirmInline';
import { LoadingPulse } from './components/LoadingPulse';
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { PillPicker } from './components/PillPicker';
import { chooseChatProject, connectChat, disconnectChat, loadChat, type ChatSettings } from './chat';

type Settings = ChatSettings<{ manifest: unknown }>;

/** Copies `text`; when the browser refuses, the visible field stays selectable. */
async function copy(text: string) {
  try { await navigator.clipboard.writeText(text); } catch { /* the text is shown and selectable */ }
}

/**
 * The organization's own internal Slack app: the manifest and Request URL to paste into Slack, then the bot token
 * and signing secret, taken once and never shown again (scopes/slack-direct-path-v1.md).
 */
export function SlackSettings({ orgId, projects }: { orgId: string; projects: { id: string; name: string }[] }) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [loadError, setLoadError] = useState('');
  const [botToken, setBotToken] = useState('');
  const [signingSecret, setSigningSecret] = useState('');
  const [editing, setEditing] = useState(false);
  const [removing, setRemoving] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    const controller = new AbortController();
    loadChat<{ manifest: unknown }>(orgId, 'slack', controller.signal)
      .then(data => { if (mounted.current) setSettings(data); })
      .catch(err => { if (mounted.current && !controller.signal.aborted) setLoadError(userMessage(err)); });
    return () => { mounted.current = false; controller.abort(); };
  }, [orgId]);

  async function act(operation: () => Promise<void>, toastId?: string) {
    setBusy(true); setError('');
    try { await runAction(operation, { toastId, onFormError: setError }); }
    finally { if (mounted.current) setBusy(false); }
  }

  if (loadError) return <SettingsSection label="Slack"><p role="alert" className="text-destructive">{loadError}</p></SettingsSection>;
  if (!settings) return <SettingsSection label="Slack"><LoadingPulse label="Loading Slack settings" /></SettingsSection>;

  const install = settings.install;
  const manifest = JSON.stringify(settings.setup.manifest, null, 2);
  const showForm = !install || editing;

  return <SettingsSection label="Slack" description="People mention or message your team's agent in Slack, and updates about that work come back in the same Slack thread. Your organization uses its own Slack app.">
    {install && <SettingsStatus
      label={`Connected to Slack workspace ${install.workspaceId ?? ''}`.trim()}
      description={install.verifiedAt ? `Slack confirmed the Request URL on ${new Date(install.verifiedAt).toLocaleString()}.` : `Slack has not checked the Request URL yet. Save ${settings.requestUrl} under Event Subscriptions in your Slack app.`}
      action={<div className="settings-form-actions">
        <Button size="sm" variant="outline" disabled={busy} onClick={() => setEditing(!editing)}>Replace credentials</Button>
        <Button size="sm" variant="destructive" disabled={busy} aria-expanded={removing} onClick={() => setRemoving(!removing)}>Disconnect</Button>
      </div>}
    />}
    {install && <Field label="Project">
      <PillPicker ariaLabel="Project Slack asks act in" variant="field" placeholder="Choose a project" disabled={busy}
        value={install.projectId ?? undefined} options={projects.map(project => ({ value: project.id, label: project.name }))}
        onChange={projectId => void act(async () => {
          const saved = await chooseChatProject<{ manifest: unknown }>(orgId, 'slack', projectId);
          if (mounted.current) setSettings(saved);
        }, 'slack:project')} />
      <p className="text-sm text-muted-foreground">{install.projectId ? 'Asks from Slack run in this project, as the person who asks. Each person links their Slack account once.' : 'Choose the project Slack asks run in. Slack does not answer anyone until you choose one.'}</p>
    </Field>}
    {install && removing && <ConfirmInline label="Disconnect Slack" message="Disconnect Slack? The bot stops answering, everyone's Slack link ends, and Studio deletes the token and signing secret. You can connect again later." confirmLabel="Disconnect" busy={busy}
      onConfirm={() => void act(async () => { await disconnectChat(orgId, 'slack'); setSettings({ ...settings, install: null }); setRemoving(false); }, 'slack:remove')} onCancel={() => setRemoving(false)} />}
    {showForm && <form className={formClass} aria-label="Connect a Slack app" onSubmit={event => {
      event.preventDefault();
      void act(async () => {
        const saved = await connectChat<{ manifest: unknown }>(orgId, 'slack', { botToken: botToken.trim(), signingSecret: signingSecret.trim() });
        if (!mounted.current) return;
        setSettings(saved); setBotToken(''); setSigningSecret(''); setEditing(false);
      });
    }}>
      {!settings.available && <p role="alert" className="text-destructive">Credential storage is not set up on this instance, so a Slack app cannot be connected yet.</p>}
      <ol className="grid gap-2 list-decimal pl-5">
        <li>In Slack, go to <a href="https://api.slack.com/apps?new_app=1" target="_blank" rel="noreferrer">Create an app</a>, choose <b>From a manifest</b>, pick your workspace and paste this manifest.
          <Field label="App manifest"><textarea id="slack-manifest" readOnly rows={8} value={manifest} className="font-mono text-xs w-full" onFocus={event => event.currentTarget.select()} /></Field>
          <Button size="sm" type="button" variant="outline" onClick={() => void copy(manifest)}>Copy manifest</Button>
        </li>
        <li>Install the app to your workspace. Then copy the <b>Bot User OAuth Token</b> (OAuth &amp; Permissions) and the <b>Signing Secret</b> (Basic Information).</li>
        <li>Paste them here. Studio checks the token with Slack before it saves anything.</li>
      </ol>
      <Field label="Request URL"><Input id="slack-request-url" readOnly value={settings.requestUrl} onFocus={event => event.currentTarget.select()} /></Field>
      <Field label="Bot User OAuth Token"><Input id="slack-bot-token" type="password" required autoComplete="off" placeholder="xoxb-…" value={botToken} disabled={busy || !settings.available} onChange={event => setBotToken(event.target.value)} /></Field>
      <Field label="Signing Secret"><Input id="slack-signing-secret" type="password" required autoComplete="off" value={signingSecret} disabled={busy || !settings.available} onChange={event => setSigningSecret(event.target.value)} /></Field>
      {error && <p role="alert" className="text-destructive">{error}</p>}
      <div className="settings-form-actions">
        <Button size="sm" type="submit" disabled={busy || !settings.available || !botToken.trim() || !signingSecret.trim()}>{busy ? 'Checking with Slack…' : 'Check and save'}</Button>
        {install && <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={() => setEditing(false)}>Cancel</Button>}
      </div>
    </form>}
  </SettingsSection>;
}

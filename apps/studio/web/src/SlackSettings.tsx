import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { Copy, ExternalLink, MessageSquare } from 'lucide-react';
import { Button, buttonVariants } from './components/ui/button';
import { Input } from './components/ui/input';
import { toast } from './components/ui/sonner';
import { Field, formClass } from './admin/AdminControls';
import { SettingsRow, SettingsSection } from './components/SettingsSection';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { LoadingPulse } from './components/LoadingPulse';
import { ProjectPicker } from './components/ProjectPicker';
import { userMessage } from './api-errors.mjs';
import { runAction } from './run-action';
import { chooseChatProject, connectChat, disconnectChat, loadChat, type ChatSettings } from './chat';

type Settings = ChatSettings<{ manifest: unknown }>;
type Mode = 'setup' | 'manage' | 'replace' | 'disconnect' | null;

/** Copies `text` and says so; when the browser refuses, the text stays visible to select. */
async function copy(text: string, what: string) {
  try { await navigator.clipboard.writeText(text); toast.success(`${what} copied.`, { id: `slack:copy:${what}` }); }
  catch { toast.error(`Select the ${what.toLowerCase()} and copy it.`, { id: `slack:copy:${what}` }); }
}

/**
 * Settings → Integrations → Slack: the organization's own internal Slack app (scopes/slack-direct-path-v1.md).
 * Not connected: three steps (create from the manifest, install, paste the token and signing secret).
 * Connected: the workspace, whether Slack confirmed the Request URL, the project asks run in, and Manage.
 */
export function SlackSettings({ orgId, projects }: { orgId: string; projects: { id: string; name: string }[] }) {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [loadError, setLoadError] = useState('');
  const [mode, setMode] = useState<Mode>(null);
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
  const open = (next: Mode) => { setError(''); setMode(next); };

  const section = (children: ReactNode) => <SettingsSection label="Slack" description="People ask your team's agent by messaging or mentioning your Slack app. Answers come back in the same Slack thread.">{children}</SettingsSection>;
  if (loadError) return section(<p role="alert" className="text-destructive">{loadError}</p>);
  if (!settings) return section(<LoadingPulse label="Loading Slack settings" />);

  const install = settings.install;
  const manifest = JSON.stringify(settings.setup.manifest, null, 2);

  const connect = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    void act(async () => {
      const saved = await connectChat<{ manifest: unknown }>(orgId, 'slack', {
        botToken: String(values.get('botToken') ?? '').trim(), signingSecret: String(values.get('signingSecret') ?? '').trim(),
      });
      if (!mounted.current) return;
      setSettings(saved); setMode(null);
    });
  };

  const credentials = <form className={formClass} aria-label="Slack app credentials" onSubmit={connect}>
    <Field label="Bot User OAuth Token"><Input id="slack-bot-token" name="botToken" type="password" required autoComplete="off" placeholder="xoxb-…" disabled={busy || !settings.available} /></Field>
    <Field label="Signing Secret"><Input id="slack-signing-secret" name="signingSecret" type="password" required autoComplete="off" disabled={busy || !settings.available} /></Field>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <div className="settings-form-actions">
      <Button size="sm" type="submit" disabled={busy || !settings.available}>{busy ? 'Checking with Slack…' : install ? 'Replace' : 'Connect'}</Button>
      <Button size="sm" type="button" variant="ghost" disabled={busy} onClick={() => open(install ? 'manage' : null)}>Cancel</Button>
    </div>
  </form>;

  const manifestControls = <div className="grid gap-2">
    <div className="flex flex-wrap gap-2">
      <Button size="sm" type="button" variant="outline" onClick={() => void copy(manifest, 'Manifest')}><Copy size={14} />Copy manifest</Button>
      <a className={buttonVariants({ size: 'sm', variant: 'ghost' })} href="https://api.slack.com/apps?new_app=1" target="_blank" rel="noreferrer">Open Slack<ExternalLink size={14} /></a>
    </div>
    <details><summary className="cursor-pointer text-sm text-muted-foreground">Show the manifest</summary>
      <textarea aria-label="App manifest" readOnly rows={10} value={manifest} className="mt-2 w-full rounded-lg border p-2 font-mono text-xs" onFocus={event => event.currentTarget.select()} />
    </details>
  </div>;

  const requestUrl = <div className="flex flex-wrap items-center gap-2">
    <code className="break-all text-xs">{settings.requestUrl}</code>
    <Button size="sm" type="button" variant="ghost" onClick={() => void copy(settings.requestUrl, 'Request URL')}><Copy size={14} />Copy</Button>
  </div>;

  if (!install) return section(<DividedList card>
    <DetailRow icon={<MessageSquare size={16} />} title="Not connected" meta="Your organization uses its own Slack app."
      actions={mode !== 'setup' && <Button size="sm" onClick={() => open('setup')}>Connect</Button>}
      panel={mode === 'setup' && <ol className="grid gap-4">
        {!settings.available && <p role="alert" className="text-sm text-destructive">Credential storage is not set up on this instance, so a Slack app cannot be connected yet.</p>}
        <li className="grid gap-2"><b>1. Create the app.</b><span className="text-sm text-muted-foreground">In Slack, choose <b>Create New App</b>, then <b>From a manifest</b>, pick your workspace and paste the manifest. It already holds this instance's Request URL and the permissions the app needs.</span>{manifestControls}</li>
        <li className="grid gap-1"><b>2. Install it to your workspace.</b><span className="text-sm text-muted-foreground">Then copy the Bot User OAuth Token from <b>OAuth &amp; Permissions</b> and the Signing Secret from <b>Basic Information</b>.</span></li>
        <li className="grid gap-2"><b>3. Paste them here.</b><span className="text-sm text-muted-foreground">Studio checks the token with Slack before it saves anything, and never shows either value again.</span>{credentials}</li>
      </ol>} />
  </DividedList>);

  const linked = install.linkedPeople === 1 ? '1 person linked' : `${install.linkedPeople} people linked`;
  const manage = <div className="grid gap-4">
    <div className="grid gap-1"><span className="text-sm font-medium">Request URL</span><span className="text-sm text-muted-foreground">In your Slack app, under <b>Event Subscriptions</b>.</span>{requestUrl}</div>
    <div className="grid gap-1"><span className="text-sm font-medium">App manifest</span>{manifestControls}</div>
    {mode === 'replace' ? <div className="grid gap-2"><span className="text-sm font-medium">Replace credentials</span><span className="text-sm text-muted-foreground">After you reinstall the app or regenerate its signing secret. Linked people and open asks stay.</span>{credentials}</div>
      : mode === 'disconnect' ? <ConfirmInline label="Disconnect Slack" message="Disconnect Slack? The app stops answering, everyone's Slack link ends, and Studio deletes the token and signing secret." confirmLabel="Disconnect" busy={busy}
        onConfirm={() => void act(async () => { await disconnectChat(orgId, 'slack'); if (mounted.current) { setSettings({ ...settings, install: null }); setMode(null); } }, 'slack:remove')} onCancel={() => open('manage')} />
      : <div className="flex flex-wrap gap-2">
        <Button size="sm" variant="outline" disabled={busy} onClick={() => open('replace')}>Replace credentials</Button>
        <Button size="sm" variant="destructive" disabled={busy} onClick={() => open('disconnect')}>Disconnect</Button>
      </div>}
  </div>;

  return section(<div className="grid gap-3">
    <DividedList card>
      <DetailRow icon={<MessageSquare size={16} />} title={install.workspaceName || `Slack workspace ${install.workspaceId ?? ''}`.trim()}
        meta={install.verifiedAt ? `Connected · ${linked}` : 'Waiting for Slack to check the Request URL'}
        actions={<Button size="sm" variant="ghost" aria-expanded={mode !== null} onClick={() => open(mode ? null : 'manage')}>{mode ? 'Close' : 'Manage'}</Button>}
        panel={mode && manage}>
        {!install.verifiedAt && !mode && <div role="status" className="grid gap-1 text-sm"><span>In your Slack app, open <b>Event Subscriptions</b> and save this Request URL. Slack checks it, then messages start to arrive.</span>{requestUrl}</div>}
      </DetailRow>
    </DividedList>
    <DividedList as="div" card>
      <SettingsRow label="Project" description={install.projectId ? 'Asks from Slack run here, as the person who asks.' : <span role="alert" className="text-destructive">Choose a project. Slack answers no one until you do.</span>}
        control={<ProjectPicker variant="field" projects={projects} value={install.projectId ?? ''}
          onChange={projectId => void act(async () => {
            const saved = await chooseChatProject<{ manifest: unknown }>(orgId, 'slack', projectId);
            if (mounted.current) setSettings(saved);
          }, 'slack:project')} />} />
    </DividedList>
  </div>);
}

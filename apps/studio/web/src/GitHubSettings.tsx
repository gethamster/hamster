import { useRef, useState, type FormEvent } from 'react';
import { FolderGit2, GitBranch, RefreshCw } from 'lucide-react';
import { ApiError } from './api';
import { Reauthenticate } from './auth/Reauthenticate';
import { Button, buttonVariants } from './components/ui/button';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsStatus } from './components/SettingsSection';
import { LoadingPulse } from './components/LoadingPulse';
import { RepositoryPicker, type PickedRepository } from './components/RepositoryPicker';
import { Field, FormSection, formValue } from './admin/AdminControls';
import { useMountEffect } from './hooks/useMountEffect';
import {
  connectGitHubInstallations, createGitHubApp, disconnectGitHubForEveryone, disconnectGitHubInstallation, gitHubAppErrorMessage,
  linkGitHubAccount, loadGitHubAccount, loadGitHubApp, loadGitHubOrganization, returnToHamsterGitHubApp, saveOwnGitHubApp,
  selectProjectRepositories, takeGitHubCallbackResult, unlinkGitHubAccount,
  type GitHubAccountData, type GitHubAppData, type GitHubOrganizationData, type GitHubWaitingAuthorization, type GitHubNextStep,
} from './github';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';

function useAction(initialNotice = '') {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState(initialNotice);
  const mounted = useRef(true);
  const pending = useRef(false);
  useMountEffect(() => { mounted.current = true; return () => { mounted.current = false; }; });
  /** `operation` may answer the notice to show. A failure is toasted under `id`. */
  async function act(operation: () => Promise<string | void>, id: string) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true); setNotice('');
    try { const said = await operation(); if (mounted.current) setNotice(said || ''); }
    catch (failure) { toast.error(userMessage(failure), { id }); }
    finally { pending.current = false; if (mounted.current) setBusy(false); }
  }
  return { busy, notice, setNotice, act, mounted, pending };
}

function isWaitingForGitHub(step: GitHubNextStep | null | undefined, now: number) {
  return step?.action === 'wait_for_device_approval' && (!step.codeExpiresAt || Date.parse(step.codeExpiresAt) > now);
}

function nextGitHubExpiry(steps: (GitHubNextStep | null | undefined)[], now: number) {
  const expiries = steps.filter(step => isWaitingForGitHub(step, now)).flatMap(step => step?.codeExpiresAt ? [Date.parse(step.codeExpiresAt)] : []);
  return expiries.length ? Math.min(...expiries) : undefined;
}

function GitHubCodeExpiry({ expiresAt, onExpire }: { expiresAt?: number; onExpire: () => void }) {
  useMountEffect(() => {
    if (expiresAt === undefined) return;
    const timer = window.setTimeout(onExpire, Math.max(0, expiresAt - Date.now()));
    return () => window.clearTimeout(timer);
  });
  return null;
}

function GitHubWaitingApprovals({ authorizations, now }: { authorizations?: GitHubWaitingAuthorization[]; now: number }) {
  return authorizations?.filter(item => isWaitingForGitHub(item.githubNextStep, now)).map(({ organizationId, githubNextStepAdvice }) => <div key={organizationId} role="status" className="grid gap-2 text-sm">
    <p className="text-muted-foreground">{organizationId}</p>
    <p>{githubNextStepAdvice}</p>
  </div>);
}

type ReadError = { message: string; refused: boolean } | null;

/** Settles one read into its own data. `loaded`: that data is on screen. `report`: how a read the person caused says it failed over that data; without it the read is automatic and says nothing then. Resolves false when the read failed; an aborted read was replaced by a newer one. */
async function settleRead<T>({ load, signal, mounted, loaded, apply, setError, report }: {
  load: Promise<T>; signal: AbortSignal; mounted: { current: boolean }; loaded: { current: boolean };
  apply: (next: T | null) => void; setError: (change: ReadError | ((current: ReadError) => ReadError)) => void; report?: (failure: unknown) => void;
}) {
  try {
    const next = await load;
    if (mounted.current && !signal.aborted) { loaded.current = true; apply(next); setError(null); }
    return true;
  } catch (failure) {
    if (signal.aborted || !mounted.current) return true;
    switch (failedReadOutcome(failure, { shown: loaded.current, started: !!report })) {
      case 'refused': loaded.current = false; apply(null); setError({ message: userMessage(failure), refused: true }); break;
      // A refusal on screen stays until a good load, whatever fails after it.
      case 'in-place': setError(current => current?.refused ? current : { message: userMessage(failure), refused: false }); break;
      case 'toast': report?.(failure); break;
    }
    return false;
  }
}

/** The reload after a change that took effect failed: the change shows, and this says the screen may be out of date. */
const reloadWarning = (id: string) => (failure: unknown) => toast.warning(userMessage(failure, 'GitHub settings could not be loaded. Refresh the page.'), { id });

/** Personal: link the member's GitHub account so their threads push as them. */
export function GitHubAccount() {
  const [data, setData] = useState<GitHubAccountData | null>(null);
  const [disconnecting, setDisconnecting] = useState(false);
  const [loadError, setLoadError] = useState<ReadError>(null);
  const { busy, act, mounted, pending } = useAction();
  const loading = useRef<AbortController | null>(null);
  const loaded = useRef(false);
  const refresh = (report?: (failure: unknown) => void) => {
    loading.current?.abort();
    const controller = new AbortController();
    loading.current = controller;
    return settleRead({ load: loadGitHubAccount(controller.signal), signal: controller.signal, mounted, loaded, apply: setData, setError: setLoadError, report });
  };
  useMountEffect(() => {
    // Read once to remove the callback from the address bar; the account row shows the result.
    takeGitHubCallbackResult();
    const load = () => { if (document.visibilityState === 'visible' && !pending.current) void refresh(); };
    load();
    window.addEventListener('focus', load);
    document.addEventListener('visibilitychange', load);
    return () => {
      loading.current?.abort();
      window.removeEventListener('focus', load);
      document.removeEventListener('visibilitychange', load);
    };
  });
  const now = Date.now();
  const expiresAt = nextGitHubExpiry(data?.githubWaitingAuthorizations?.map(item => item.githubNextStep) ?? [], now);
  return <section aria-label="GitHub account" className="grid gap-5" aria-busy={busy}>
    <GitHubCodeExpiry key={expiresAt ?? 'none'} expiresAt={expiresAt} onExpire={() => setData(current => current && { ...current })} />
    <PanelContentHeader title="Source" />
    {loadError && <p role="alert" className="text-sm text-destructive">{loadError.message}</p>}
    {!data && !loadError && <LoadingPulse label="Loading…" />}
    {data && !data.configured && <SettingsStatus label="GitHub" description={data.unusable ?? "Not configured"} />}
    {data?.configured && <>
      <p className="text-sm text-muted-foreground">Branches and pull requests from threads you start use your GitHub account.</p>
      <GitHubWaitingApprovals authorizations={data.githubWaitingAuthorizations} now={now} />
      {data.account?.relinkToMint && <p role="alert" className="text-sm text-destructive">Reconnect your GitHub account once. Until you do, repositories you added get no GitHub access.</p>}
      {data.account?.relinkToList && <p role="alert" className="text-sm text-destructive">Reconnect your GitHub account once to list the repositories you can choose. Repositories you already added keep working.</p>}
      <DividedList card>
        <DetailRow icon={<GitBranch size={16} />} title="GitHub account"
          meta={data.account ? `Connected as ${data.account.login} · ${new Date(data.account.linkedAt).toLocaleString()}` : 'Not connected'}
          actions={!disconnecting && <>
            <Button variant="ghost" size="sm" disabled={busy} onClick={() => void act(async () => { window.location.assign((await linkGitHubAccount()).redirectUrl); }, 'github:action')}>{data.account ? 'Reconnect' : 'Connect'}</Button>
            {data.account && <Button variant="ghost" size="sm" disabled={busy} onClick={() => setDisconnecting(true)}>Disconnect</Button>}
          </>}
          panel={disconnecting && <ConfirmInline label="Disconnect GitHub account" message="Your threads lose access through your GitHub account. Connect again to restore access."
            confirmLabel="Disconnect" busy={busy} onCancel={() => setDisconnecting(false)}
            onConfirm={() => void act(async () => {
              await unlinkGitHubAccount();
              // The account is unlinked even when the reload fails, so the row says so.
              if (!await refresh(reloadWarning('github:reload')) && mounted.current) setData(current => current && { ...current, account: null });
              setDisconnecting(false);
            }, 'github:action')} />} />
      </DividedList>
    </>}
  </section>;
}

/** Organization: connect the GitHub App installations available to its projects. `manageApp`: the member is an installation administrator, who may also change the App. */
export function GitHubOrganization({ orgId, hideHeader = false, manageApp = false }: { orgId: string; hideHeader?: boolean; manageApp?: boolean }) {
  return <GitHubSettings key={orgId} orgId={orgId} hideHeader={hideHeader} manageApp={manageApp} />;
}

/** Project: select repositories from the organization's connected installations. */
export function GitHubProject({ orgId, projectId, onSaved }: { orgId: string; projectId: string; onSaved?: () => Promise<unknown> }) {
  return <GitHubSettings key={`${orgId}:${projectId}`} orgId={orgId} projectId={projectId} hideHeader onSaved={onSaved} />;
}

const switchedNotice = 'Every member must connect GitHub again.';
const savedNotice = 'Your own App is saved. Installations and member connections stay. If you changed the client secret, every member must reconnect GitHub once.';
/** "2 members and 1 installation are still connected." */
const stillConnected = ({ installations, members }: GitHubAppData['connected']) => {
  const count = (n: number, one: string) => n ? [`${n} ${n === 1 ? one : `${one}s`}`] : [];
  return `${[...count(members, 'member'), ...count(installations, 'installation')].join(' and ')} ${members + installations === 1 ? 'is' : 'are'} still connected.`;
};

/** Installation administrators choose the GitHub App for the whole installation: the Hamster App, or one the team owns. The App changes only while nothing is connected, so the section also disconnects GitHub for everyone. The caller shows it to no one else. */
function GitHubAppSection({ data, appUrl, created, onSwitched }: { data: GitHubAppData; appUrl?: string; created: boolean; onSwitched: (next: GitHubAppData) => Promise<void> }) {
  const [mode, setMode] = useState<'create' | 'existing' | 'return' | 'disconnect' | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [reauthenticate, setReauthenticate] = useState(false);
  const [formError, setFormError] = useState('');
  const { busy, notice, setNotice, act, mounted } = useAction(created ? switchedNotice : '');

  const run = (operation: () => Promise<string | void>, id: string) => act(async () => {
    setReauthenticate(false);
    try { return await operation(); }
    catch (failure) {
      // The section asks to sign in again in its own words, not the server's.
      if (failure instanceof ApiError && failure.code === 'reauthentication_required') { if (mounted.current) setReauthenticate(true); return; }
      throw failure;
    }
  }, id);
  /** A form's own rejection is said at the form, in the alert its `aria-describedby` names. */
  const submit = (operation: () => Promise<string | void>) => run(async () => {
    setFormError('');
    try { return await operation(); }
    catch (failure) {
      if (failure instanceof ApiError && failure.code === 'reauthentication_required') throw failure;
      if (mounted.current) setFormError(userMessage(failure));
    }
  }, 'github-app:action');
  async function switched(next: GitHubAppData, message: string) {
    if (!mounted.current) return;
    setNotice(message);
    setMode(null);
    await onSwitched(next);
    return message;
  }
  const toggle = (next: NonNullable<typeof mode>) => { setFormError(''); setMode(mode === next ? null : next); };
  function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const organization = formValue(new FormData(event.currentTarget), 'organization');
    void submit(() => createGitHubApp(organization || null));
  }
  function saveExisting(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const kept = data.app?.own ? data.app.slug : null;
    void submit(async () => {
      const next = await saveOwnGitHubApp({
        appId: Number(formValue(values, 'appId')), clientId: formValue(values, 'clientId'), slug: formValue(values, 'slug'),
        privateKey: formValue(values, 'privateKey'), clientSecret: formValue(values, 'clientSecret'),
      });
      return switched(next, next.app?.slug === kept ? savedNotice : switchedNotice);
    });
  }

  if (!data.app && !data.available) return null;
  // `own` is unknown where this Studio cannot take its own App: the App is shown by its slug alone.
  const own = data.app?.own === true;
  const label = !data.app ? 'No GitHub App' : own ? 'Your own App' : data.app.own === false ? 'Hamster App' : data.app.slug;
  const blocked = data.connected.installations + data.connected.members > 0;
  return <section aria-label="GitHub App" className="grid gap-2" aria-busy={busy}>
    <h3 className="text-sm font-medium">GitHub App</h3>
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {reauthenticate && <Reauthenticate message="Sign in again to change the GitHub App." />}
    <DividedList card>
      <DetailRow icon={<GitBranch size={16} />} title={label} meta={own ? appUrl ? <a href={appUrl} target="_blank" rel="noreferrer" className="underline underline-offset-4">{data.app?.slug}</a> : data.app?.slug : undefined}
        actions={data.available && mode !== 'create' && mode !== 'existing' && <Button variant="ghost" size="sm" disabled={busy} autoFocus={expanded} aria-expanded={expanded} onClick={() => { setExpanded(!expanded); setMode(null); }}>Manage App</Button>}
        panel={data.available && expanded && mode !== 'create' && mode !== 'existing' && <div className="grid gap-2">
          <div className="flex flex-wrap gap-2">
            {!own && <Button variant="ghost" size="sm" disabled={busy || blocked} aria-describedby={blocked ? 'github-app-change-reason' : undefined} onClick={() => toggle('create')}>Create your own App</Button>}
            <Button variant="ghost" size="sm" disabled={busy || blocked} aria-describedby={blocked ? 'github-app-change-reason' : undefined} onClick={() => toggle('existing')}>Use an existing App</Button>
            {own && mode !== 'return' && <Button variant="ghost" size="sm" disabled={busy || blocked} aria-describedby={blocked ? 'github-app-change-reason' : undefined} aria-expanded={false} onClick={() => toggle('return')}>Return to the Hamster App</Button>}
          </div>
          {blocked && <p id="github-app-change-reason" className="text-sm text-muted-foreground">App changes are unavailable. {stillConnected(data.connected)}</p>}
        {data.available && own && mode === 'return' && <ConfirmInline label="Return to the Hamster App" message="Studio stops using your own App."
          confirmLabel="Return to the Hamster App" busy={busy} onCancel={() => setMode(null)}
          onConfirm={() => void run(async () => switched(await returnToHamsterGitHubApp(), switchedNotice), 'github-app:action')} />}
        </div>} />
    </DividedList>
    {data.available && !expanded && blocked && <p className="text-sm text-muted-foreground">{stillConnected(data.connected)}</p>}
    {data.available && expanded && blocked && <div className="grid gap-2">
      {mode === 'disconnect'
        ? <ConfirmInline label="Disconnect GitHub for everyone" message="This disconnects every installation and removes every project’s repository selections. Every member must connect GitHub again."
            confirmLabel="Disconnect GitHub for everyone" busy={busy} onCancel={() => setMode(null)}
            onConfirm={() => void run(async () => {
              const next = await disconnectGitHubForEveryone();
              if (next.remains) return switched(next, next.remains);
              toast.success('GitHub is disconnected for everyone.', { id: 'github-app:disconnected' });
              await switched(next, '');
            }, 'github-app:action')} />
        : <Button size="sm" variant="secondary" className="justify-self-start" disabled={busy} onClick={() => toggle('disconnect')}>Disconnect GitHub for everyone</Button>}
    </div>}
    {data.available && !own && mode === 'create' && <FormSection label="Create your own App" aria-label="Create your own App" aria-describedby={formError ? 'github-app-create-error' : undefined} onSubmit={create}>
      {formError && <p id="github-app-create-error" role="alert" tabIndex={-1} ref={element => element?.focus()} className="text-sm text-destructive">{formError}</p>}
      <fieldset disabled={busy} className="grid min-w-0 gap-3">
        <Field label="GitHub organization (optional)"><Input name="organization" autoFocus autoComplete="off" spellCheck={false} placeholder="e.g. acme" aria-describedby="github-app-organization-help" /></Field>
        <p id="github-app-organization-help" className="text-sm text-muted-foreground">Leave empty to create the App on your personal GitHub account.</p>
        <p className="text-sm text-muted-foreground">The App is public so every member can connect.</p>
        <div className="flex flex-wrap gap-2">
          <Button type="submit" size="sm">{busy ? 'Creating…' : 'Continue on GitHub'}</Button>
          <Button type="button" size="sm" variant="ghost" onClick={() => toggle('create')}>Cancel</Button>
        </div>
      </fieldset>
    </FormSection>}
    {data.available && mode === 'existing' && <FormSection label="Use an existing App" aria-label="Use an existing App" aria-describedby={formError ? 'github-app-existing-error' : undefined} onSubmit={saveExisting}>
      {formError && <p id="github-app-existing-error" role="alert" tabIndex={-1} ref={element => element?.focus()} className="text-sm text-destructive">{formError}</p>}
      <fieldset disabled={busy} className="grid min-w-0 gap-3">
        <p className="text-sm text-muted-foreground">Set the App’s callback URL to <code className="break-all">{data.callbackUrl}</code>. Give it these repository permissions: Contents and Pull requests, read and write. Metadata, Checks, and Commit statuses, read.</p>
        <Field label="App ID"><Input name="appId" autoFocus type="number" min={1} step={1} inputMode="numeric" autoComplete="off" required /></Field>
        <Field label="Client ID"><Input name="clientId" autoComplete="off" spellCheck={false} required /></Field>
        <Field label="App slug"><Input name="slug" autoComplete="off" spellCheck={false} defaultValue={own ? data.app?.slug : undefined} required /></Field>
        <Field label="Private key"><textarea name="privateKey" aria-label="Private key" rows={5} spellCheck={false} autoComplete="off" required
          placeholder="-----BEGIN RSA PRIVATE KEY-----" className="w-full resize-y rounded-lg border border-input bg-transparent px-3 py-2 font-mono text-xs outline-none" /></Field>
        <Field label="Client secret"><Input name="clientSecret" type="password" autoComplete="off" required /></Field>
        <div className="flex flex-wrap gap-2">
          <Button type="submit" size="sm">{busy ? 'Saving…' : own ? 'Save App' : 'Use this App'}</Button>
          <Button type="button" size="sm" variant="ghost" onClick={() => toggle('existing')}>Cancel</Button>
        </div>
      </fieldset>
    </FormSection>}
  </section>;
}

function GitHubSettings({ orgId, projectId, hideHeader, manageApp = false, onSaved }: { orgId: string; projectId?: string; hideHeader: boolean; manageApp?: boolean; onSaved?: () => Promise<unknown> }) {
  const [data, setData] = useState<GitHubOrganizationData | null>(null);
  const [appData, setAppData] = useState<GitHubAppData | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [disconnecting, setDisconnecting] = useState<number | null>(null);
  const [appCreated, setAppCreated] = useState(false);
  const [loadError, setLoadError] = useState<ReadError>(null);
  const [appError, setAppError] = useState<ReadError>(null);
  const [formError, setFormError] = useState('');
  const { busy, notice, setNotice, act, mounted, pending } = useAction();
  const loading = useRef<AbortController | null>(null);
  const loaded = useRef(false);
  const appLoaded = useRef(false);
  /** Reads the organization and, for an installation administrator, the App; each failure applies to its own data. Resolves whether the organization loaded. */
  const refresh = async (report?: (failure: unknown) => void) => {
    loading.current?.abort();
    const controller = new AbortController();
    loading.current = controller;
    const signal = controller.signal;
    const [organization] = await Promise.all([
      settleRead({ load: loadGitHubOrganization(orgId, signal), signal, mounted, loaded, apply: setData, setError: setLoadError, report }),
      !projectId && manageApp && settleRead({ load: loadGitHubApp(signal), signal, mounted, loaded: appLoaded, apply: setAppData, setError: setAppError, report }),
    ]);
    return organization;
  };
  useMountEffect(() => {
    const result = takeGitHubCallbackResult();
    if (result?.connected && result.organization) setNotice('GitHub installations connected. Return to the chat where you started setup and say connected.');
    else if (result?.connected) toast.success('Your GitHub account is connected.', { id: 'github:connected' });
    if (result?.appCreated) setAppCreated(true);
    if (result?.appError) toast.error(gitHubAppErrorMessage(result.appError), { id: 'github-app:action' });
    const load = () => { if (document.visibilityState === 'visible' && !pending.current) void refresh(); };
    load();
    window.addEventListener('focus', load);
    document.addEventListener('visibilitychange', load);
    return () => {
      loading.current?.abort();
      window.removeEventListener('focus', load);
      document.removeEventListener('visibilitychange', load);
    };
  });

  const selected = (project: string) => data?.projectRepositories.filter(r => r.projectId === project) ?? [];
  // What the signed-in manager may choose, and every repository already selected,
  // which keeps its binder: one they don't reach is shown locked, removable only.
  const choices = (project: string) => [
    ...(data?.repositories ?? []).map(r => ({ installationId: r.installationId, id: r.id, fullName: r.fullName, defaultBranch: r.defaultBranch, locked: undefined as string | undefined })),
    ...selected(project).filter(r => !data?.repositories.some(item => item.id === r.id))
      .map(r => ({ installationId: r.installationId, id: r.id, fullName: r.fullName, defaultBranch: r.baseBranch ?? r.defaultBranch, locked: `chosen by ${r.binder ?? 'a former member'}` })),
  ];
  const owner = (project: string, key: string) => choices(project).find(r => String(r.id) === key)?.installationId;
  async function save(project: string, chosen: PickedRepository[]) {
    const installationId = chosen.length ? owner(project, chosen[0].key) : undefined;
    const picked=chosen.map(({key,branch})=>{
      const repository=choices(project).find(r=>String(r.id)===key);
      if(!repository || installationId===undefined)throw new Error('Reload the repository list before saving.');
      return { ...selected(project).find(r => r.id === repository.id), ...repository, installationId, projectId: project, baseBranch: branch };
    });
    await selectProjectRepositories(orgId, project, picked.map(r => ({ installationId: r.installationId, repositoryId: r.id, baseBranch: r.baseBranch })));
    // The picker stays open until the saved selection is loaded, so nothing shows the one before it.
    // When that reload fails, the row shows the saved selection as chosen.
    const [organization] = await Promise.all([refresh(reloadWarning('github-installations:reload')), onSaved?.()]);
    if (!organization && mounted.current) setData(current => current && { ...current, projectRepositories: [...current.projectRepositories.filter(r => r.projectId !== project), ...picked] });
    setEditing(null);
  }
  const appUrl = data?.installUrl?.endsWith('/installations/new') ? data.installUrl.slice(0, -'/installations/new'.length) : undefined;
  const appName = appData?.app?.own === false ? 'the Hamster GitHub App' : appData?.app?.own === true ? 'your GitHub App' : 'the GitHub App';
  const now = Date.now();
  const waiting = !!data?.githubWaitingAuthorizations?.some(item => item.organizationId === orgId && isWaitingForGitHub(item.githubNextStep, now));
  const expiresAt = nextGitHubExpiry([...(data?.githubWaitingAuthorizations?.map(item => item.githubNextStep) ?? []), ...(data?.projectRepositories.map(item => item.nextStep) ?? [])], now);
  const pendingRepositories = data?.projectRepositories.filter(r => r.projectId === projectId && !isWaitingForGitHub(r.nextStep, now)) ?? [];
  const installActions = data && <div className="flex flex-wrap gap-2">
    {data.installUrl && <a className={buttonVariants({ size: 'sm', variant: 'ghost' })} href={data.installUrl} target="_blank" rel="noreferrer">Install on GitHub</a>}
    {!waiting && <Button size="sm" variant="secondary" disabled={busy} onClick={() => void act(async () => { window.location.assign((await connectGitHubInstallations(orgId)).redirectUrl); }, 'github-installations:action')}>Connect installations</Button>}
  </div>;
  return <section aria-label={projectId ? "Project repositories" : "GitHub connections"} className="grid gap-5" aria-busy={busy}>
    <GitHubCodeExpiry key={expiresAt ?? 'none'} expiresAt={expiresAt} onExpire={() => setData(current => current && { ...current })} />
    {!hideHeader && <PanelContentHeader title="GitHub" actions={<Button variant="ghost" size="icon-sm" aria-label="Refresh GitHub" disabled={busy} onClick={() => void act(async () => { await refresh(failure => toast.error(userMessage(failure), { id: 'github-installations:reload' })); }, 'github-installations:action')}><RefreshCw size={16} /></Button>} />}
    {loadError && <p role="alert" className="text-sm text-destructive">{loadError.message}</p>}
    {formError && <p role="alert" className="text-sm text-destructive">{formError}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !loadError && <LoadingPulse label="Loading…" />}
    {data && !data.configured && <SettingsStatus label="GitHub" description={data.unusable ?? "Not configured"} />}
    {data?.configured && <>
      <GitHubWaitingApprovals authorizations={data.githubWaitingAuthorizations} now={now} />
      {!projectId && <>
      {!waiting && <p className="text-sm text-muted-foreground">Install {appName} on GitHub, then connect it here.</p>}
      <div className="grid gap-2">
        <h3 className="text-sm font-medium">Installations</h3>
        {data.installations.length === 0 && <SettingsStatus label="No GitHub accounts connected" />}
        {data.installations.length > 0 && <DividedList card>{data.installations.map(item => <DetailRow key={item.id} icon={<GitBranch size={16} />} title={item.account}
          meta={item.accountType}
          actions={disconnecting !== item.id && <Button variant="ghost" size="sm" disabled={busy} onClick={() => setDisconnecting(item.id)}>Disconnect</Button>}
          panel={disconnecting === item.id && <ConfirmInline label={`Disconnect ${item.account}`} message={`This disconnects ${item.account} and removes its projects’ repository selections.`}
            confirmLabel="Disconnect" busy={busy} onCancel={() => setDisconnecting(null)}
            onConfirm={() => void act(async () => {
              await disconnectGitHubInstallation(orgId, item.id);
              // The installation is disconnected even when the reload fails, so the list drops it.
              if (!await refresh(reloadWarning('github-installations:reload')) && mounted.current) setData(current => current && { ...current, installations: current.installations.filter(installation => installation.id !== item.id) });
              setDisconnecting(null);
            }, 'github-installations:action')} />} />)}</DividedList>}
        {installActions}
        {data.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Some installations' repositories couldn't be loaded from GitHub.</p>}
      </div>
      </>}
      {projectId && <>
      {!data.projects.some(project => project.id === projectId) && <SettingsStatus label="Project unavailable" />}
      {(data.installations.length === 0 || data.projectRepositories.some(r => r.projectId === projectId && (r.waiting === 'installation_not_connected' || r.waiting === 'installation_gone'))) && <div className="grid gap-2">
        {!waiting && <p className="text-sm text-muted-foreground">Install {appName} on the GitHub account that owns your code. Then connect it here.</p>}
        {installActions}
      </div>}
      {data.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Some installations' repositories couldn't be loaded from GitHub.</p>}
      {data.linkToListRepositories && <p role="alert" className="text-sm text-destructive">Connect your own GitHub account (or reconnect it once) to list the repositories you can push to.</p>}
      {!data.linkToListRepositories && data.installations.length > 0 && <p className="text-xs text-muted-foreground">Don’t see a repository? <Button variant="link" size="sm" className="h-auto p-0 text-xs" disabled={busy} onClick={() => void act(async () => { window.location.assign((await linkGitHubAccount()).redirectUrl); }, 'github-installations:action')}>Reconnect GitHub</Button> to refresh what you can choose.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'installation_gone') && <p role="alert" className="text-sm text-destructive">GitHub no longer has the App installed for some of these repositories. Install it again, or disconnect that installation. Until then, they get no GitHub access.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'binder_gone') && <p role="alert" className="text-sm text-destructive">The member who added {data.projectRepositories.filter(r => r.projectId === projectId && r.waiting === 'binder_gone').map(r => r.fullName).join(', ')} is no longer in Studio, so these repositories get no GitHub access. To bind a repository to yourself, select Choose, keep it selected, then Save; you need write access to it on GitHub.</p>}
      {pendingRepositories.some(r => r.waiting === 'binder_not_linked') && <p role="alert" className="text-sm text-destructive">The member who added {pendingRepositories.filter(r => r.waiting === 'binder_not_linked').map(r => r.fullName).join(', ')} must connect their GitHub account. Until then, these repositories get no GitHub access. To bind one to yourself instead, remove it, save, then choose it again; you need write access to it on GitHub.</p>}
      {pendingRepositories.some(r => r.waiting === 'binder_must_reconnect') && <p role="alert" className="text-sm text-destructive">The member who added {pendingRepositories.filter(r => r.waiting === 'binder_must_reconnect').map(r => r.fullName).join(', ')} must reconnect their GitHub account once. Until then, these repositories get no GitHub access. To bind one to yourself instead, remove it, save, then choose it again; you need write access to it on GitHub.</p>}
      {pendingRepositories.some(r => r.waiting === 'installation_not_connected') && <p role="alert" className="text-sm text-destructive">No member linked in Studio reaches the GitHub installation of some of these repositories. A member who can push to one of them connects (or reconnects) their GitHub account. Until then, they get no GitHub access.</p>}
      <div className="grid gap-2">
        <DividedList card>{data.projects.filter(project => project.id === projectId && (!data.repositoriesUnavailable || selected(project.id).length > 0)).map(project => {
          const current = selected(project.id);
          return <DetailRow key={project.id} icon={<FolderGit2 size={16} />} title="Repositories"
            meta={current.length ? current.map(r => `${r.fullName}: ${r.baseBranch ?? r.defaultBranch}`).join(', ') : data.repositoriesUnavailable ? 'Repositories unavailable' : data.repositories.length ? 'No repositories selected' : 'No repositories available'}
            actions={editing !== project.id && !data.repositoriesUnavailable && choices(project.id).length > 0 && <Button variant="ghost" size="sm" disabled={busy || data.repositoriesUnavailable} onClick={() => { setFormError(''); setEditing(project.id); }}>Choose</Button>}>
            {editing === project.id && <RepositoryPicker legend={`Repositories for ${project.name}`} busy={busy}
              repositories={choices(project.id).map(r => ({ key: String(r.id), fullName: r.fullName, defaultBranch: r.defaultBranch, locked: r.locked }))}
              initial={current.map(r => ({ key: String(r.id), branch: r.baseBranch ?? r.defaultBranch }))}
              compatible={(chosen, next) => owner(project.id, chosen) === owner(project.id, next)}
              notes={<p className="text-xs text-muted-foreground">Repositories for one project come from one GitHub account.</p>}
              onSave={chosen => void act(async () => {
                // The picker's branches are typed: their rejection is said above, as on main.
                setFormError('');
                try { await save(project.id, chosen); }
                catch (failure) { if (mounted.current) setFormError(userMessage(failure)); }
              }, 'github-installations:action')}
              onCancel={() => { setEditing(null); setFormError(''); }} />}
          </DetailRow>;
        })}</DividedList>
      </div>
      </>}
    </>}
    {!projectId && manageApp && appError && <p role="alert" className="text-sm text-destructive">{appError.message}</p>}
    {!projectId && manageApp && appData && <GitHubAppSection data={appData} appUrl={appUrl} created={appCreated} onSwitched={async next => { if (mounted.current) { appLoaded.current = true; setAppData(next); } await refresh(reloadWarning('github-app:reload')); }} />}
  </section>;
}

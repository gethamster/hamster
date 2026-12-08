import { useEffect, useRef, useState, type FormEvent } from 'react';
import { FolderGit2, GitBranch } from 'lucide-react';
import { ApiError } from './api';
import { Reauthenticate } from './auth/Reauthenticate';
import { Button, buttonVariants } from './components/ui/button';
import { Textarea } from './components/ui/textarea';
import { Input } from './components/ui/input';
import { PanelContentHeader } from './components/PanelContentHeader';
import { PanelAddAction } from './components/PanelAddAction';
import { DividedList } from './components/DividedList';
import { sendOnboardingEvent } from './onboarding-beacon';
import { DetailRow } from './components/DetailRow';
import { ConfirmInline } from './components/ConfirmInline';
import { SettingsNote, SettingsActions, SettingsRow, SettingsStatus } from './components/SettingsSection';
import { SettingsSkeleton } from './components/SettingsSkeleton';
import { cachedSettings, rememberSettings, settingsCache, settingsKey } from './settings-cache';
import { RepositoryPicker, type PickedRepository } from './components/RepositoryPicker';
import { Field, FormSection, formValue, reloadWarning } from './admin/AdminControls';
import { useMountEffect } from './hooks/useMountEffect';
import {
  connectGitHubInstallations, createGitHubApp, disconnectGitHubForEveryone, disconnectGitHubInstallation, gitHubAppErrorMessage, gitHubConnectionErrorMessage,
  linkGitHubAccount, loadGitHubAccount, loadGitHubApp, loadGitHubOrganization, loadGitHubProject, loadGitHubRepositoryBranches, returnToHamsterGitHubApp, saveOwnGitHubApp,
  selectProjectRepositories, takeGitHubCallbackResult, unlinkGitHubAccount,
  type GitHubAccountData, type GitHubAppData, type GitHubOrganizationData, type GitHubWaitingAuthorization, type GitHubNextStep,
} from './github';
import { failedReadOutcome, userMessage } from "./api-errors.mjs";
import { authorizeInPopup } from './authorization-window.mjs';
import { toast } from './components/ui/sonner';
import { runAction, type RunActionOptions } from './run-action';
import { PRODUCT_NAME } from './product-name.mjs';
import { SetupGuideLink } from './components/SetupGuideLink';

function useAction(initialNotice = '', initialError = '') {
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState(initialNotice);
  const [formError, setFormError] = useState(initialError);
  const mounted = useRef(true);
  const pending = useRef(false);
  useMountEffect(() => { mounted.current = true; return () => { mounted.current = false; }; });
  /** `operation` may answer the notice to show; `success` is a success toast the screen does not show (`runAction`). */
  async function act(operation: () => Promise<string | void>, id?: string, success?: RunActionOptions['success']) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true); setNotice(''); setFormError('');
    let said: string | void = '';
    try { if (await runAction(async () => { said = await operation(); }, { toastId: id, success, onFormError: message => { if (mounted.current) setFormError(message); } }) === 'ok' && mounted.current) setNotice(said || ''); }
    finally { pending.current = false; if (mounted.current) setBusy(false); }
  }
  return { busy, notice, setNotice, formError, setFormError, act, mounted, pending };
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

/** Personal: link the member's GitHub account so their threads push as them. */
export function GitHubAccount({ embedded = false }: { embedded?: boolean } = {}) {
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
    const result = takeGitHubCallbackResult();
    if (result?.connectionError) toast.error(gitHubConnectionErrorMessage(result.connectionError, result.organization), { id: 'github:account-error' });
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
    {!embedded && <PanelContentHeader title="GitHub account" />}
    {loadError && <div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{loadError.message}</p>{!data&&!loadError.refused&&<Button size="sm" variant="secondary" className="justify-self-start" onClick={()=>void refresh()}>Try again</Button>}</div>}
    {!data && !loadError && <SettingsSkeleton label="Loading GitHub account" />}
    {data && !data.configured && <SettingsStatus label="GitHub" description={data.unusable ?? <GitHubSetupNote />} />}
    {data?.configured && <>
      <GitHubWaitingApprovals authorizations={data.githubWaitingAuthorizations} now={now} />
      {data.account?.relinkToMint && <p role="alert" className="text-sm text-destructive">Reconnect your GitHub account once. Until you do, repositories you added get no GitHub access.</p>}
      {data.account?.relinkToList && <p role="alert" className="text-sm text-destructive">Reconnect your GitHub account once to list the repositories you can choose. Repositories you already added keep working.</p>}
      <DividedList card>
        <DetailRow icon={<GitBranch size={16} />} title={data.account?.login ?? 'Not connected'}
          meta={data.account ? `Connected ${new Date(data.account.linkedAt).toLocaleString()}` : undefined}
          actions={!disconnecting && <>
            <Button variant="secondary" size="sm" disabled={busy} onClick={() => {
              const flow = authorizeInPopup(linkGitHubAccount().then(({ redirectUrl }) => redirectUrl), result => {
                if (result?.type === 'error') toast.error(gitHubConnectionErrorMessage(result.code, result.scope === 'organization'), { id: 'github:account-error' });
                void refresh();
              });
              void act(async () => { await flow; }, 'github:connect');
            }}>{data.account ? 'Reconnect' : 'Connect'}</Button>
            {data.account && <Button variant="secondary" size="sm" disabled={busy} onClick={() => setDisconnecting(true)}>Disconnect</Button>}
          </>}
          panel={disconnecting && <ConfirmInline label="Disconnect GitHub account" message="Your threads lose access through your GitHub account. Connect again to restore access."
            confirmLabel="Disconnect" busy={busy} onCancel={() => setDisconnecting(false)}
            onConfirm={() => void act(async () => {
              await unlinkGitHubAccount();
              // The account is unlinked even when the reload fails, so the row says so.
              if (!await refresh(failure => reloadWarning('GitHub settings', 'github:reload', failure)) && mounted.current) setData(current => current && { ...current, account: null });
              setDisconnecting(false);
            }, 'github:disconnect')} />} />
      </DividedList>
    </>}
  </section>;
}

/** Organization: connect the GitHub App installations available to its projects. */
export function GitHubOrganization({ orgId }: { orgId: string }) {
  return <GitHubSettings key={orgId} orgId={orgId} />;
}

export type InitialGitHubRepository = { repositoryId: string; fullName: string; defaultBranch: string };

/** Project: select repositories from the organization's connected installations. `canConnect`: the member administers the organization, so may connect GitHub installations; choosing repositories needs only the project. `onSaved` gets whether the GitHub reload after a save loaded. */
export function GitHubProject({ orgId, projectId, onSaved, canConnect = true, initialRepositories }: { orgId: string; projectId: string; onSaved?: (github: Promise<boolean>) => Promise<unknown>; canConnect?: boolean; initialRepositories?: InitialGitHubRepository[] }) {
  return <GitHubSettings key={`${orgId}:${projectId}`} orgId={orgId} projectId={projectId} onSaved={onSaved} canConnect={canConnect} initialRepositories={initialRepositories} />;
}

/** Instance: the GitHub App shared by every organization and member. */
export function GitHubAppSettings() {
  const dataKey = settingsKey('github-app');
  const [data, setData] = useState<GitHubAppData | null>(() => cachedSettings<GitHubAppData>(dataKey));
  const [created, setCreated] = useState(false);
  const [returnError, setReturnError] = useState('');
  const [loadError, setLoadError] = useState<ReadError>(null);
  const { mounted, pending } = useAction();
  const loading = useRef<AbortController | null>(null);
  const loaded = useRef(data !== null);
  useEffect(() => { rememberSettings(dataKey, data); }, [dataKey, data]);
  const refresh = (report?: (failure: unknown) => void) => {
    loading.current?.abort();
    const controller = new AbortController();
    loading.current = controller;
    return settleRead({ load: loadGitHubApp(controller.signal), signal: controller.signal, mounted, loaded, apply: setData, setError: setLoadError, report });
  };
  useMountEffect(() => {
    const result = takeGitHubCallbackResult();
    if (result?.appCreated) setCreated(true);
    if (result?.appError) setReturnError(gitHubAppErrorMessage(result.appError));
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
  return <section aria-label="GitHub app settings" className="grid gap-5">
    {loadError && <div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{loadError.message}</p>{!data && !loadError.refused && <Button size="sm" variant="secondary" className="justify-self-start" onClick={() => void refresh()}>Try again</Button>}</div>}
    {!data && !loadError && <SettingsSkeleton label="Loading GitHub app" />}
    {(!data || (!data.app && !data.available)) && returnError && <p role="alert" className="text-sm text-destructive">{returnError}</p>}
    {data && !data.app && !data.available && <SettingsStatus label="No GitHub app configured" description={<GitHubSetupNote />} />}
    {data && <GitHubAppSection data={data} created={created} returnError={returnError} onSwitched={async next => {
      if (mounted.current) { loaded.current = true; setData(next); }
      settingsCache.removeQueries({ queryKey: settingsKey('github') });
      return refresh(failure => reloadWarning('GitHub app', 'github-app:reload', failure));
    }} />}
  </section>;
}

/** Why GitHub cannot be connected here, and where to keep code instead. */
function GitHubSetupNote() {
  return <>This installation has no GitHub app. Keep your code in Built-in Git under Project → Source. <SetupGuideLink section="github">How to connect GitHub</SetupGuideLink></>;
}

const switchedNotice = 'Every member must connect GitHub again.';
const savedNotice = 'Your own app is saved. Installations and member connections stay. If you changed the client secret, every member must reconnect GitHub once.';
/** "2 members and 1 installation are still connected." */
const stillConnected = ({ installations, members }: GitHubAppData['connected']) => {
  const count = (n: number, one: string) => n ? [`${n} ${n === 1 ? one : `${one}s`}`] : [];
  return `${[...count(members, 'member'), ...count(installations, 'installation')].join(' and ')} ${members + installations === 1 ? 'is' : 'are'} still connected.`;
};

/** Installation administrators choose the GitHub App for the whole installation: the Hamster App, or one the team owns. The App changes only while nothing is connected, so the section also disconnects GitHub for everyone. The caller shows it to no one else. `returnError`: why the App setup GitHub returned from failed; it shows until the person acts. */
function GitHubAppSection({ data, created, returnError, onSwitched }: { data: GitHubAppData; created: boolean; returnError: string; onSwitched: (next: GitHubAppData) => Promise<boolean> }) {
  const [mode, setMode] = useState<'create' | 'existing' | 'return' | 'disconnect' | null>(null);
  const [expanded, setExpanded] = useState(false);
  const [reauthenticate, setReauthenticate] = useState(false);
  const { busy, notice, setNotice, formError, setFormError, act, mounted } = useAction(created ? switchedNotice : '', returnError);

  const run = (operation: () => Promise<string | void>, id?: string, success?: RunActionOptions['success']) => act(async () => {
    setReauthenticate(false);
    try { return await operation(); }
    catch (failure) {
      // The section asks to sign in again in its own words, not the server's.
      if (failure instanceof ApiError && failure.code === 'reauthentication_required') { if (mounted.current) setReauthenticate(true); return; }
      throw failure;
    }
  }, id, success);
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
    void run(() => createGitHubApp(organization || null));
  }
  function saveExisting(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const kept = data.app?.own ? data.app.slug : null;
    void run(async () => {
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
  const label = !data.app ? 'No GitHub app' : own ? 'Your own app' : data.app.own === false ? 'Hamster app' : data.app.slug;
  const blocked = data.connected.installations + data.connected.members > 0;
  return <section aria-label="GitHub app" className="grid gap-2" aria-busy={busy}>
    {formError && !reauthenticate && mode !== 'create' && mode !== 'existing' && <p role="alert" className="text-sm text-destructive">{formError}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {reauthenticate && <Reauthenticate message="Sign in again to change the GitHub app." />}
    <DividedList card>
      <DetailRow icon={<GitBranch size={16} />} title={label} meta={own ? data.app?.slug : undefined}
        actions={data.available && mode !== 'create' && mode !== 'existing' && <Button variant="secondary" size="sm" disabled={busy} autoFocus={expanded} aria-expanded={expanded} onClick={() => { setExpanded(!expanded); setMode(null); }}>Manage app</Button>}
        panel={data.available && expanded && mode !== 'create' && mode !== 'existing' && <div className="grid gap-2">
          <div className="flex flex-wrap gap-2">
            {!own && <Button variant="ghost" size="sm" disabled={busy || blocked} aria-describedby={blocked ? 'github-app-change-reason' : undefined} onClick={() => toggle('create')}>Create your own app</Button>}
            <Button variant="ghost" size="sm" disabled={busy || blocked} aria-describedby={blocked ? 'github-app-change-reason' : undefined} onClick={() => toggle('existing')}>Use an existing app</Button>
            {own && mode !== 'return' && <Button variant="ghost" size="sm" disabled={busy || blocked} aria-describedby={blocked ? 'github-app-change-reason' : undefined} aria-expanded={false} onClick={() => toggle('return')}>Return to the Hamster app</Button>}
          </div>
          {blocked && <p id="github-app-change-reason" className="text-sm text-muted-foreground">App changes are unavailable. {stillConnected(data.connected)}</p>}
        {data.available && own && mode === 'return' && <ConfirmInline label="Return to the Hamster app" message={`${PRODUCT_NAME} stops using your own app.`}
          confirmLabel="Return to the Hamster app" busy={busy} onCancel={() => setMode(null)}
          onConfirm={() => void run(async () => switched(await returnToHamsterGitHubApp(), switchedNotice), 'github-app:return')} />}
        </div>} />
    </DividedList>
    {data.available && expanded && blocked && <div className="grid gap-2">
      {mode === 'disconnect'
        ? <ConfirmInline label="Disconnect GitHub for everyone" message="This disconnects every installation and removes every project’s repository selections. Every member must connect GitHub again."
            confirmLabel="Disconnect GitHub for everyone" busy={busy} onCancel={() => setMode(null)}
            onConfirm={() => { let disconnected = false; void run(async () => {
              const next = await disconnectGitHubForEveryone();
              if (next.remains) return switched(next, next.remains);
              setMode(null);
              // One toast: this success, or the warning when the reload after it failed.
              disconnected = await onSwitched(next);
            }, 'github-app:disconnect', { id: 'github-app:disconnected', message: () => disconnected ? 'GitHub is disconnected for everyone.' : null }); }} />
        : <Button size="sm" variant="secondary" className="justify-self-start" disabled={busy} onClick={() => toggle('disconnect')}>Disconnect GitHub for everyone</Button>}
    </div>}
    {data.available && !own && mode === 'create' && <FormSection label="Create your own app" aria-label="Create your own app" aria-describedby={formError ? 'github-app-create-error' : undefined} onSubmit={create}>
      {formError && <p id="github-app-create-error" role="alert" tabIndex={-1} ref={element => element?.focus()} className="text-sm text-destructive">{formError}</p>}
      <fieldset disabled={busy} className="grid min-w-0 gap-3">
        <Field label="GitHub organization (optional)"><Input name="organization" autoFocus autoComplete="off" spellCheck={false} placeholder="e.g. acme" aria-describedby="github-app-organization-help" /></Field>
        <p id="github-app-organization-help" className="text-sm text-muted-foreground">Leave empty to create the app on your personal GitHub account.</p>
        <p className="text-sm text-muted-foreground">The app is public so every member can connect.</p>
        <SettingsActions busy={busy} submitLabel="Continue on GitHub" busyLabel="Creating…" onCancel={() => toggle('create')} />
      </fieldset>
    </FormSection>}
    {data.available && mode === 'existing' && <FormSection label="Use an existing app" aria-label="Use an existing app" aria-describedby={formError ? 'github-app-existing-error' : undefined} onSubmit={saveExisting}>
      {formError && <p id="github-app-existing-error" role="alert" tabIndex={-1} ref={element => element?.focus()} className="text-sm text-destructive">{formError}</p>}
      <fieldset disabled={busy} className="grid min-w-0 gap-3">
        <p className="text-sm text-muted-foreground">Set the app’s callback URL to <code className="break-all">{data.callbackUrl}</code>. Give it these repository permissions: Contents and Pull requests, read and write. Metadata, Checks, and Commit statuses, read.</p>
        <Field label="App ID"><Input name="appId" autoFocus type="number" min={1} step={1} inputMode="numeric" autoComplete="off" required /></Field>
        <Field label="Client ID"><Input name="clientId" autoComplete="off" spellCheck={false} required /></Field>
        <Field label="App slug"><Input name="slug" autoComplete="off" spellCheck={false} defaultValue={own ? data.app?.slug : undefined} required /></Field>
        <Field label="Private key"><Textarea name="privateKey" aria-label="Private key" rows={5} spellCheck={false} autoComplete="off" required
          placeholder="-----BEGIN RSA PRIVATE KEY-----" className="font-mono text-xs" /></Field>
        <Field label="Client secret"><Input name="clientSecret" type="password" autoComplete="off" required /></Field>
        <SettingsActions busy={busy} submitLabel={own ? 'Save app' : 'Use this app'} onCancel={() => toggle('existing')} />
      </fieldset>
    </FormSection>}
  </section>;
}

function GitHubSettings({ orgId, projectId, onSaved, canConnect = true, initialRepositories }: { orgId: string; projectId?: string; onSaved?: (github: Promise<boolean>) => Promise<unknown>; canConnect?: boolean; initialRepositories?: InitialGitHubRepository[] }) {
  // The last answer shows at once and the read below refreshes it (settings-cache.ts).
  const dataKey = settingsKey('github', orgId, projectId ?? '');
  const [data, setData] = useState<GitHubOrganizationData | null>(() => cachedSettings<GitHubOrganizationData>(dataKey));
  const [editing, setEditing] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [unfinished, setUnfinished] = useState(false);
  const [disconnecting, setDisconnecting] = useState<number | null>(null);
  const [loadError, setLoadError] = useState<ReadError>(null);
  const { busy, notice, setNotice, formError, setFormError, act, mounted, pending } = useAction();
  const loading = useRef<AbortController | null>(null);
  const inFlight = useRef(false);
  const wantFresh = useRef(false);
  const lastLoadedAt = useRef(0);
  const latestData = useRef<GitHubOrganizationData | null>(data);
  const loaded = useRef(data !== null);
  useEffect(() => { setUnfinished(false); }, [orgId]);
  useEffect(() => { latestData.current = data; rememberSettings(dataKey, data); }, [dataKey, data]);
  /** Reads only the installations or repository choices owned by this scope. */
  const refresh = async (report?: (failure: unknown) => void, options?: { fresh?: boolean }) => {
    loading.current?.abort();
    const fresh = Boolean(options?.fresh || wantFresh.current);
    const controller = new AbortController();
    loading.current = controller;
    inFlight.current = true;
    const signal = controller.signal;
    try {
      const ok = await settleRead({
        load: projectId
          ? loadGitHubProject(orgId, projectId, signal, { refresh: fresh })
          : loadGitHubOrganization(orgId, signal, { refresh: fresh }),
        signal, mounted, loaded,
        apply: next => { latestData.current = next; setData(next); },
        setError: setLoadError, report,
      });
      if (ok && !signal.aborted) {
        if (fresh) wantFresh.current = false;
        lastLoadedAt.current = Date.now();
      }
      return ok;
    } finally {
      if (loading.current === controller) inFlight.current = false;
    }
  };
  useMountEffect(() => {
    const result = takeGitHubCallbackResult();
    if (result?.connectionError) toast.error(gitHubConnectionErrorMessage(result.connectionError, result.organization), { id: 'github:connect-error' });
    else if (result?.connected && result.organization) setNotice(result.startedHere ? 'GitHub installations connected.' : 'GitHub installations connected. Return to the chat where you started setup and say connected.');
    else if (result?.connected) toast.success('Your GitHub account is connected.', { id: 'github:connected' });
    const loadOnMount = () => { if (document.visibilityState === 'visible' && !pending.current) void refresh(); };
    const loadOnFocus = () => {
      if (document.visibilityState !== 'visible' || pending.current || inFlight.current) return;
      if (!wantFresh.current && Date.now() - lastLoadedAt.current < 5_000) return;
      void refresh();
    };
    loadOnMount();
    window.addEventListener('focus', loadOnFocus);
    document.addEventListener('visibilitychange', loadOnFocus);
    return () => {
      loading.current?.abort();
      window.removeEventListener('focus', loadOnFocus);
      document.removeEventListener('visibilitychange', loadOnFocus);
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
    const repositories=chosen.map(({key,branch})=>{
      const repository=choices(project).find(r=>String(r.id)===key);
      if(!repository || installationId===undefined)throw new Error('Reload the repository list before saving.');
      return {installationId,repositoryId:repository.id,baseBranch:branch};
    });
    await selectProjectRepositories(orgId, project, repositories);
    // The picker stays open until the saved selection is loaded, so nothing shows the one before it.
    const github = refresh(failure => reloadWarning('GitHub settings', 'github-installations:reload', failure));
    await Promise.all([github, onSaved?.(github)]);
    setEditing(null);
  }
  const now = Date.now();
  const waiting = !!data?.githubWaitingAuthorizations?.some(item => item.organizationId === orgId && isWaitingForGitHub(item.githubNextStep, now));
  const expiresAt = nextGitHubExpiry([...(data?.githubWaitingAuthorizations?.map(item => item.githubNextStep) ?? []), ...(data?.projectRepositories.map(item => item.nextStep) ?? [])], now);
  const pendingRepositories = data?.projectRepositories.filter(r => r.projectId === projectId && !isWaitingForGitHub(r.nextStep, now)) ?? [];
  function connectGitHub() {
    if (pending.current) return;
    sendOnboardingEvent('github_setup_started', { orgId, projectId });
    const prevCount = data?.installations.length ?? 0;
    const prevRepos = data?.repositories.length ?? 0;
    wantFresh.current = true;
    const flow = authorizeInPopup(connectGitHubInstallations(orgId).then(r => r.connectUrl ?? r.redirectUrl), result => {
      if (result?.type === 'error') {
        const message = gitHubConnectionErrorMessage(result.code, result.scope === 'organization');
        if (mounted.current) setFormError(message);
        toast.error(message, { id: 'github:connect-error' });
        void refresh(undefined, { fresh: true });
        return;
      }
      void refresh(undefined, { fresh: true }).then(ok => {
        if (!ok || !mounted.current) return;
        const next = latestData.current;
        if (!next) return;
        const stillNeedsInstallation = next.installations.length === 0
          || (!!projectId && next.projectRepositories.some(r => r.projectId === projectId && (r.waiting === 'installation_not_connected' || r.waiting === 'installation_gone')));
        if (next.installations.length > prevCount || next.repositories.length > prevRepos) {
          setUnfinished(false);
          setAdding(false);
        } else if (stillNeedsInstallation) {
          setUnfinished(true);
        }
      });
    });
    void act(async () => { await flow; }, 'github-installations:connect');
  }
  /** Opens GitHub's App installation / repository-selection page so the member can share more repositories. */
  function manageRepositories() {
    if (pending.current) return;
    sendOnboardingEvent('github_setup_started', { orgId, projectId });
    wantFresh.current = true;
    const fallbackInstallUrl = data?.installUrl ?? null;
    const flow = authorizeInPopup(
      connectGitHubInstallations(orgId).then(r => r.connectUrl ?? r.installUrl ?? fallbackInstallUrl ?? r.redirectUrl),
      result => {
        if (result?.type === 'error') {
          const message = gitHubConnectionErrorMessage(result.code, result.scope === 'organization');
          if (mounted.current) { setNotice(''); setFormError(message); }
          toast.error(message, { id: 'github:connect-error' });
          void refresh(undefined, { fresh: true });
          return;
        }
        void refresh(undefined, result?.type === 'done' ? { fresh: true } : undefined);
      },
    );
    void act(async () => { await flow; }, 'github-installations:manage');
  }
  function connectInstallations() {
    if (pending.current) return;
    sendOnboardingEvent('github_setup_started', { orgId, projectId });
    const prevCount = data?.installations.length ?? 0;
    const prevRepos = data?.repositories.length ?? 0;
    wantFresh.current = true;
    const flow = authorizeInPopup(connectGitHubInstallations(orgId).then(({ redirectUrl }) => redirectUrl), result => {
      if (result?.type === 'error') {
        const message = gitHubConnectionErrorMessage(result.code, result.scope === 'organization');
        if (mounted.current) setFormError(message);
        toast.error(message, { id: 'github:connect-error' });
        void refresh(undefined, { fresh: true });
        return;
      }
      void refresh(undefined, { fresh: true }).then(ok => {
        if (!ok || !mounted.current) return;
        const next = latestData.current;
        if (next && (next.installations.length > prevCount || next.repositories.length > prevRepos)) {
          setUnfinished(false);
          setAdding(false);
        }
      });
    });
    void act(async () => { await flow; }, 'github-installations:connect');
  }
  const installActions = data && (canConnect ? <div className="grid gap-1.5">
    <div className="flex flex-wrap items-center gap-2">
      {!waiting && <Button size="sm" disabled={busy} onClick={connectGitHub}>Connect GitHub</Button>}
      {!waiting && unfinished && <Button size="sm" variant="secondary" disabled={busy} onClick={connectInstallations}>Installed the app? Finish connecting</Button>}
    </div>
    {!waiting && !unfinished && <p className="m-0 text-xs text-muted-foreground">
      Already installed?{' '}
      <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs" disabled={busy} onClick={connectInstallations}>Reconnect</Button>
    </p>}
  </div> : <div className="flex flex-wrap items-center gap-2">
    {data.installUrl && <Button size="sm" variant="outline" role="link" nativeButton={false} disabled={busy}
      onClick={() => { wantFresh.current = true; sendOnboardingEvent('github_setup_started', { orgId, projectId }); }}
      render={<a href={data.installUrl} target="_blank" rel="noopener noreferrer" />}>{projectId ? 'Install on GitHub' : 'Install GitHub app'}</Button>}
    <p className="text-sm text-muted-foreground">An organization admin connects GitHub installations.</p>
  </div>);
  const repositoriesUnavailable = data?.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Some installations' repositories couldn't be loaded from GitHub.</p>;
  const project = data?.projects.find(item => item.id === projectId);
  const canOpen = !!project && !data?.repositoriesUnavailable && choices(project.id).length > 0;
  /** Links the member's own GitHub account in the authorization popup, then reads again: the same flow as Settings → Personal → Source and Chief's GitHub card. */
  function linkAccount(toastId: string) {
    if (pending.current) return;
    wantFresh.current = true;
    const flow = authorizeInPopup(linkGitHubAccount().then(({ redirectUrl }) => redirectUrl), result => {
      if (result?.type === 'error') {
        const message = gitHubConnectionErrorMessage(result.code, result.scope === 'organization');
        if (mounted.current) { setNotice(''); setFormError(message); }
        toast.error(message, { id: 'github:account-error' });
        void refresh(undefined, { fresh: true });
        return;
      }
      if (result?.type === 'done' && mounted.current) {
        setNotice('GitHub connection refreshed.');
        toast.success('GitHub connection refreshed.', { id: 'github:account-refreshed' });
      }
      void refresh(undefined, result?.type === 'done' ? { fresh: true } : undefined);
    });
    void act(async () => { await flow; }, toastId);
  }
  const manageAction = data && (canConnect
    ? <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs font-medium underline underline-offset-4" disabled={busy} onClick={manageRepositories}>Add or manage repositories on GitHub</Button>
    : data.installUrl && <a href={data.installUrl} target="_blank" rel="noopener noreferrer"
        onClick={() => { wantFresh.current = true; sendOnboardingEvent('github_setup_started', { orgId, projectId }); }}
        className="font-medium text-primary underline underline-offset-4 hover:text-primary/80">Add or manage repositories on GitHub</a>);
  const reconnectAction = <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs text-muted-foreground hover:text-foreground" disabled={busy} onClick={() => linkAccount('github-installations:reconnect')}>Reconnect GitHub</Button>;
  const reconnect = data && !data.linkToListRepositories && data.installations.length > 0 && <p className="text-xs text-muted-foreground">
    Don’t see a repository? {manageAction ? <>{manageAction}, or {reconnectAction} to refresh access.</> : <>{reconnectAction} to refresh access.</>}
  </p>;
  return <section aria-label={projectId ? "Project repositories" : "GitHub connections"} className="grid gap-5" aria-busy={busy}>
    {!projectId && <PanelContentHeader title="Source" actions={data?.configured && canConnect && !waiting && <PanelAddAction label="Add source" open={adding} disabled={busy} onToggle={() => { setAdding(!adding); setFormError(''); }} />} />}
    <GitHubCodeExpiry key={expiresAt ?? 'none'} expiresAt={expiresAt} onExpire={() => setData(current => current && { ...current })} />
    {loadError && <div className="grid gap-2"><p role="alert" className="text-sm text-destructive">{loadError.message}</p>{!data&&!loadError.refused&&<Button size="sm" variant="secondary" className="justify-self-start" onClick={()=>void refresh()}>Try again</Button>}</div>}
    {formError && <p role="alert" className="text-sm text-destructive">{formError}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !loadError && (projectId && initialRepositories && initialRepositories.length > 0
      ? <DividedList card><DetailRow icon={<FolderGit2 size={16} />} title="Repositories"
          meta={initialRepositories.map(r => `${r.fullName}: ${r.defaultBranch}`).join(', ')}
          actions={<Button variant="ghost" size="sm" disabled>Loading…</Button>} /></DividedList>
      : <SettingsSkeleton label="Loading GitHub" rows={projectId ? 1 : 2} />)}
    {data && !data.configured && <SettingsStatus label="GitHub" description={data.unusable ?? <GitHubSetupNote />} />}
    {data?.configured && <>
      <GitHubWaitingApprovals authorizations={data.githubWaitingAuthorizations} now={now} />
      {!projectId && <>
      {adding && !waiting && canConnect && <DividedList as="div" card role="group" aria-label="Add GitHub source">
        <SettingsRow label="GitHub" control={installActions} />
      </DividedList>}
      <div className="grid gap-2">
        {data.installations.length === 0 && !adding && !waiting && <SettingsStatus label="No sources connected" />}
        {data.installations.length > 0 && <DividedList card>{data.installations.map(item => <DetailRow key={item.id} icon={<GitBranch size={16} />} title={item.account}
          meta={`GitHub · ${item.accountType}`}
          actions={disconnecting !== item.id && <Button variant="secondary" size="sm" disabled={busy} onClick={() => setDisconnecting(item.id)}>Disconnect</Button>}
          panel={disconnecting === item.id && <ConfirmInline label={`Disconnect ${item.account}`} message={`This disconnects ${item.account} and removes its projects’ repository selections.`}
            confirmLabel="Disconnect" busy={busy} onCancel={() => setDisconnecting(null)}
            onConfirm={() => void act(async () => {
              await disconnectGitHubInstallation(orgId, item.id);
              // The installation is disconnected even when the reload fails, so the list drops it.
              if (!await refresh(failure => reloadWarning('GitHub settings', 'github-installations:reload', failure)) && mounted.current) setData(current => current && { ...current, installations: current.installations.filter(installation => installation.id !== item.id) });
              setDisconnecting(null);
            }, 'github-installations:disconnect')} />} />)}</DividedList>}
        {repositoriesUnavailable}
      </div>
      </>}
      {projectId && <>
      {!project && <SettingsStatus label="Project unavailable" />}
      {(data.installations.length === 0 || data.projectRepositories.some(r => r.projectId === projectId && (r.waiting === 'installation_not_connected' || r.waiting === 'installation_gone'))) && <div className="grid gap-2">
        {!waiting && <p className="text-sm text-muted-foreground">{canConnect ? 'Connect GitHub on the account that owns your code.' : 'Install the GitHub app on the account that owns your code.'}</p>}
        {installActions}
      </div>}
      {repositoriesUnavailable}
      {data.linkToListRepositories && <DividedList card><DetailRow icon={<GitBranch size={16} />} title="Connect your GitHub account"
        meta="Connect your own GitHub account (or reconnect it once) to list the repositories you can push to."
        actions={<Button size="sm" disabled={busy} onClick={() => linkAccount('github-installations:account')}>Connect</Button>} /></DividedList>}
      {!canOpen && reconnect}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'installation_gone') && <p role="alert" className="text-sm text-destructive">GitHub no longer has the app installed for some of these repositories. Install it again, or disconnect that installation. Until then, they get no GitHub access.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'binder_gone') && <p role="alert" className="text-sm text-destructive">The member who added {data.projectRepositories.filter(r => r.projectId === projectId && r.waiting === 'binder_gone').map(r => r.fullName).join(', ')} is no longer in {PRODUCT_NAME}, so these repositories get no GitHub access. To bind a repository to yourself, use Select repositories and save with that repository selected; you need write access to it on GitHub.</p>}
      {pendingRepositories.some(r => r.waiting === 'binder_not_linked') && <p role="alert" className="text-sm text-destructive">The member who added {pendingRepositories.filter(r => r.waiting === 'binder_not_linked').map(r => r.fullName).join(', ')} must connect their GitHub account. Until then, these repositories get no GitHub access. To bind one to yourself instead, remove it, save, then choose it again; you need write access to it on GitHub.</p>}
      {pendingRepositories.some(r => r.waiting === 'binder_must_reconnect') && <p role="alert" className="text-sm text-destructive">The member who added {pendingRepositories.filter(r => r.waiting === 'binder_must_reconnect').map(r => r.fullName).join(', ')} must reconnect their GitHub account once. Until then, these repositories get no GitHub access. To bind one to yourself instead, remove it, save, then choose it again; you need write access to it on GitHub.</p>}
      {pendingRepositories.some(r => r.waiting === 'installation_not_connected') && <p role="alert" className="text-sm text-destructive">No member linked in {PRODUCT_NAME} reaches the GitHub installation of some of these repositories. A member who can push to one of them connects (or reconnects) their GitHub account. Until then, they get no GitHub access.</p>}
      <div className="grid gap-2">
        {project && (() => {
          const current = selected(project.id);
          if (data.repositoriesUnavailable && !current.length) return null;
          if (data.linkToListRepositories && !current.length) return null;
          return <DividedList card><DetailRow icon={<FolderGit2 size={16} />} title="Repositories"
            meta={current.length ? current.map(r => `${r.fullName}: ${r.baseBranch ?? r.defaultBranch}`).join(', ') : data.repositoriesUnavailable ? 'Repositories unavailable' : !data.repositories.length ? 'No repositories available' : editing === project.id ? undefined : 'No repositories selected'}
            actions={editing !== project.id && canOpen && <Button variant="ghost" size="sm" disabled={busy} onClick={() => { setFormError(''); setEditing(project.id); }}>Select repositories</Button>}>
            {editing === project.id && <RepositoryPicker legend={`Repositories for ${project.name}`} busy={busy}
              repositories={choices(project.id).map(r => ({ key: String(r.id), fullName: r.fullName, defaultBranch: r.defaultBranch, locked: r.locked }))}
              initial={current.map(r => ({ key: String(r.id), branch: r.baseBranch ?? r.defaultBranch }))}
              compatible={(chosen, next) => owner(project.id, chosen) === owner(project.id, next)}
              loadBranches={key => {
                const repo = choices(project.id).find(r => String(r.id) === key);
                if (!repo) return Promise.resolve({ branches: [], empty: true });
                return loadGitHubRepositoryBranches(orgId, project.id, repo.installationId, repo.id);
              }}
              notes={<>
                <p className="text-xs text-muted-foreground">Repositories for one project come from one GitHub account.</p>
                {canOpen && reconnect}
              </>}
              onSave={chosen => void act(() => save(project.id, chosen))}
              onCancel={() => { setEditing(null); setFormError(''); }} />}
          </DetailRow></DividedList>;
        })()}
        {data.installations.some(i => i.newRepositoryUrl) && <SettingsNote className="flex flex-wrap items-center gap-2 text-xs">
          Starting fresh?
          {data.installations.filter((i, n, all) => all.findIndex(j => j.account === i.account) === n).flatMap(i => i.newRepositoryUrl ? [<a key={i.id} className={buttonVariants({ size: 'sm', variant: 'outline' })} href={i.newRepositoryUrl} target="_blank" rel="noreferrer" onClick={() => { wantFresh.current = true; }}>New repository on {i.account}</a>] : [])}
          {PRODUCT_NAME} adds a first commit to an empty repository.
        </SettingsNote>}
      </div>
      </>}
    </>}
  </section>;
}

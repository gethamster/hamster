import { useEffect, useRef, useState, type FormEvent } from 'react';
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
import {
  connectGitHubInstallations, createGitHubApp, disconnectGitHubForEveryone, disconnectGitHubInstallation, gitHubAppErrorMessage, gitHubErrorMessage,
  linkGitHubAccount, loadGitHubAccount, loadGitHubApp, loadGitHubOrganization, returnToHamsterGitHubApp, saveOwnGitHubApp,
  selectProjectRepositories, takeGitHubCallbackResult, unlinkGitHubAccount,
  type GitHubAccountData, type GitHubAppData, type GitHubOrganizationData,
} from './github';
import { userMessage } from "./api-errors.mjs";

function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  /** `operation` may answer the notice to show; without one, `done` is shown. */
  async function act(operation: () => Promise<string | void>, done = '') {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try { const said = await operation(); if (mounted.current) setNotice(said || done); }
    catch (failure) { if (mounted.current) setError(userMessage(failure)); }
    finally { if (mounted.current) setBusy(false); }
  }
  return { busy, error, notice, setError, setNotice, act, mounted };
}

/** Personal: link the member's GitHub account so their threads push as them. */
export function GitHubAccount() {
  const [data, setData] = useState<GitHubAccountData | null>(null);
  const { busy, error, notice, setError, setNotice, act, mounted } = useAction();
  useEffect(() => {
    const result = takeGitHubCallbackResult();
    if (result?.connected) setNotice('GitHub connected.');
    if (result?.error) setError(gitHubErrorMessage(result.error));
    const controller = new AbortController();
    loadGitHubAccount(controller.signal).then(next => { if (mounted.current) setData(next); })
      .catch(failure => { if (!controller.signal.aborted) setError(userMessage(failure)); });
    return () => controller.abort();
  }, []);
  const refresh = async () => { const next = await loadGitHubAccount(); if (mounted.current) setData(next); };
  return <section aria-label="GitHub account" className="grid gap-5" aria-busy={busy}>
    <PanelContentHeader title="Source" />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !error && <LoadingPulse label="Loading…" />}
    {data && !data.configured && <SettingsStatus label="GitHub" description={data.unusable ?? "Not configured"} />}
    {data?.configured && <>
      <p className="text-sm text-muted-foreground">Branches and pull requests from threads you start use your GitHub account.</p>
      {data.account?.relinkToMint && <p role="alert" className="text-sm text-destructive">Reconnect your GitHub account once. Until you do, repositories you added get no GitHub access.</p>}
      {data.account?.relinkToList && <p role="alert" className="text-sm text-destructive">Reconnect your GitHub account once to list the repositories you can choose. Repositories you already added keep working.</p>}
      <DividedList card>
        <DetailRow icon={<GitBranch size={16} />} title="GitHub account"
          meta={data.account ? `Connected as ${data.account.login} · ${new Date(data.account.linkedAt).toLocaleString()}` : 'Not connected'}
          actions={<>
            <Button variant="ghost" size="sm" disabled={busy} onClick={() => void act(async () => { window.location.assign((await linkGitHubAccount()).redirectUrl); })}>{data.account ? 'Reconnect' : 'Connect'}</Button>
            {data.account && <Button variant="ghost" size="sm" disabled={busy} onClick={() => void act(async () => { await unlinkGitHubAccount(); await refresh(); }, 'GitHub disconnected.')}>Disconnect</Button>}
          </>} />
      </DividedList>
    </>}
  </section>;
}

/** Organization: connect the GitHub App installations available to its projects. `manageApp`: the member is an installation administrator, who may also change the App. */
export function GitHubOrganization({ orgId, hideHeader = false, manageApp = false }: { orgId: string; hideHeader?: boolean; manageApp?: boolean }) {
  return <GitHubSettings orgId={orgId} hideHeader={hideHeader} manageApp={manageApp} />;
}

/** Project: select repositories from the organization's connected installations. */
export function GitHubProject({ orgId, projectId, onSaved }: { orgId: string; projectId: string; onSaved?: () => Promise<unknown> }) {
  return <GitHubSettings orgId={orgId} projectId={projectId} hideHeader onSaved={onSaved} />;
}

type GitHubAppCallback = { created: boolean; error: string | null };

const switchedNotice = (app: string) => `${app} is in use. Install it on GitHub, then connect its installations. Every member must connect GitHub again.`;
const savedNotice = 'Your own App is saved. Installations and member connections stay. If you changed the client secret, every member must reconnect GitHub once.';
/** "2 members and 1 installation are still connected." */
const stillConnected = ({ installations, members }: GitHubAppData['connected']) => {
  const count = (n: number, one: string) => n ? [`${n} ${n === 1 ? one : `${one}s`}`] : [];
  return `${[...count(members, 'member'), ...count(installations, 'installation')].join(' and ')} ${members + installations === 1 ? 'is' : 'are'} still connected.`;
};

/** Installation administrators choose the GitHub App for the whole installation: the Hamster App, or one the team owns. The App changes only while nothing is connected, so the section also disconnects GitHub for everyone. The caller shows it to no one else. */
function GitHubAppSection({ callback, onSwitched }: { callback: GitHubAppCallback | null; onSwitched: () => Promise<void> }) {
  const [data, setData] = useState<GitHubAppData | null>(null);
  const [mode, setMode] = useState<'create' | 'existing' | 'return' | 'disconnect' | null>(null);
  const [reauthenticate, setReauthenticate] = useState(false);
  const { busy, error, notice, setError, setNotice, act, mounted } = useAction();
  useEffect(() => {
    const controller = new AbortController();
    loadGitHubApp(controller.signal).then(next => { if (mounted.current) setData(next); })
      .catch(failure => { if (!controller.signal.aborted) setError(userMessage(failure)); });
    return () => controller.abort();
  }, []);
  useEffect(() => {
    if (callback?.created) setNotice(switchedNotice('Your own App'));
    if (callback?.error) setError(gitHubAppErrorMessage(callback.error));
  }, [callback]);

  const run = (operation: () => Promise<string | void>, done = '') => act(async () => {
    setReauthenticate(false);
    try { return await operation(); }
    catch (failure) {
      if (failure instanceof ApiError && failure.code === 'reauthentication_required' && mounted.current) setReauthenticate(true);
      throw failure;
    }
  }, done);
  async function switched(next: GitHubAppData) {
    if (!mounted.current) return;
    setData(next); setMode(null);
    await onSwitched();
  }
  const toggle = (next: NonNullable<typeof mode>) => { setError(''); setMode(mode === next ? null : next); };
  function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const organization = formValue(new FormData(event.currentTarget), 'organization');
    void run(() => createGitHubApp(organization || null));
  }
  function saveExisting(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    // The same App with a new key or client secret keeps its installations and members.
    const kept = data?.app?.own ? data.app.slug : null;
    void run(async () => {
      const next = await saveOwnGitHubApp({
        appId: Number(formValue(values, 'appId')), clientId: formValue(values, 'clientId'), slug: formValue(values, 'slug'),
        privateKey: formValue(values, 'privateKey'), clientSecret: formValue(values, 'clientSecret'),
      });
      await switched(next);
      return next.app?.slug === kept ? savedNotice : switchedNotice('Your own App');
    });
  }

  if ((data && !data.app && !data.available) || (!data && !error)) return null;
  // `own` is unknown where this Studio cannot take its own App: the App is shown by its slug alone.
  const own = data?.app?.own === true;
  const label = !data?.app ? 'No GitHub App' : own ? 'Your own App' : data.app.own === false ? 'Hamster App' : data.app.slug;
  // The App changes only while nothing is connected. The same App can be saved again as things are.
  const blocked = !!data && data.connected.installations + data.connected.members > 0;
  return <section aria-label="GitHub App" className="grid gap-2" aria-busy={busy}>
    <h3 className="text-sm font-medium">GitHub App</h3>
    {error && !reauthenticate && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {reauthenticate && <Reauthenticate message="Sign in again to change the GitHub App." />}
    {data && <DividedList card>
      <DetailRow icon={<GitBranch size={16} />} title={label} meta={label === data.app?.slug ? undefined : data.app?.slug}
        actions={data.available && <>
          {!own && <Button variant="ghost" size="sm" disabled={busy || blocked} aria-expanded={mode === 'create'} onClick={() => toggle('create')}>Create your own App</Button>}
          <Button variant="ghost" size="sm" disabled={busy || (blocked && !own)} aria-expanded={mode === 'existing'} onClick={() => toggle('existing')}>Use an existing App</Button>
          {own && <Button variant="ghost" size="sm" disabled={busy || blocked} aria-expanded={mode === 'return'} onClick={() => toggle('return')}>Return to the Hamster App</Button>}
        </>}
        panel={data.available && own && mode === 'return' && <ConfirmInline label="Return to the Hamster App" message="Return to the Hamster App? Studio stops using your own App."
          confirmLabel="Return to the Hamster App" busy={busy} onCancel={() => setMode(null)}
          onConfirm={() => void run(async () => switched(await returnToHamsterGitHubApp()), switchedNotice('The Hamster App'))} />} />
    </DividedList>}
    {data?.available && blocked && <div className="grid gap-2">
      <p className="text-sm text-muted-foreground">{stillConnected(data.connected)} To change the App, disconnect GitHub for everyone first.</p>
      {mode === 'disconnect'
        ? <ConfirmInline label="Disconnect GitHub for everyone" message="Disconnect GitHub for everyone? Every installation is disconnected, and every member must connect GitHub again."
            confirmLabel="Disconnect GitHub for everyone" busy={busy} onCancel={() => setMode(null)}
            onConfirm={() => void run(async () => { const next = await disconnectGitHubForEveryone(); await switched(next); return next.remains ?? 'GitHub is disconnected for everyone.'; })} />
        : <Button size="sm" variant="secondary" className="justify-self-start" disabled={busy} onClick={() => toggle('disconnect')}>Disconnect GitHub for everyone</Button>}
    </div>}
    {data?.available && !own && mode === 'create' && <FormSection label="Create your own App" aria-label="Create your own App" onSubmit={create}>
      <fieldset disabled={busy} className="grid min-w-0 gap-3">
        <Field label="GitHub organization"><Input name="organization" autoComplete="off" spellCheck={false} placeholder="Your personal account" /></Field>
        <p className="text-sm text-muted-foreground">GitHub creates the App on this organization. Leave it empty to create it on your personal account. The App is public so that every member can connect, and your team can make it private on GitHub when every member is in the organization that owns it.</p>
        <div className="settings-form-actions">
          <Button type="button" size="sm" variant="ghost" onClick={() => setMode(null)}>Cancel</Button>
          <Button type="submit" size="sm">Continue on GitHub</Button>
        </div>
      </fieldset>
    </FormSection>}
    {data?.available && mode === 'existing' && <FormSection label="Use an existing App" aria-label="Use an existing App" onSubmit={saveExisting}>
      <fieldset disabled={busy} className="grid min-w-0 gap-3">
        <p className="text-sm text-muted-foreground">Set the App’s callback URL to <code className="break-all">{data.callbackUrl}</code>. Give it these repository permissions: Contents and Pull requests, read and write. Metadata, Checks, and Commit statuses, read.</p>
        <Field label="App ID"><Input name="appId" type="number" min={1} step={1} inputMode="numeric" autoComplete="off" required /></Field>
        <Field label="Client ID"><Input name="clientId" autoComplete="off" spellCheck={false} required /></Field>
        <Field label="App slug"><Input name="slug" autoComplete="off" spellCheck={false} defaultValue={own ? data.app?.slug : undefined} required /></Field>
        <Field label="Private key"><textarea name="privateKey" aria-label="Private key" rows={5} spellCheck={false} autoComplete="off" required
          placeholder="-----BEGIN RSA PRIVATE KEY-----" className="w-full resize-y rounded-lg border border-input bg-transparent px-3 py-2 font-mono text-xs outline-none" /></Field>
        <Field label="Client secret"><Input name="clientSecret" type="password" autoComplete="off" required /></Field>
        {own && <p className="text-sm text-muted-foreground">The same App with a new key or client secret keeps every connection. To save a different App, disconnect GitHub for everyone first.</p>}
        <div className="settings-form-actions">
          <Button type="button" size="sm" variant="ghost" onClick={() => setMode(null)}>Cancel</Button>
          <Button type="submit" size="sm">{own ? 'Save App' : 'Use this App'}</Button>
        </div>
      </fieldset>
    </FormSection>}
  </section>;
}

function GitHubSettings({ orgId, projectId, hideHeader, manageApp = false, onSaved }: { orgId: string; projectId?: string; hideHeader: boolean; manageApp?: boolean; onSaved?: () => Promise<unknown> }) {
  const [data, setData] = useState<GitHubOrganizationData | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [appCallback, setAppCallback] = useState<GitHubAppCallback | null>(null);
  const { busy, error, notice, setError, setNotice, act, mounted } = useAction();
  const refresh = async (signal?: AbortSignal) => {
    const next = await loadGitHubOrganization(orgId, signal);
    if (mounted.current && !signal?.aborted) setData(next);
  };
  useEffect(() => {
    const result = takeGitHubCallbackResult();
    if (result?.connected) setNotice(result.organization ? 'GitHub installations connected. Return to the chat where you started setup and say connected.' : 'GitHub installations connected.');
    if (result?.error) setError(`${gitHubErrorMessage(result.error)}${result.organization ? ' Return to the chat and say what this page showed.' : ''}`);
    if (result?.appCreated || result?.appError) setAppCallback({ created: result.appCreated, error: result.appError });
    const controller = new AbortController();
    refresh(controller.signal).catch(failure => { if (!controller.signal.aborted) setError(userMessage(failure)); });
    return () => controller.abort();
  }, [orgId]);

  const selected = (project: string) => data?.projectRepositories.filter(r => r.projectId === project) ?? [];
  // What the signed-in manager may choose, and every repository already selected,
  // which keeps its binder: one they don't reach is shown locked, removable only.
  const choices = (project: string) => [
    ...(data?.repositories ?? []).map(r => ({ installationId: r.installationId, id: r.id, fullName: r.fullName, defaultBranch: r.defaultBranch, locked: undefined as string | undefined })),
    ...selected(project).filter(r => !data?.repositories.some(item => item.id === r.id))
      .map(r => ({ installationId: r.installationId, id: r.id, fullName: r.fullName, defaultBranch: r.baseBranch ?? r.defaultBranch, locked: `chosen by ${r.binder ?? 'a former member'}` })),
  ];
  const owner = (project: string, key: string) => choices(project).find(r => String(r.id) === key)?.installationId;
  function edit(project: string) {
    setError('');
    setEditing(project);
  }
  async function save(project: string, chosen: PickedRepository[]) {
    const installationId = chosen.length ? owner(project, chosen[0].key) : undefined;
    const repositories=chosen.map(({key,branch})=>{
      const repository=choices(project).find(r=>String(r.id)===key);
      if(!repository || installationId===undefined)throw new Error('Reload the repository list before saving.');
      return {installationId,repositoryId:repository.id,baseBranch:branch};
    });
    await selectProjectRepositories(orgId, project, repositories);
    // The picker stays open until the saved selection is loaded, so nothing shows the one before it.
    await Promise.all([refresh(), onSaved?.()]);
    setEditing(null);
  }
  return <section aria-label={projectId ? "Project repositories" : "GitHub connections"} className="grid gap-5" aria-busy={busy}>
    {!hideHeader && <PanelContentHeader title="GitHub" actions={<Button variant="ghost" size="icon-sm" aria-label="Refresh GitHub" disabled={busy} onClick={() => void act(() => refresh())}><RefreshCw size={16} /></Button>} />}
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !error && <LoadingPulse label="Loading…" />}
    {data && !data.configured && <SettingsStatus label="GitHub" description={data.unusable ?? "Not configured"} />}
    {!projectId && manageApp && <GitHubAppSection callback={appCallback} onSwitched={() => refresh()} />}
    {data?.configured && <>
      {!projectId && <>
      <p className="text-sm text-muted-foreground">Install the {data.appSlug} GitHub App, then connect its installations.</p>
      <div className="grid gap-2">
        <h3 className="text-sm font-medium">Installations</h3>
        {data.installations.length === 0 && <SettingsStatus label="No GitHub accounts connected" />}
        {data.installations.length > 0 && <DividedList card>{data.installations.map(item => <DetailRow key={item.id} icon={<GitBranch size={16} />} title={item.account}
          meta={item.accountType}
          actions={<Button variant="ghost" size="sm" disabled={busy} onClick={() => void act(async () => { await disconnectGitHubInstallation(orgId, item.id); await refresh(); }, `${item.account} disconnected.`)}>Disconnect</Button>} />)}</DividedList>}
        <div className="flex flex-wrap gap-2">
          {data.installUrl && <a className={buttonVariants({ size: 'sm', variant: 'ghost' })} href={data.installUrl} target="_blank" rel="noreferrer">Install on GitHub</a>}
          <Button size="sm" variant="secondary" disabled={busy} onClick={() => void act(async () => { window.location.assign((await connectGitHubInstallations(orgId)).redirectUrl); })}>Connect installations</Button>
        </div>
        {data.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Some installations' repositories couldn't be loaded from GitHub.</p>}
      </div>
      </>}
      {projectId && <>
      {!data.projects.some(project => project.id === projectId) && <SettingsStatus label="Project unavailable" />}
      {data.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Some installations' repositories couldn't be loaded from GitHub.</p>}
      {data.linkToListRepositories && <p role="alert" className="text-sm text-destructive">Connect your own GitHub account (or reconnect it once) to list the repositories you can push to.</p>}
      {!data.linkToListRepositories && data.installations.length > 0 && <p className="text-xs text-muted-foreground">Don’t see a repository? <Button variant="link" size="sm" className="h-auto p-0 text-xs" disabled={busy} onClick={() => void act(async () => { window.location.assign((await linkGitHubAccount()).redirectUrl); })}>Reconnect GitHub</Button> to refresh what you can choose.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'installation_gone') && <p role="alert" className="text-sm text-destructive">GitHub no longer has the App installed for some of these repositories. Install it again, or disconnect that installation. Until then, they get no GitHub access.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'binder_gone') && <p role="alert" className="text-sm text-destructive">The member who added {data.projectRepositories.filter(r => r.projectId === projectId && r.waiting === 'binder_gone').map(r => r.fullName).join(', ')} is no longer in Studio, so these repositories get no GitHub access. To bind one to yourself, remove it, save, then choose it again; you need write access to it on GitHub.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'binder_not_linked') && <p role="alert" className="text-sm text-destructive">The member who added {data.projectRepositories.filter(r => r.projectId === projectId && r.waiting === 'binder_not_linked').map(r => r.fullName).join(', ')} must connect their GitHub account. Until then, these repositories get no GitHub access. To bind one to yourself instead, remove it, save, then choose it again; you need write access to it on GitHub.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'binder_must_reconnect') && <p role="alert" className="text-sm text-destructive">The member who added {data.projectRepositories.filter(r => r.projectId === projectId && r.waiting === 'binder_must_reconnect').map(r => r.fullName).join(', ')} must reconnect their GitHub account once. Until then, these repositories get no GitHub access. To bind one to yourself instead, remove it, save, then choose it again; you need write access to it on GitHub.</p>}
      {data.projectRepositories.some(r => r.projectId === projectId && r.waiting === 'installation_not_connected') && <p role="alert" className="text-sm text-destructive">No member linked in Studio reaches the GitHub installation of some of these repositories. A member who can push to one of them connects (or reconnects) their GitHub account. Until then, they get no GitHub access.</p>}
      <div className="grid gap-2">
        <DividedList card>{data.projects.filter(project => project.id === projectId && (!data.repositoriesUnavailable || selected(project.id).length > 0)).map(project => {
          const current = selected(project.id);
          return <DetailRow key={project.id} icon={<FolderGit2 size={16} />} title="Repositories"
            meta={current.length ? current.map(r => `${r.fullName}: ${r.baseBranch ?? r.defaultBranch}`).join(', ') : data.repositoriesUnavailable ? 'Repositories unavailable' : data.repositories.length ? 'No repositories selected' : 'No repositories available'}
            actions={editing !== project.id && !data.repositoriesUnavailable && choices(project.id).length > 0 && <Button variant="ghost" size="sm" disabled={busy || data.repositoriesUnavailable} onClick={() => edit(project.id)}>Choose</Button>}>
            {editing === project.id && <RepositoryPicker legend={`Repositories for ${project.name}`} busy={busy}
              repositories={choices(project.id).map(r => ({ key: String(r.id), fullName: r.fullName, defaultBranch: r.defaultBranch, locked: r.locked }))}
              initial={current.map(r => ({ key: String(r.id), branch: r.baseBranch ?? r.defaultBranch }))}
              compatible={(chosen, next) => owner(project.id, chosen) === owner(project.id, next)}
              notes={<p className="text-xs text-muted-foreground">Repositories for one project come from one GitHub account.</p>}
              onSave={chosen => void act(() => save(project.id, chosen), 'Repositories saved.')}
              onCancel={() => { setEditing(null); setError(''); }} />}
          </DetailRow>;
        })}</DividedList>
      </div>
      </>}
    </>}
  </section>;
}

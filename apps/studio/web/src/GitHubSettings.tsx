import { useEffect, useRef, useState } from 'react';
import { FolderGit2, GitBranch, RefreshCw } from 'lucide-react';
import { Button, buttonVariants } from './components/ui/button';
import { PanelContentHeader } from './components/PanelContentHeader';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { SettingsStatus } from './components/SettingsSection';
import { LoadingPulse } from './components/LoadingPulse';
import { RepositoryPicker, type PickedRepository } from './components/RepositoryPicker';
import {
  connectGitHubInstallations, disconnectGitHubInstallation, gitHubErrorMessage, linkGitHubAccount, loadGitHubAccount,
  loadGitHubOrganization, selectProjectRepositories, takeGitHubCallbackResult, unlinkGitHubAccount,
  type GitHubAccountData, type GitHubOrganizationData,
} from './github';
import { userMessage } from "./api-errors.mjs";

function useAction() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const mounted = useRef(true);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  async function act(operation: () => Promise<void>, done = '') {
    if (busy) return;
    setBusy(true); setError(''); setNotice('');
    try { await operation(); if (mounted.current) setNotice(done); }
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
    {data && !data.configured && <SettingsStatus label="GitHub" description="Not configured" />}
    {data?.configured && <>
      <p className="text-sm text-muted-foreground">Branches and pull requests from threads you start use your GitHub account.</p>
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

/** Organization: connect the GitHub App installations available to its projects. */
export function GitHubOrganization({ orgId, hideHeader = false }: { orgId: string; hideHeader?: boolean }) {
  return <GitHubSettings orgId={orgId} hideHeader={hideHeader} />;
}

/** Project: select repositories from the organization's connected installations. */
export function GitHubProject({ orgId, projectId, onSaved }: { orgId: string; projectId: string; onSaved?: () => Promise<unknown> }) {
  return <GitHubSettings orgId={orgId} projectId={projectId} hideHeader onSaved={onSaved} />;
}

function GitHubSettings({ orgId, projectId, hideHeader, onSaved }: { orgId: string; projectId?: string; hideHeader: boolean; onSaved?: () => Promise<unknown> }) {
  const [data, setData] = useState<GitHubOrganizationData | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const { busy, error, notice, setError, setNotice, act, mounted } = useAction();
  const refresh = async (signal?: AbortSignal) => {
    const next = await loadGitHubOrganization(orgId, signal);
    if (mounted.current && !signal?.aborted) setData(next);
  };
  useEffect(() => {
    const result = takeGitHubCallbackResult();
    if (result?.connected) setNotice(result.organization ? 'GitHub installations connected. Return to the chat where you started setup and say connected.' : 'GitHub installations connected.');
    if (result?.error) setError(`${gitHubErrorMessage(result.error)}${result.organization ? ' Return to the chat and say what this page showed.' : ''}`);
    const controller = new AbortController();
    refresh(controller.signal).catch(failure => { if (!controller.signal.aborted) setError(userMessage(failure)); });
    return () => controller.abort();
  }, [orgId]);

  const selected = (project: string) => data?.projectRepositories.filter(r => r.projectId === project) ?? [];
  const owner = (key: string) => data?.repositories.find(r => String(r.id) === key)?.installationId;
  function edit(project: string) {
    setError('');
    setEditing(project);
  }
  async function save(project: string, chosen: PickedRepository[]) {
    const installationId = chosen.length ? owner(chosen[0].key) : undefined;
    const repositories=chosen.map(({key,branch})=>{
      const repository=data?.repositories.find(r=>String(r.id)===key);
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
    {data && !data.configured && <SettingsStatus label="GitHub" description="Not configured" />}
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
      <div className="grid gap-2">
        <DividedList card>{data.projects.filter(project => project.id === projectId && (!data.repositoriesUnavailable || selected(project.id).length > 0)).map(project => {
          const current = selected(project.id);
          return <DetailRow key={project.id} icon={<FolderGit2 size={16} />} title="Repositories"
            meta={current.length ? current.map(r => `${r.fullName}: ${r.baseBranch ?? r.defaultBranch}`).join(', ') : data.repositoriesUnavailable ? 'Repositories unavailable' : data.repositories.length ? 'No repositories selected' : 'No repositories available'}
            actions={editing !== project.id && !data.repositoriesUnavailable && data.repositories.length > 0 && <Button variant="ghost" size="sm" disabled={busy || data.repositoriesUnavailable || data.repositories.length === 0} onClick={() => edit(project.id)}>Choose</Button>}>
            {editing === project.id && <RepositoryPicker legend={`Repositories for ${project.name}`} busy={busy}
              repositories={data.repositories.map(r => ({ key: String(r.id), fullName: r.fullName, defaultBranch: r.defaultBranch }))}
              initial={current.map(r => ({ key: String(r.id), branch: r.baseBranch ?? r.defaultBranch }))}
              compatible={(chosen, next) => owner(chosen) === owner(next)}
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

import { useEffect, useRef, useState } from 'react';
import { FolderGit2, GitBranch, RefreshCw } from 'lucide-react';
import { Button, buttonVariants } from './components/ui/button';
import { PanelContentHeader } from './components/PanelContentHeader';
import { DividedList } from './components/DividedList';
import { DetailRow } from './components/DetailRow';
import { Input } from './components/ui/input';
import { SourceMerges } from './SourceMerges';
import {
  connectGitHubInstallations, disconnectGitHubInstallation, gitHubErrorMessage, linkGitHubAccount, loadGitHubAccount,
  loadGitHubOrganization, selectProjectRepositories, takeGitHubCallbackResult, unlinkGitHubAccount,
  type GitHubAccountData, type GitHubOrganizationData,
} from './github';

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
    catch (failure) { if (mounted.current) setError((failure as Error).message); }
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
      .catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => controller.abort();
  }, []);
  const refresh = async () => { const next = await loadGitHubAccount(); if (mounted.current) setData(next); };
  return <section aria-label="GitHub account" className="grid gap-5" aria-busy={busy}>
    <PanelContentHeader title="Source" />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading…</p>}
    {data && !data.configured && <p className="text-sm text-muted-foreground">This installation has no GitHub App yet. An operator sets it up with <code>cargo dev github-app</code> or the installation's GitHub settings.</p>}
    {data?.configured && <>
      <p className="text-sm text-muted-foreground">Branches and pull requests from threads you start are created as your GitHub account. Your token never enters a sandbox: the gateway adds it to requests to GitHub.</p>
      <DividedList>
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

/** Organization: connect App installations and choose each project's repositories. */
export function GitHubOrganization({ orgId }: { orgId: string }) {
  const [data, setData] = useState<GitHubOrganizationData | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [history, setHistory] = useState<string | null>(null);
  const [chosen, setChosen] = useState<number[]>([]);
  const [branches, setBranches] = useState<Record<number,string>>({});
  const { busy, error, notice, setError, setNotice, act, mounted } = useAction();
  const refresh = async (signal?: AbortSignal) => {
    const next = await loadGitHubOrganization(orgId, signal);
    if (mounted.current && !signal?.aborted) setData(next);
  };
  useEffect(() => {
    const result = takeGitHubCallbackResult();
    if (result?.connected) setNotice('GitHub installations connected.');
    if (result?.error) setError(gitHubErrorMessage(result.error));
    const controller = new AbortController();
    refresh(controller.signal).catch(failure => { if (!controller.signal.aborted) setError((failure as Error).message); });
    return () => controller.abort();
  }, [orgId]);

  const selected = (project: string) => data?.projectRepositories.filter(r => r.projectId === project) ?? [];
  const installation = (ids: number[]) => data?.repositories.find(r => ids.includes(r.id))?.installationId;
  function edit(project: string) {
    setError('');setHistory(null);
    setEditing(project); setChosen(selected(project).map(r => r.id));
    setBranches(Object.fromEntries(selected(project).map(r => [r.id,r.baseBranch ?? r.defaultBranch])));
  }
  function toggle(id: number) {
    const owner = data?.repositories.find(r => r.id === id)?.installationId;
    setChosen(current => current.includes(id) ? current.filter(c => c !== id)
      : [...current.filter(c => data?.repositories.find(r => r.id === c)?.installationId === owner), id]);
  }
  async function save(project: string) {
    const installationId = installation(chosen);
    const repositories=chosen.map(repositoryId=>{
      const repository=data?.repositories.find(r=>r.id===repositoryId);
      if(!repository || installationId===undefined)throw new Error('Reload the repository list before saving.');
      return {installationId,repositoryId,baseBranch:branches[repositoryId] ?? repository.defaultBranch};
    });
    await selectProjectRepositories(orgId, project, repositories);
    setEditing(null);
    await refresh();
  }

  return <section aria-label="Source" className="grid gap-5" aria-busy={busy}>
    <PanelContentHeader title="Source" actions={<Button variant="ghost" size="icon-sm" aria-label="Refresh GitHub" disabled={busy} onClick={() => void act(() => refresh())}><RefreshCw size={16} /></Button>} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    {notice && <p role="status" className="text-sm">{notice}</p>}
    {!data && !error && <p role="status" className="text-sm text-muted-foreground">Loading…</p>}
    {data && !data.configured && <p className="text-sm text-muted-foreground">This installation has no GitHub App yet. An operator sets it up with <code>cargo dev github-app</code> or the installation's GitHub settings.</p>}
    {data?.configured && <>
      <p className="text-sm text-muted-foreground">Install the {data.appSlug} GitHub App on the accounts whose repositories your projects work on. Thread environments clone a project's repositories, and push as the member who started the thread.</p>
      <div className="grid gap-2">
        <h3 className="text-sm font-medium">Installations</h3>
        {data.installations.length === 0 && <p className="text-sm text-muted-foreground">No GitHub accounts connected yet.</p>}
        {data.installations.length > 0 && <DividedList>{data.installations.map(item => <DetailRow key={item.id} icon={<GitBranch size={16} />} title={item.account}
          meta={item.accountType}
          actions={<Button variant="ghost" size="sm" disabled={busy} onClick={() => void act(async () => { await disconnectGitHubInstallation(orgId, item.id); await refresh(); }, `${item.account} disconnected.`)}>Disconnect</Button>} />)}</DividedList>}
        <div className="flex flex-wrap gap-2">
          {data.installUrl && <a className={buttonVariants({ size: 'sm', variant: 'ghost' })} href={data.installUrl} target="_blank" rel="noreferrer">Install on GitHub</a>}
          <Button size="sm" variant="secondary" disabled={busy} onClick={() => void act(async () => { window.location.assign((await connectGitHubInstallations(orgId)).redirectUrl); })}>Connect installations</Button>
        </div>
        <p className="text-xs text-muted-foreground">Install the App on GitHub for the accounts and repositories you want, then connect: Studio adds every installation your GitHub account can access.</p>
        {data.repositoriesUnavailable && <p role="alert" className="text-sm text-destructive">Some installations' repositories couldn't be loaded from GitHub.</p>}
      </div>
      <div className="grid gap-2">
        <h3 className="text-sm font-medium">Project repositories</h3>
        {data.projects.length === 0 && <p className="text-sm text-muted-foreground">Create a project first.</p>}
        <DividedList>{data.projects.map(project => {
          const current = selected(project.id);
          return <DetailRow key={project.id} icon={<FolderGit2 size={16} />} title={project.name}
            meta={current.length ? current.map(r => `${r.fullName}: ${r.baseBranch ?? r.defaultBranch}`).join(', ') : 'No repositories'}
            actions={editing !== project.id && <>
              <Button variant="ghost" size="sm" disabled={busy || data.repositories.length === 0} onClick={() => edit(project.id)}>Choose</Button>
              {current.length > 0 && <Button variant="ghost" size="sm" aria-label={`Merge history for ${project.name}`} aria-expanded={history===project.id} onClick={()=>setHistory(value=>value===project.id?null:project.id)}>Merge history</Button>}
            </>}>
            {editing === project.id && <form className="grid gap-2" onSubmit={event => { event.preventDefault(); void act(() => save(project.id), 'Repositories saved.'); }}>
              <fieldset className="grid gap-1 max-h-64 overflow-auto">
                <legend className="sr-only">Repositories for {project.name}</legend>
                {data.repositories.map(repository => <div key={repository.id} className="grid gap-2 py-1">
                  <label className="flex items-center gap-2 text-sm">
                    <input type="checkbox" disabled={busy} checked={chosen.includes(repository.id)} onChange={() => toggle(repository.id)} />
                    <span>{repository.fullName}</span>
                  </label>
                  {chosen.includes(repository.id) && <label className="grid gap-1 pl-6 text-sm">Base branch
                    <Input aria-label={`${repository.fullName} base branch`} required maxLength={255} disabled={busy}
                      value={branches[repository.id] ?? repository.defaultBranch}
                      onChange={event=>setBranches(current=>({...current,[repository.id]:event.target.value}))} />
                  </label>}
                </div>)}
              </fieldset>
              <p className="text-xs text-muted-foreground">Repositories for one project come from one GitHub account.</p>
              <p className="text-xs text-muted-foreground">New threads use this selection. Existing threads keep the repositories and base branches they first started with.</p>
              <div className="flex gap-2"><Button size="sm" type="submit" disabled={busy}>Save</Button><Button size="sm" variant="ghost" type="button" onClick={() => {setEditing(null);setError('');}}>Cancel</Button></div>
            </form>}
            {history===project.id && <SourceMerges key={`${orgId}:${project.id}`} orgId={orgId} projectId={project.id} repositories={Object.fromEntries(data.repositories.map(repository=>[String(repository.id),repository.fullName]))}/>}
          </DetailRow>;
        })}</DividedList>
      </div>
    </>}
  </section>;
}

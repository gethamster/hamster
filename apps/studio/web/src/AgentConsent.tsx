import { useEffect, useRef, useState, type FormEvent } from 'react';
import { Field } from './admin/AdminControls';
import { PageContent } from './components/PageContent';
import { PageHeader } from './components/PageHeader';
import { PageShell } from './components/PageShell';
import { PillPicker } from './components/PillPicker';
import { ProjectChecks } from './components/ProjectChecks';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { LoadingPulse } from './components/LoadingPulse';
import { userMessage } from "./api-errors.mjs";
import { toast } from './components/ui/sonner';

export type ConsentView = {
  client: {
    name: string; verified: boolean; redirectHost: string;
    /** The host whose client metadata document names this client. */
    publisher?: string | null;
  };
  userName: string;
  projects: { id: string; name: string; orgId?: string }[];
  /** Organizations where a member with no project yet may create one. */
  createProjectIn?: { id: string; name: string }[];
  request: Record<string, string | null>;
  csrfToken: string;
};
const loadFailure = 'Studio couldn’t load this connection request. Reload the page.';
const signInAttemptKey = 'studio.agentConsent.signInRequest';
const signInLoopWindowMs = 10_000;

// Browser policy may deny this optional rapid-repeat marker.
function readSignInAttempt(): string | null {
  try {
    return sessionStorage.getItem(signInAttemptKey);
  } catch {
    return null;
  }
}
function writeSignInAttempt(value: string | null): boolean {
  try {
    if (value === null) sessionStorage.removeItem(signInAttemptKey);
    else sessionStorage.setItem(signInAttemptKey, value);
    return true;
  } catch {
    return false;
  }
}

/** OAuth consent shares product controls but does not mount the workspace. */
export function AgentConsent() {
  const query = new URLSearchParams(window.location.hash.slice(1)).get('request') ?? '';
  const authorizationUrl = `/oauth/authorize?${query}`;
  const [view, setView] = useState<ConsentView>();
  const [loading, setLoading] = useState(true);
  const signInStarted = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  function signIn() {
    if (signInStarted.current) return;
    setView(undefined);
    setError('');
    setLoading(true);
    setBusy(false);

    const reason = new URLSearchParams(window.location.search).get('identityError')
      ?? new URLSearchParams(query).get('identityError');
    if (reason !== null) {
      const original = query.split('&')
        .filter(part => !new URLSearchParams(part).has('identityError')).join('&');
      const recovery = new URLSearchParams({
        identityError: reason, next: `/oauth/authorize?${original}`,
      });
      signInStarted.current = true;
      window.location.replace(`/?${recovery}`);
      return;
    }
    const saved = readSignInAttempt();
    const attempt = new URLSearchParams(saved ?? '');
    const now = Date.now();
    const elapsed = now - Number(attempt.get('startedAt'));
    const sameRequest = attempt.get('request') === authorizationUrl;
    const repeat = sameRequest && elapsed >= 0 && elapsed <= signInLoopWindowMs;
    const marker = repeat ? saved : new URLSearchParams({
      request: authorizationUrl, startedAt: String(now),
    }).toString();
    // A blocked write disables suppression too; repeats keep their original timestamp.
    const stored = writeSignInAttempt(marker);
    if (repeat && stored) {
      setError(loadFailure);
      setLoading(false);
      return;
    }
    signInStarted.current = true;
    window.location.replace(authorizationUrl);
  }

  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const response = await fetch(authorizationUrl, {
          headers: { Accept: 'application/json' }, credentials: 'same-origin',
          cache: 'no-store', signal: controller.signal,
        });
        if (controller.signal.aborted || signInStarted.current) return;
        if (response.status === 401) {
          signIn();
          return;
        }
        const data = await response.json();
        if (!response.ok) throw new Error(data.error || loadFailure);
        const attempt = new URLSearchParams(readSignInAttempt() ?? '');
        if (attempt.get('request') === authorizationUrl) {
          writeSignInAttempt(null);
        }
        setView(data);
      } catch (failure) {
        if (!controller.signal.aborted) setError(userMessage(failure, loadFailure));
      } finally {
        if (!controller.signal.aborted && !signInStarted.current) setLoading(false);
      }
    })();
    return () => controller.abort();
  }, [authorizationUrl]);

  // Ends this browser's Studio session, then signs in again for the same request with the provider's
  // account chooser shown. The sign-in page opens no provider by itself for this attempt.
  async function switchAccount() {
    if (busy || !view) return;
    setBusy(true); setError('');
    try {
      const response = await fetch('/auth/session/end', {
        method: 'POST', credentials: 'same-origin', headers: { 'X-Studio-CSRF': view.csrfToken },
      });
      if (!response.ok) throw new Error('Supabuild couldn’t sign you out. Reload the page and try again.');
      window.location.assign(`/auth/login?another_account=true&next=${encodeURIComponent(authorizationUrl)}`);
    } catch (failure) {
      setError(userMessage(failure, 'Supabuild couldn’t sign you out. Reload the page and try again.'));
      setBusy(false);
    }
  }
  async function decide(approve: boolean, projectId: string, alsoProjectIds: string[]) {
    if (busy || !view) return;
    setBusy(true); setError('');
    try {
      const response = await fetch('/oauth/authorize', {
        method: 'POST', credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json', 'X-Studio-CSRF': view.csrfToken },
        body: JSON.stringify({ request: view.request, projectId: projectId || null, alsoProjectIds: approve ? alsoProjectIds : [], approve }),
      });
      if (response.status === 401) {
        signIn();
        return;
      }
      const result = await response.json();
      if (!response.ok) throw new Error(result.error || 'Studio couldn’t connect the agent. Try again.');
      window.location.assign(result.redirectUrl);
    } catch (failure) {
      const message = userMessage(failure, 'Studio couldn’t connect the agent. Try again.');
      if (approve) setError(message); else toast.error(message, { id: 'agent-consent:cancel' }); setBusy(false);
    }
  }
  // An organization admin with no project creates the one this agent connects to.
  async function createProject(orgId: string, name: string) {
    if (busy || !view) return '';
    setBusy(true); setError('');
    try {
      const response = await fetch(`/api/v1/admin/organizations/${encodeURIComponent(orgId)}/projects`, {
        method: 'POST', credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json', 'X-Studio-CSRF': view.csrfToken },
        body: JSON.stringify({ name }),
      });
      if (response.status === 401) {
        signIn();
        return '';
      }
      const result = await response.json();
      if (!response.ok) throw new Error(result.error || 'Studio couldn’t create the project. Try again.');
      setView({ ...view, projects: [{ id: result.id, name }] });
      return result.id as string;
    } catch (failure) {
      setError(userMessage(failure, 'Studio couldn’t create the project. Try again.'));
      return '';
    } finally { setBusy(false); }
  }

  return <PageShell screenKey="agent-consent"><PageContent spacing="responsive">
    <div className="mx-auto grid w-full max-w-2xl gap-5">
      {view ? <AgentConsentForm view={view} busy={busy} error={error} onDecide={(approve, projectId, alsoProjectIds) => void decide(approve, projectId, alsoProjectIds)} onCreateProject={createProject} onSwitchAccount={() => void switchAccount()} /> : <>
        {!loading && <PageHeader title="Connect your agent" />}
        {loading && <LoadingPulse label="Loading connection request…" />}
        {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      </>}
    </div>
  </PageContent></PageShell>;
}

/** A loaded connection request: who is connecting, what it may do, the project it works in, and any further projects
 * of the same organization it may also work in. The loader sends the person's choice; the form holds only what they pick. `onCreateProject` resolves to the new project's id, or "" when
 * it failed. */
export function AgentConsentForm({ view, busy, error, onDecide, onCreateProject, onSwitchAccount }: {
  view: ConsentView; busy: boolean; error: string;
  onDecide: (approve: boolean, projectId: string, alsoProjectIds: string[]) => void;
  onCreateProject: (orgId: string, name: string) => Promise<string>;
  onSwitchAccount?: () => void;
}) {
  const [project, setProject] = useState(() => view.projects.length === 1 ? view.projects[0].id : '');
  const [also, setAlso] = useState<string[]>([]);
  const chosen = view.projects.find(item => item.id === project);
  // A connection stays in one organization: only its first project's organization is offered.
  const others = chosen?.orgId ? view.projects.filter(item => item.id !== chosen.id && item.orgId === chosen.orgId) : [];
  const alsoChosen = also.filter(id => others.some(item => item.id === id));
  const [projectName, setProjectName] = useState(() => view.projects.length ? '' : view.createProjectIn?.[0]?.name ?? '');
  const [createOrg, setCreateOrg] = useState(() => view.projects.length ? '' : view.createProjectIn?.[0]?.id ?? '');

  function submit(event: FormEvent<HTMLFormElement>) { event.preventDefault(); onDecide(true, project, alsoChosen); }
  async function createProject(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const org = view.createProjectIn?.find(item => item.id === createOrg) ?? view.createProjectIn?.[0];
    if (busy || !org || !projectName.trim()) return;
    const id = await onCreateProject(org.id, projectName.trim());
    // The button names both steps, so the person's one click also approves the connection.
    if (id) { setProject(id); onDecide(true, id, []); }
  }

  return <>
    <PageHeader title={`Connect ${view.client.name}`} />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <p>Signed in as {view.userName}.{onSwitchAccount && <> Not you? <button type="button" disabled={busy} onClick={onSwitchAccount} className="underline underline-offset-4">Use another account</button></>}</p>
    {view.client.verified && view.client.publisher && <p>This agent’s name comes from <strong>{view.client.publisher}</strong>. After you connect, you return to <strong>{view.client.redirectHost}</strong>.</p>}
    {!view.client.verified && <p><strong>Unverified agent.</strong> This app registered itself; this installation has not verified its name. After you connect, you return to <strong>{view.client.redirectHost}</strong>. Continue only if you started this connection there.</p>}
    <p>This agent will act with your current permissions in each project you select. It can read and update shared work, submit builds, and make decisions you are authorized to make. Content of the selected projects will be sent to the agent’s provider.</p>
    <p>The connection expires in 30 days. You can revoke it at any time in <a href="/#settings/agents" target="_blank" rel="noopener noreferrer" className="underline underline-offset-4">Settings → Agents</a>.</p>
    {!view.projects.length && !!view.createProjectIn?.length && <form onSubmit={createProject} className="grid gap-4" aria-busy={busy}>
      <p>You don’t have a project yet. Name one for this agent to work in. Afterwards, connect GitHub and choose its repositories so it can deliver code.</p>
      {view.createProjectIn.length > 1 && <Field label="Organization"><PillPicker variant="field" ariaLabel="Organization" name="organization" required
        value={createOrg || view.createProjectIn[0].id} disabled={busy} onChange={setCreateOrg}
        options={view.createProjectIn.map(item => ({ value: item.id, label: item.name }))} /></Field>}
      <Field label="Project name"><Input required value={projectName} disabled={busy} onChange={event => setProjectName(event.target.value)} placeholder="Product" /></Field>
      <Button type="submit" className="justify-self-start" disabled={busy || !projectName.trim()}>{busy ? 'Connecting…' : 'Create project and connect'}</Button>
    </form>}
    {!!view.projects.length && <form onSubmit={submit} className="grid gap-4" aria-busy={busy}>
      <Field label="Project"><PillPicker variant="field" ariaLabel="Project" name="project" required value={project}
        placeholder="Choose a project" disabled={busy} onChange={setProject}
        options={view.projects.map(item => ({ value: item.id, label: item.name }))} /></Field>
      {others.length > 0 && <>
        <ProjectChecks projects={others} value={alsoChosen} disabled={busy} onChange={setAlso} />
        <p className="text-sm text-muted-foreground">The agent works in the first project unless it names another. It can carry what it reads in one project into another.</p>
      </>}
      <div className="flex flex-wrap gap-2">
        <Button type="submit" disabled={busy || !project}>{busy ? 'Connecting…' : 'Connect agent'}</Button>
        <Button type="button" variant="ghost" disabled={busy} onClick={() => onDecide(false, project, [])}>Cancel</Button>
      </div>
    </form>}
  </>;
}

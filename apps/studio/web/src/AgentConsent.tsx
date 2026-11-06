import { useEffect, useState, type FormEvent } from 'react';
import { Field } from './admin/AdminControls';
import { PageContent } from './components/PageContent';
import { PageHeader } from './components/PageHeader';
import { PageShell } from './components/PageShell';
import { PillPicker } from './components/PillPicker';
import { Button } from './components/ui/button';
import { LoadingPulse } from './components/LoadingPulse';

type ConsentView = {
  client: { name: string; verified: boolean; redirectHost: string };
  userName: string;
  projects: { id: string; name: string }[];
  request: Record<string, string | null>;
  csrfToken: string;
};

/** OAuth consent shares product controls but does not mount the workspace. */
export function AgentConsent() {
  const query = new URLSearchParams(window.location.hash.slice(1)).get('request') ?? '';
  const authorizationUrl = `/oauth/authorize?${query}`;
  const [view, setView] = useState<ConsentView>();
  const [project, setProject] = useState('');
  const [loading, setLoading] = useState(true);
  const [signedOut, setSignedOut] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const response = await fetch(authorizationUrl, {
          headers: { Accept: 'application/json' }, credentials: 'same-origin',
          cache: 'no-store', signal: controller.signal,
        });
        if (response.status === 401) { setSignedOut(true); return; }
        const data = await response.json();
        if (!response.ok) throw new Error(data.error || 'Unable to load this connection request.');
        setView(data);
      } catch (failure) {
        if (!controller.signal.aborted) setError(failure instanceof Error ? failure.message : 'Unable to load this connection request.');
      } finally { if (!controller.signal.aborted) setLoading(false); }
    })();
    return () => controller.abort();
  }, [authorizationUrl]);

  async function decide(approve: boolean) {
    if (busy || !view) return;
    if (approve && !project) { setError('Choose a project.'); return; }
    setBusy(true); setError('');
    try {
      const response = await fetch('/oauth/authorize', {
        method: 'POST', credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json', 'X-Studio-CSRF': view.csrfToken },
        body: JSON.stringify({ request: view.request, projectId: project || null, approve }),
      });
      const result = await response.json();
      if (!response.ok) throw new Error(result.error || 'Unable to connect.');
      window.location.assign(result.redirectUrl);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : 'Unable to connect.'); setBusy(false);
    }
  }
  function submit(event: FormEvent<HTMLFormElement>) { event.preventDefault(); void decide(true); }

  return <PageShell screenKey="agent-consent"><PageContent spacing="responsive">
    <div className="mx-auto grid w-full max-w-2xl gap-5">
      <PageHeader title={view ? `Connect ${view.client.name}` : 'Connect your agent'} />
      {loading && <LoadingPulse label="Loading connection request…" />}
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      {signedOut && <>
        <p>Sign in to this System instance to continue.</p>
        <Button nativeButton={false} className="justify-self-start" render={<a href={authorizationUrl} />}>Sign in</Button>
      </>}
      {view && <>
        <p>Signed in as {view.userName}.</p>
        {!view.client.verified && <p><strong>Unverified agent.</strong> This app registered itself; this installation has not verified its name. After you connect, you return to <strong>{view.client.redirectHost}</strong>. Continue only if you started this connection there.</p>}
        <p>This agent will act with your current permissions in the selected project. It can read and update shared work, submit builds, and make decisions you are authorized to make. Selected project content will be sent to the agent’s provider.</p>
        <p>The connection expires in 30 days. You can disconnect it at any time in Settings → Agents.</p>
        <form onSubmit={submit} className="grid gap-4" aria-busy={busy}>
          <Field label="Project"><PillPicker variant="field" ariaLabel="Project" name="project" required value={project}
            placeholder="Choose a project" disabled={busy} onChange={setProject}
            options={view.projects.map(item => ({ value: item.id, label: item.name }))} /></Field>
          <div className="flex flex-wrap gap-2">
            <Button type="submit" disabled={busy || !project}>{busy ? 'Connecting…' : 'Connect agent'}</Button>
            <Button type="button" variant="ghost" disabled={busy} onClick={() => void decide(false)}>Cancel</Button>
          </div>
        </form>
      </>}
    </div>
  </PageContent></PageShell>;
}

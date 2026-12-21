import { useEffect, useState } from 'react';
import { userMessage } from './api-errors.mjs';
import { PageShell } from './components/PageShell';
import { PageContent } from './components/PageContent';
import { PageHeader } from './components/PageHeader';
import { LoadingPulse } from './components/LoadingPulse';
import { Button } from './components/ui/button';
import { Checkbox } from './components/ui/checkbox';

type Approval = {
  label: string;
  code: string;
  platform: string;
  fingerprint: string;
  csrfToken: string;
  projects: { id: string; name: string }[];
};

const request = new URLSearchParams(window.location.search).get('request') ?? '';
const path = '/api/v1/build-runners/approval/' + encodeURIComponent(request);
const loadError = 'Studio couldn’t load this request. Open the link on the Mac again.';
const saveError = 'Studio couldn’t confirm your decision. Check the Mac before trying again.';

export default function BuildRunner() {
  const [view, setView] = useState<Approval>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [matches, setMatches] = useState(false);
  const [grants, setGrants] = useState<Record<string, boolean>>({});
  const [outcome, setOutcome] = useState<'approved' | 'denied'>();

  useEffect(() => {
    const controller = new AbortController();
    async function load() {
      if (!/^[a-f0-9-]{36}$/.test(request)) { setError(loadError); return; }
      try {
        const response = await fetch(path, { cache: 'no-store', signal: controller.signal });
        if (response.status === 401) {
          window.location.replace('/auth/login?next=' + encodeURIComponent('/build-runner?request=' + request));
          return;
        }
        const data = await response.json();
        if (!response.ok) throw new Error(data.error || loadError);
        setView(data);
      } catch (e) {
        if (!controller.signal.aborted) setError(userMessage(e, loadError));
      }
    }
    void load();
    return () => controller.abort();
  }, []);

  async function decide(approve: boolean) {
    if (!view || busy) return;
    setBusy(true);
    setError('');
    try {
      const projects = Object.entries(grants).map(([projectId, allowReleases]) => ({ projectId, allowReleases }));
      const response = await fetch(path, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'X-Studio-CSRF': view.csrfToken },
        body: JSON.stringify({ code: view.code, approve, projects: approve ? projects : [] }),
      });
      const data = await response.json();
      if (!response.ok) throw new Error(data.error || saveError);
      setOutcome(data.status);
    } catch (e) {
      setError(userMessage(e, saveError));
    } finally {
      setBusy(false);
    }
  }

  return <div className="app-shell"><PageShell screenKey="build-runner"><PageContent spacing="responsive">
    <div className="mx-auto grid w-full max-w-2xl gap-5">
      {outcome ? <>
        <PageHeader title={outcome === 'approved' ? 'Mac approved' : 'Registration denied'} />
        <p>{outcome === 'approved' ? 'Return to the Mac to check that the runner starts.' : 'This Mac can’t accept builds from this request.'}</p>
      </> : view ? <>
        <PageHeader title="Approve a build runner" />
        <p>Only approve <strong>{view.label}</strong> ({view.platform}) if you trust this Mac with your project’s source and builds.</p>
        <div className="grid gap-2 rounded-panel border p-4">
          <strong className="font-mono text-2xl tracking-widest">{view.code}</strong>
          <span className="text-sm text-muted-foreground">SHA-384 fingerprint</span>
          <code className="break-all text-sm">{view.fingerprint}</code>
        </div>
        <label className="flex items-center gap-3">
          <Checkbox checked={matches} disabled={busy} onCheckedChange={setMatches} />
          The code and fingerprint match the Mac.
        </label>
        <fieldset disabled={busy} className="grid gap-3">
          <legend className="mb-2 font-medium">Projects this Mac can build</legend>
          {view.projects.length === 0 && <p>Ask an instance admin who manages the project to open this link.</p>}
          {view.projects.map(({ id, name }) => <div key={id} className="grid gap-3">
            <label className="flex items-center gap-3">
              <Checkbox checked={id in grants} onCheckedChange={checked => {
                const next = { ...grants };
                if (checked) next[id] = false;
                else delete next[id];
                setGrants(next);
              }} />
              {name}
            </label>
            {id in grants && <label className="ml-7 flex items-center gap-3 text-sm">
              <Checkbox checked={grants[id]} onCheckedChange={checked => setGrants({ ...grants, [id]: checked })} />
              Allow release builds for {name}
            </label>}
          </div>)}
        </fieldset>
        <div className="flex flex-wrap gap-2" aria-describedby={error ? 'runner-error' : undefined}>
          <Button disabled={busy || !matches || !Object.keys(grants).length} onClick={() => void decide(true)}>Approve Mac</Button>
          <Button variant="ghost" disabled={busy} onClick={() => void decide(false)}>Deny</Button>
        </div>
      </> : !error && <LoadingPulse label="Loading registration…" />}
      {error && <p role="alert" id="runner-error" className="text-sm text-destructive">{error}</p>}
    </div>
  </PageContent></PageShell></div>;
}

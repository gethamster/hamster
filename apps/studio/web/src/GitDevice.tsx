import { useEffect, useId, useState, type FormEvent } from 'react';
import { Field } from './admin/AdminControls';
import { PageContent } from './components/PageContent';
import { PageHeader } from './components/PageHeader';
import { PageShell } from './components/PageShell';
import { Button } from './components/ui/button';
import { Input } from './components/ui/input';
import { LoadingPulse } from './components/LoadingPulse';
import { BusyLabel } from './components/BusyLabel';
import { userMessage } from './api-errors.mjs';
import type { GitConsent } from './AgentConsent';
import { PRODUCT_NAME } from './product-name.mjs';

/** An open Git sign-in from a machine with no browser, as the approval page shows it. */
export type GitDeviceView = {
  userCode: string;
  userName: string;
  csrfToken: string;
  git: GitConsent;
  /** The address the machine asked from, when Studio saw one. */
  requestedFrom?: string | null;
  requestedSecondsAgo: number;
  expiresInSeconds: number;
};
type Outcome = { status: 'approved'; label: string } | { status: 'denied' };

const loadFailure = `${PRODUCT_NAME} couldn’t load this Git sign-in. Reload the page.`;
const decideFailure = `${PRODUCT_NAME} couldn’t record your answer. Try again.`;

function codeFromAddress(): string {
  return new URLSearchParams(window.location.hash.slice(1)).get('user_code') ?? '';
}

/** `/git-device`: the member enters or checks the code a headless machine printed, then allows or denies Git access.
 * Like agent consent, it does not mount the workspace. */
export function GitDevice() {
  const [code, setCode] = useState(codeFromAddress);
  const [view, setView] = useState<GitDeviceView>();
  const [outcome, setOutcome] = useState<Outcome>();
  const [loading, setLoading] = useState(Boolean(code));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const codeErrorId = useId();

  async function load(userCode: string, signal?: AbortSignal) {
    setLoading(true); setError('');
    try {
      const response = await fetch(`/api/v1/git-device?userCode=${encodeURIComponent(userCode)}`, {
        credentials: 'same-origin', cache: 'no-store', signal,
      });
      if (response.status === 401) {
        window.location.replace(`/device?user_code=${encodeURIComponent(userCode)}`);
        return;
      }
      const data = await response.json();
      if (!response.ok) throw new Error(data.error || loadFailure);
      setView(data);
    } catch (failure) {
      if (!signal?.aborted) { setView(undefined); setError(userMessage(failure, loadFailure)); }
    } finally {
      if (!signal?.aborted) setLoading(false);
    }
  }
  useEffect(() => {
    const initial = codeFromAddress();
    if (!initial) return;
    const controller = new AbortController();
    void load(initial, controller.signal);
    return () => controller.abort();
  }, []);

  async function decide(approve: boolean) {
    if (busy || !view) return;
    setBusy(true); setError('');
    try {
      const response = await fetch('/api/v1/git-device', {
        method: 'POST', credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json', 'X-Studio-CSRF': view.csrfToken },
        body: JSON.stringify({ userCode: view.userCode, approve }),
      });
      const result = await response.json();
      if (!response.ok) throw new Error(result.error || decideFailure);
      setOutcome(result);
    } catch (failure) {
      setError(userMessage(failure, decideFailure));
    } finally { setBusy(false); }
  }
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (code.trim()) void load(code.trim());
  }

  if (loading && !view && !outcome && !error) {
    return <div className="app-shell"><PageShell screenKey="git-device"><PageContent fill><LoadingPulse label="Loading Git sign-in…" /></PageContent></PageShell></div>;
  }
  return <div className="app-shell"><PageShell screenKey="git-device"><PageContent spacing="responsive">
    <div className="mx-auto grid w-full max-w-2xl gap-5">
      {outcome ? <GitDeviceDone outcome={outcome} />
        : view ? <GitDeviceForm view={view} busy={busy} error={error} onDecide={approve => void decide(approve)} />
        : <>
          <PageHeader title="Connect Git on another machine" />
          {loading && <LoadingPulse label="Loading Git sign-in…" />}
          {!loading && <form onSubmit={submit} className="grid gap-4">
            <p>Enter the code that Git shows on the other machine.</p>
            <div className="grid gap-1.5">
              <Field label="Code"><Input value={code} onChange={event => { setCode(event.target.value); setError(''); }} placeholder="BCDF-GHJK"
                aria-invalid={Boolean(error) || undefined} aria-describedby={error ? codeErrorId : undefined}
                autoComplete="off" autoCapitalize="characters" spellCheck={false} className="font-mono uppercase" /></Field>
              {error && <p id={codeErrorId} role="alert" className="text-sm text-destructive">{error}</p>}
            </div>
            <Button type="submit" className="justify-self-start" disabled={!code.trim()}>Continue</Button>
          </form>}
        </>}
    </div>
  </PageContent></PageShell></div>;
}

function ago(seconds: number): string {
  if (seconds < 60) return 'just now';
  const minutes = Math.floor(seconds / 60);
  return minutes === 1 ? '1 minute ago' : `${minutes} minutes ago`;
}

/** The request a code names: the code to compare, the machine, where and when it asked, and what Git may do. */
export function GitDeviceForm({ view, busy, error, onDecide }: {
  view: GitDeviceView; busy: boolean; error: string; onDecide: (approve: boolean) => void;
}) {
  const machine = view.git.label ? <strong>{view.git.label}</strong> : 'A machine';
  return <>
    <PageHeader title="Allow Git access" />
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    <p>Signed in as {view.userName}.</p>
    <p className="font-mono text-2xl tracking-widest" aria-label={`Code ${view.userCode}`}>{view.userCode}</p>
    <p>Check that this is the code Git shows on that machine.</p>
    <p>{machine} asked {ago(view.requestedSecondsAgo)}{view.requestedFrom ? <> from <strong>{view.requestedFrom}</strong></> : null} for Git access to your projects on <strong>{view.git.instance}</strong>, as you, for {view.git.days} days.</p>
    <p>{view.git.ceiling === 'write'
      ? 'Git can clone and push branches in every project where you have Git access. Only a change moves the base branch, and branches under threads/ stay with delivery.'
      : 'Git can clone every project where you have Git access. It cannot push.'}</p>
    <p>Continue only if you started Git on that machine yourself. You can revoke this credential at any time in <a href="/#settings/personal-source" target="_blank" rel="noopener noreferrer" className="underline underline-offset-4">Settings → Personal → Source</a>.</p>
    <div className="flex flex-wrap gap-2">
      <Button type="button" disabled={busy} onClick={() => onDecide(true)}><BusyLabel busy={busy} busyLabel="Allowing…">Allow Git access</BusyLabel></Button>
      <Button type="button" variant="ghost" disabled={busy} onClick={() => onDecide(false)}>Deny</Button>
    </div>
  </>;
}

export function GitDeviceDone({ outcome }: { outcome: Outcome }) {
  if (outcome.status === 'denied') return <>
    <PageHeader title="Git access denied" />
    <p>That machine gets no Git access. You can close this page.</p>
  </>;
  return <>
    <PageHeader title="Git access allowed" />
    <p><strong>{outcome.label}</strong> can now use Git as you. Go back to that machine: Git continues by itself within a few seconds.</p>
    <p>You can revoke it at any time in <a href="/#settings/personal-source" className="underline underline-offset-4">Settings → Personal → Source</a>.</p>
  </>;
}
